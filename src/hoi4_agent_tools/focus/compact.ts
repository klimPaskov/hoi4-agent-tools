import { compareCodeUnits } from '../core/canonical.js';
import { ServiceError } from '../core/result.js';
import {
  focusPlanHash,
  type FocusLayoutMetrics,
  type FocusLayoutResult,
  type FocusTreePlan,
} from './model.js';
import { FOCUS_LAYOUT_WORK_MAX } from './limits.js';
import { FocusLayoutWorkBudget, layoutFocusTree, layoutFocusTreeAsync } from './layout.js';
import { evaluateFocusLayoutQuality } from './quality/index.js';
import { buildQualityGraph } from './quality/graph.js';
import { measureOrthogonalConnectors } from './quality/orthogonal.js';

const COMPACT_SAME_ROW_SPACING = 2;
const COMPACT_LANE_SPACING = 8;
const SMALL_COMPACT_SCALES = [0.2, 0.3, 0.4, 0.55, 0.7, 0.9] as const;
const LARGE_COMPACT_SCALES = [0.55, 0.6, 0.7, 0.8] as const;
const COMPACT_LAYOUT_WORK_MAX = FOCUS_LAYOUT_WORK_MAX * 10;
const COMPACT_HARD_DIAGNOSTICS = new Set([
  'FOCUS_LAYOUT_CONNECTOR_CROSSING_UNSATISFIED',
  'FOCUS_LAYOUT_CONNECTOR_THROUGH_NODE',
  'FOCUS_LAYOUT_COORDINATE_CONFLICT',
  'FOCUS_LAYOUT_LANE_BOUNDS_UNSATISFIED',
  'FOCUS_LAYOUT_MUTUAL_EXCLUSION_SPACING_UNSATISFIED',
  'FOCUS_LAYOUT_PARENT_NOT_ABOVE',
  'FOCUS_LAYOUT_PARENT_ORDER_UNSATISFIED',
  'FOCUS_LAYOUT_SAME_ROW_SPACING_UNSATISFIED',
  'FOCUS_LAYOUT_VISIBLE_OVERLAP',
]);

const COMPACT_AESTHETIC_DIAGNOSTICS = new Set([
  'FOCUS_LAYOUT_LINEAR_DETOUR',
  'FOCUS_LAYOUT_LONG_CONNECTOR',
  'FOCUS_LAYOUT_SIBLING_ANCHOR_DEVIATION',
  'FOCUS_LAYOUT_SIBLING_ASYMMETRY',
  'FOCUS_LAYOUT_STAIRCASE_CHAIN',
  'FOCUS_LAYOUT_ZIGZAG_CHAIN',
]);

function requiredMetrics(layout: FocusLayoutResult): FocusLayoutMetrics {
  if (layout.metrics !== undefined) return layout.metrics;
  throw new ServiceError(
    'FOCUS_COMPACT_METRICS_REQUIRED',
    'Compact focus reflow requires current layout quality metrics',
    { treeId: layout.treeId },
  );
}

function absoluteCompactRegressions(layout: FocusLayoutResult): string[] {
  const metrics = requiredMetrics(layout);
  return [
    ...(layout.diagnostics.some(({ code }) => COMPACT_HARD_DIAGNOSTICS.has(code))
      ? ['hardLayoutDiagnostics']
      : []),
    ...(metrics.connectors.crossingCount > 0 ? ['connectorCrossingCount'] : []),
    ...(metrics.connectors.nodeIntersectionCount > 0 ? ['connectorNodeIntersections'] : []),
    ...(metrics.spacing.tooCloseSameRowPairCount > 0 ? ['sameRowSpacing'] : []),
    ...(metrics.symmetry.boundingCenterOffsetTwice > 1 ? ['boundingCenter'] : []),
  ];
}

/** The curved-connector diagnostics are replaced by the orthogonal model below. */
const CURVED_CONNECTOR_DIAGNOSTICS = new Set([
  'FOCUS_LAYOUT_CONNECTOR_CROSSING_UNSATISFIED',
  'FOCUS_LAYOUT_CONNECTOR_THROUGH_NODE',
]);

interface CompactGateSide {
  plan: FocusTreePlan;
  layout: FocusLayoutResult;
}

interface GateReading {
  hardDiagnostics: number;
  crossings: number;
  stemsThroughPlaques: number;
  tooCloseSameRow: number;
  boundingCenterOffsetTwice: number;
}

const gateReadings = new WeakMap<FocusLayoutResult, GateReading>();

/**
 * Reads a layout under the in-game connector model. Connectors inside an all-to-all bundle share
 * one bar in the game, so a bundle never counts against a layout; the curved model counts every
 * pair inside it as a crossing, which refused every tree that contains one.
 */
function readGate(side: CompactGateSide): GateReading {
  const cached = gateReadings.get(side.layout);
  if (cached !== undefined) return cached;
  const metrics = requiredMetrics(side.layout);
  const orthogonal = measureOrthogonalConnectors(buildQualityGraph(side.plan, side.layout.nodes));
  const reading: GateReading = {
    hardDiagnostics: side.layout.diagnostics.filter(
      ({ code }) => COMPACT_HARD_DIAGNOSTICS.has(code) && !CURVED_CONNECTOR_DIAGNOSTICS.has(code),
    ).length,
    crossings: orthogonal.crossings.length,
    stemsThroughPlaques: orthogonal.stemsThroughPlaques.length,
    tooCloseSameRow: metrics.spacing.tooCloseSameRowPairCount,
    boundingCenterOffsetTwice: metrics.symmetry.boundingCenterOffsetTwice,
  };
  gateReadings.set(side.layout, reading);
  return reading;
}

/**
 * A candidate may not be worse than the layout it replaces, and a new tree starts from zero.
 * Whole-tree reflow also keeps the bounding box centred unless it already was not.
 */
function bundleAwareRegressions(
  candidate: CompactGateSide,
  baseline: CompactGateSide | undefined,
  wholeTree: boolean,
): string[] {
  const after = readGate(candidate);
  const before: GateReading =
    baseline === undefined
      ? {
          hardDiagnostics: 0,
          crossings: 0,
          stemsThroughPlaques: 0,
          tooCloseSameRow: 0,
          boundingCenterOffsetTwice: 1,
        }
      : readGate(baseline);
  return [
    ...(after.hardDiagnostics > before.hardDiagnostics ? ['hardLayoutDiagnostics'] : []),
    ...(after.crossings > before.crossings ? ['connectorCrossingCount'] : []),
    ...(after.stemsThroughPlaques > before.stemsThroughPlaques
      ? ['connectorNodeIntersections']
      : []),
    ...(after.tooCloseSameRow > before.tooCloseSameRow ? ['sameRowSpacing'] : []),
    ...(wholeTree && after.boundingCenterOffsetTwice > Math.max(1, before.boundingCenterOffsetTwice)
      ? ['boundingCenter']
      : []),
  ];
}

/**
 * Regressions that refuse a candidate. A candidate the curved-connector gate accepted is still
 * accepted; one that only failed it because of a bundle or an artefact of the curve model is
 * accepted when it is no worse than the current layout under the in-game connector model.
 */
function candidateRegressions(
  candidate: CompactGateSide,
  baseline: CompactGateSide | undefined,
  bounded: boolean,
): string[] {
  const legacy =
    bounded && baseline !== undefined
      ? relativeCompactRegressions(baseline.layout, candidate.layout)
      : absoluteCompactRegressions(candidate.layout);
  const regressions =
    legacy.length === 0 ? legacy : bundleAwareRegressions(candidate, baseline, !bounded);
  // Whatever the curve model says, compaction may not leave a layout that hoi4.focus_inspect would
  // judge worse than the one in place.
  if (regressions.length === 0 && baseline !== undefined && worseVerdict(candidate, baseline))
    return ['layoutVerdict'];
  return regressions;
}

const VERDICT_RANK = { pass: 0, review: 1, revise: 2, blocked: 3 } as const;

function worseVerdict(candidate: CompactGateSide, baseline: CompactGateSide): boolean {
  const verdictOf = (side: CompactGateSide) =>
    evaluateFocusLayoutQuality(side.plan, side.layout.nodes).report.verdict;
  return VERDICT_RANK[verdictOf(candidate)] > VERDICT_RANK[verdictOf(baseline)];
}

function prerequisiteIds(plan: FocusTreePlan, focusId: string): string[] {
  const focus = plan.focuses.find(({ id }) => id === focusId);
  return (
    focus?.prerequisites.groups
      .flatMap(({ focusIds }) => focusIds)
      .sort((left, right) => compareCodeUnits(left, right)) ?? []
  );
}

function focusLaneId(plan: FocusTreePlan, focus: FocusTreePlan['focuses'][number]): string {
  if (focus.laneId !== undefined) return focus.laneId;
  if (focus.branchId !== undefined) {
    const branch = plan.branchGroups.find(({ id }) => id === focus.branchId);
    return branch?.laneId ?? focus.branchId;
  }
  return 'default';
}

function compactLaneBases(plan: FocusTreePlan): Map<string, number> {
  const configured = [...plan.laneGroups].sort(
    (left, right) => left.order - right.order || compareCodeUnits(left.id, right.id),
  );
  const configuredIds = new Set(configured.map(({ id }) => id));
  const discovered = [...new Set(plan.focuses.map((focus) => focusLaneId(plan, focus)))]
    .filter((id) => !configuredIds.has(id))
    .sort((left, right) => compareCodeUnits(left, right));
  const laneIds = [...configured.map(({ id }) => id), ...discovered];
  return new Map(
    laneIds.map((id, index) => [
      id,
      Math.round((index - (laneIds.length - 1) / 2) * COMPACT_LANE_SPACING),
    ]),
  );
}

function compactStructuralAnchorX(
  plan: FocusTreePlan,
  focus: FocusTreePlan['focuses'][number],
  parents: readonly string[],
  preferredX: ReadonlyMap<string, number>,
  laneBases: ReadonlyMap<string, number>,
): number {
  const parentCoordinates = parents
    .flatMap((focusId) => {
      const coordinate = preferredX.get(focusId);
      return coordinate === undefined ? [] : [coordinate];
    })
    .sort((left, right) => left - right);
  if (parentCoordinates.length > 1 && focus.convergence) {
    return Math.floor(
      parentCoordinates.reduce((total, coordinate) => total + coordinate, 0) /
        parentCoordinates.length,
    );
  }
  if (parentCoordinates.length > 0) {
    const middle = Math.floor(parentCoordinates.length / 2);
    if (parentCoordinates.length % 2 === 1) return parentCoordinates[middle] ?? 0;
    return Math.floor(
      ((parentCoordinates[middle - 1] ?? 0) + (parentCoordinates[middle] ?? 0)) / 2,
    );
  }
  return laneBases.get(focusLaneId(plan, focus)) ?? 0;
}

function structuralRows(plan: FocusTreePlan): Map<string, number> | undefined {
  const focusIds = new Set(plan.focuses.map(({ id }) => id));
  const parentsByFocus = new Map(
    plan.focuses.map((focus) => [
      focus.id,
      [...new Set(prerequisiteIds(plan, focus.id).filter((parentId) => focusIds.has(parentId)))],
    ]),
  );
  const childrenByFocus = new Map<string, string[]>();
  const unresolvedParents = new Map<string, number>();
  for (const focus of plan.focuses) {
    const parents = parentsByFocus.get(focus.id) ?? [];
    unresolvedParents.set(focus.id, parents.length);
    for (const parentId of parents) {
      const children = childrenByFocus.get(parentId) ?? [];
      children.push(focus.id);
      childrenByFocus.set(parentId, children);
    }
  }
  for (const children of childrenByFocus.values())
    children.sort((left, right) => compareCodeUnits(left, right));

  const rows = new Map<string, number>();
  const pending = [...plan.focuses]
    .map(({ id }) => id)
    .filter((focusId) => (unresolvedParents.get(focusId) ?? 0) === 0)
    .sort((left, right) => compareCodeUnits(right, left));
  for (const focusId of pending) rows.set(focusId, 0);
  let visited = 0;
  while (pending.length > 0) {
    const focusId = pending.pop();
    if (focusId === undefined) continue;
    visited += 1;
    const nextRow = (rows.get(focusId) ?? 0) + 1;
    for (const childId of childrenByFocus.get(focusId) ?? []) {
      rows.set(childId, Math.max(rows.get(childId) ?? 0, nextRow));
      const remaining = (unresolvedParents.get(childId) ?? 0) - 1;
      unresolvedParents.set(childId, remaining);
      if (remaining === 0) pending.push(childId);
    }
  }

  // The layout engine reports dependency cycles. Keep authored row preferences
  // for a cyclic graph instead of inventing a partial topological reflow.
  return visited === plan.focuses.length ? rows : undefined;
}

function mirrorSiblingCohorts(
  plan: FocusTreePlan,
  preferredX: Map<string, number>,
  preferredY: ReadonlyMap<string, number>,
): void {
  const cohorts = new Map<string, string[]>();
  const laneBases = compactLaneBases(plan);
  const childIds = new Map<string, string[]>();
  for (const focus of plan.focuses) {
    const parents = prerequisiteIds(plan, focus.id);
    for (const parentId of parents) {
      const children = childIds.get(parentId) ?? [];
      children.push(focus.id);
      childIds.set(parentId, children);
    }
    const key = JSON.stringify([
      parents.length === 0 ? focusLaneId(plan, focus) : null,
      parents,
      preferredY.get(focus.id) ?? 0,
    ]);
    const cohort = cohorts.get(key) ?? [];
    cohort.push(focus.id);
    cohorts.set(key, cohort);
  }
  for (const cohort of cohorts.values()) {
    if (cohort.length < 2) continue;
    cohort.sort(
      (left, right) =>
        (preferredX.get(left) ?? 0) - (preferredX.get(right) ?? 0) || compareCodeUnits(left, right),
    );
    const focus = plan.focuses.find(({ id }) => id === cohort[0]);
    if (focus === undefined) continue;
    const anchorCenterTwice =
      2 *
      compactStructuralAnchorX(plan, focus, prerequisiteIds(plan, focus.id), preferredX, laneBases);
    const firstX = Math.round(
      anchorCenterTwice / 2 - ((cohort.length - 1) * COMPACT_SAME_ROW_SPACING) / 2,
    );
    const targetX = new Map(
      cohort.map((focusId, index) => [focusId, firstX + index * COMPACT_SAME_ROW_SPACING]),
    );
    const deltaX = new Map(
      cohort.map((focusId) => [
        focusId,
        (targetX.get(focusId) ?? 0) - (preferredX.get(focusId) ?? 0),
      ]),
    );
    const reachableBy = new Map<string, Set<string>>();
    for (const rootId of cohort) {
      const pending = [rootId];
      const visited = new Set<string>();
      while (pending.length > 0) {
        const focusId = pending.pop();
        if (focusId === undefined || visited.has(focusId)) continue;
        visited.add(focusId);
        const owners = reachableBy.get(focusId) ?? new Set<string>();
        owners.add(rootId);
        reachableBy.set(focusId, owners);
        pending.push(...(childIds.get(focusId) ?? []));
      }
    }
    for (const [focusId, owners] of reachableBy) {
      if (owners.size !== 1) continue;
      const ownerId = [...owners][0];
      if (ownerId === undefined) continue;
      const delta = deltaX.get(ownerId);
      const current = preferredX.get(focusId);
      if (delta === undefined || current === undefined) continue;
      preferredX.set(focusId, current + delta);
    }
  }
}

function straightenLinearChains(
  plan: FocusTreePlan,
  preferredX: Map<string, number>,
  preferredY: Map<string, number>,
): void {
  const parentIds = new Map(
    plan.focuses.map((focus) => [focus.id, prerequisiteIds(plan, focus.id)]),
  );
  const childIds = new Map<string, string[]>();
  for (const [focusId, parents] of parentIds) {
    for (const parentId of parents) {
      const children = childIds.get(parentId) ?? [];
      children.push(focusId);
      childIds.set(parentId, children);
    }
  }
  const ordered = [...plan.focuses].sort(
    (left, right) =>
      (preferredY.get(left.id) ?? 0) - (preferredY.get(right.id) ?? 0) ||
      compareCodeUnits(left.id, right.id),
  );
  for (const focus of ordered) {
    const parents = parentIds.get(focus.id) ?? [];
    if (parents.length !== 1) continue;
    const parentId = parents[0];
    if (parentId === undefined || (childIds.get(parentId)?.length ?? 0) !== 1) continue;
    const parentX = preferredX.get(parentId);
    const parentY = preferredY.get(parentId);
    if (parentX === undefined || parentY === undefined) continue;
    preferredX.set(focus.id, parentX);
    preferredY.set(focus.id, parentY + 1);
  }
}

interface CompactCandidateStrategy {
  scale: number;
  compressRows: boolean;
  structuralRows: boolean;
  mirrorSiblings: boolean;
  straightenChains: boolean;
}

export interface CompactFocusSelection {
  focusIds?: readonly string[];
  pinnedFocusIds?: readonly string[];
  symmetryGroups?: readonly {
    centerFocusId: string;
    pairs: readonly { leftFocusId: string; rightFocusId: string }[];
  }[];
}

function validatedSelection(
  plan: FocusTreePlan,
  selection: CompactFocusSelection,
): {
  focusIds?: ReadonlySet<string>;
  pinnedFocusIds: ReadonlySet<string>;
  symmetryGroups: NonNullable<CompactFocusSelection['symmetryGroups']>;
} {
  if (selection.focusIds?.length === 0)
    throw new ServiceError(
      'FOCUS_COMPACT_SELECTION_EMPTY',
      'Compact focus selection requires at least one focus',
    );
  const known = new Set(plan.focuses.map(({ id }) => id));
  for (const id of [...(selection.focusIds ?? []), ...(selection.pinnedFocusIds ?? [])])
    if (!known.has(id))
      throw new ServiceError(
        'FOCUS_COMPACT_SELECTION_UNKNOWN',
        'Compact focus selection names an unknown focus',
        { treeId: plan.id, focusId: id },
      );
  const used = new Set<string>();
  for (const group of selection.symmetryGroups ?? []) {
    if (!known.has(group.centerFocusId))
      throw new ServiceError('FOCUS_COMPACT_SYMMETRY_UNKNOWN', 'Symmetry center is unknown', {
        treeId: plan.id,
        focusId: group.centerFocusId,
      });
    for (const pair of group.pairs) {
      for (const id of [pair.leftFocusId, pair.rightFocusId]) {
        if (!known.has(id))
          throw new ServiceError('FOCUS_COMPACT_SYMMETRY_UNKNOWN', 'Symmetry focus is unknown', {
            treeId: plan.id,
            focusId: id,
          });
        if (id === group.centerFocusId || used.has(id))
          throw new ServiceError(
            'FOCUS_COMPACT_SYMMETRY_DUPLICATE',
            'A symmetry focus must belong to one pair and differ from its center',
            { treeId: plan.id, focusId: id },
          );
        used.add(id);
      }
    }
  }
  return {
    ...(selection.focusIds === undefined ? {} : { focusIds: new Set(selection.focusIds) }),
    pinnedFocusIds: new Set(selection.pinnedFocusIds ?? []),
    symmetryGroups: selection.symmetryGroups ?? [],
  };
}

function symmetryViolations(
  layout: FocusLayoutResult,
  groups: NonNullable<CompactFocusSelection['symmetryGroups']>,
): Array<{
  centerFocusId: string;
  leftFocusId: string;
  rightFocusId: string;
  xOffset: number;
  yOffset: number;
}> {
  const positions = new Map(layout.nodes.map(({ id, x, y }) => [id, { x, y }]));
  return groups.flatMap(({ centerFocusId, pairs }) => {
    const center = positions.get(centerFocusId);
    if (center === undefined) return [];
    return pairs.flatMap(({ leftFocusId, rightFocusId }) => {
      const left = positions.get(leftFocusId);
      const right = positions.get(rightFocusId);
      if (left === undefined || right === undefined) return [];
      const xOffset = left.x + right.x - 2 * center.x;
      const yOffset = left.y - right.y;
      return Math.abs(xOffset) <= 1 && yOffset === 0
        ? []
        : [{ centerFocusId, leftFocusId, rightFocusId, xOffset, yOffset }];
    });
  });
}

function applySymmetryGroups(
  selection: ReturnType<typeof validatedSelection>,
  layout: FocusLayoutResult,
  preferredX: Map<string, number>,
  preferredY: Map<string, number>,
): void {
  const original = new Map(layout.nodes.map(({ id, x, y }) => [id, { x, y }]));
  const fixed = (id: string) =>
    selection.pinnedFocusIds.has(id) || selection.focusIds?.has(id) === false;
  for (const { centerFocusId, pairs } of selection.symmetryGroups) {
    const centerX = fixed(centerFocusId)
      ? original.get(centerFocusId)?.x
      : preferredX.get(centerFocusId);
    if (centerX === undefined) continue;
    for (const { leftFocusId, rightFocusId } of pairs) {
      const leftFixed = fixed(leftFocusId);
      const rightFixed = fixed(rightFocusId);
      const leftX = leftFixed ? original.get(leftFocusId)?.x : preferredX.get(leftFocusId);
      const rightX = rightFixed ? original.get(rightFocusId)?.x : preferredX.get(rightFocusId);
      if (leftX === undefined || rightX === undefined) continue;
      if (!leftFixed && !rightFixed) {
        const distance = Math.max(1, Math.round((rightX - leftX) / 2));
        preferredX.set(leftFocusId, centerX - distance);
        preferredX.set(rightFocusId, centerX + distance);
      } else if (!leftFixed) preferredX.set(leftFocusId, 2 * centerX - rightX);
      else if (!rightFixed) preferredX.set(rightFocusId, 2 * centerX - leftX);
      const leftY = leftFixed ? original.get(leftFocusId)?.y : preferredY.get(leftFocusId);
      const rightY = rightFixed ? original.get(rightFocusId)?.y : preferredY.get(rightFocusId);
      if (leftY === undefined || rightY === undefined) continue;
      const row = leftFixed ? leftY : rightFixed ? rightY : Math.round((leftY + rightY) / 2);
      if (!leftFixed) preferredY.set(leftFocusId, row);
      if (!rightFixed) preferredY.set(rightFocusId, row);
    }
  }
}

function scopedPrevious(
  current: FocusLayoutResult,
  focusIds: ReadonlySet<string>,
): FocusLayoutResult {
  return { ...current, nodes: current.nodes.filter(({ id }) => !focusIds.has(id)) };
}

function movedOutsideSelection(
  current: FocusLayoutResult,
  proposed: FocusLayoutResult,
  focusIds: ReadonlySet<string> | undefined,
  pinnedFocusIds: ReadonlySet<string>,
): string[] {
  const fixed = new Set([
    ...current.nodes.filter(({ id }) => focusIds?.has(id) === false).map(({ id }) => id),
    ...pinnedFocusIds,
  ]);
  const before = new Map(current.nodes.map(({ id, x, y }) => [id, { x, y }]));
  return proposed.nodes
    .filter(({ id, x, y }) => {
      const original = before.get(id);
      return fixed.has(id) && (original?.x !== x || original.y !== y);
    })
    .map(({ id }) => id)
    .sort(compareCodeUnits);
}

function relativeCompactRegressions(
  current: FocusLayoutResult,
  proposed: FocusLayoutResult,
): string[] {
  const before = requiredMetrics(current);
  const after = requiredMetrics(proposed);
  const hard = (layout: FocusLayoutResult) =>
    layout.diagnostics.filter(({ code }) => COMPACT_HARD_DIAGNOSTICS.has(code)).length;
  return [
    ...(hard(proposed) > hard(current) ? ['hardLayoutDiagnostics'] : []),
    ...(after.connectors.crossingCount > before.connectors.crossingCount
      ? ['connectorCrossingCount']
      : []),
    ...(after.connectors.nodeIntersectionCount > before.connectors.nodeIntersectionCount
      ? ['connectorNodeIntersections']
      : []),
    ...(after.spacing.tooCloseSameRowPairCount > before.spacing.tooCloseSameRowPairCount
      ? ['sameRowSpacing']
      : []),
  ];
}

function compactCandidate(
  plan: FocusTreePlan,
  layout: FocusLayoutResult,
  strategy: CompactCandidateStrategy,
  selection: ReturnType<typeof validatedSelection> = {
    pinnedFocusIds: new Set(),
    symmetryGroups: [],
  },
): FocusTreePlan {
  const {
    scale,
    compressRows,
    structuralRows: useStructuralRows,
    mirrorSiblings,
    straightenChains,
  } = strategy;
  const scopeNodes =
    selection.focusIds === undefined
      ? layout.nodes
      : layout.nodes.filter(({ id }) => selection.focusIds!.has(id));
  const minimumX = Math.min(...scopeNodes.map(({ x }) => x));
  const maximumX = Math.max(...scopeNodes.map(({ x }) => x));
  const minimumY = Math.min(...scopeNodes.map(({ y }) => y));
  const centerX = (minimumX + maximumX) / 2;
  const preferredX = new Map(
    layout.nodes.map((node) => [
      node.id,
      Math.round((node.x - centerX) * scale + (selection.focusIds === undefined ? 0 : centerX)),
    ]),
  );
  const sourceRows = [...new Set(scopeNodes.map(({ y }) => y))].sort((left, right) => left - right);
  const compactRows = new Map(sourceRows.map((row, index) => [row, index]));
  const preferredY = new Map(
    layout.nodes.map((node) => [
      node.id,
      compressRows
        ? (compactRows.get(node.y) ?? node.y - minimumY) +
          (selection.focusIds === undefined ? 0 : minimumY)
        : selection.focusIds === undefined
          ? node.y - minimumY
          : node.y,
    ]),
  );
  if (useStructuralRows) {
    const normalizedRows = structuralRows(plan);
    if (normalizedRows !== undefined) {
      for (const [focusId, row] of normalizedRows) preferredY.set(focusId, row);
    }
  }
  const rows = new Map<number, typeof layout.nodes>();
  for (const node of layout.nodes) {
    const y = preferredY.get(node.id) ?? node.y;
    const row = rows.get(y) ?? [];
    row.push(node);
    rows.set(y, row);
  }
  for (const row of rows.values()) {
    row.sort((left, right) => left.x - right.x || compareCodeUnits(left.id, right.id));
    const placed: number[] = [];
    for (const [index, node] of row.entries()) {
      const requested = preferredX.get(node.id) ?? 0;
      placed.push(
        index === 0
          ? requested
          : Math.max(requested, (placed[index - 1] ?? 0) + COMPACT_SAME_ROW_SPACING),
      );
    }
    const drift = Math.round(
      row.reduce(
        (total, node, index) => total + (preferredX.get(node.id) ?? 0) - (placed[index] ?? 0),
        0,
      ) / row.length,
    );
    for (const [index, node] of row.entries())
      preferredX.set(node.id, (placed[index] ?? 0) + drift);
  }
  if (mirrorSiblings) mirrorSiblingCohorts(plan, preferredX, preferredY);
  if (straightenChains) straightenLinearChains(plan, preferredX, preferredY);
  applySymmetryGroups(selection, layout, preferredX, preferredY);
  const compacted = structuredClone(plan);
  if (selection.focusIds === undefined)
    compacted.laneGroups = compacted.laneGroups.map(({ id, label, order }) => ({
      id,
      label,
      order,
    }));
  const currentCoordinates = new Map(layout.nodes.map(({ id, x, y }) => [id, { x, y }]));
  for (const focus of compacted.focuses) {
    if (selection.focusIds !== undefined && !selection.focusIds.has(focus.id)) continue;
    if (selection.pinnedFocusIds.has(focus.id)) {
      if (focus.position.mode === 'auto') {
        const point = currentCoordinates.get(focus.id);
        if (point !== undefined) focus.position = { mode: 'fixed', ...point, pinned: true };
      } else focus.position = { ...focus.position, pinned: true };
      continue;
    }
    focus.position = {
      mode: 'auto',
      pinned: false,
      preferredX: preferredX.get(focus.id) ?? 0,
      preferredY: preferredY.get(focus.id) ?? 0,
    };
  }
  compacted.provenance.importedPlanHash = focusPlanHash(compacted);
  return compacted;
}

function compactScore(layout: FocusLayoutResult): readonly (number | string)[] {
  const metrics = requiredMetrics(layout);
  const hardDiagnosticCount = layout.diagnostics.filter(({ code }) =>
    COMPACT_HARD_DIAGNOSTICS.has(code),
  ).length;
  const aestheticDiagnosticCount = layout.diagnostics.filter(({ code }) =>
    COMPACT_AESTHETIC_DIAGNOSTICS.has(code),
  ).length;
  return [
    hardDiagnosticCount,
    metrics.connectors.crossingCount,
    metrics.connectors.nodeIntersectionCount,
    metrics.spacing.tooCloseSameRowPairCount,
    aestheticDiagnosticCount,
    metrics.connectors.longConnectorCount,
    metrics.symmetry.asymmetricSiblingCohortCount,
    metrics.symmetry.offAnchorSiblingCohortCount,
    metrics.symmetry.totalSiblingDeviation,
    metrics.symmetry.totalSiblingAnchorDeviation,
    metrics.connectors.maximumHorizontalSpan,
    metrics.connectors.maximumManhattanSpan,
    metrics.connectors.totalHorizontalSpan,
    metrics.connectors.totalVerticalSpan,
    metrics.bounds.rowCount,
    metrics.bounds.columnCount,
    layout.layoutHash,
  ];
}

function betterScore(
  candidate: readonly (number | string)[],
  current: readonly (number | string)[],
): boolean {
  for (let index = 0; index < candidate.length; index += 1) {
    const left = candidate[index];
    const right = current[index];
    if (left === right) continue;
    if (typeof left === 'number' && typeof right === 'number') return left < right;
    return String(left) < String(right);
  }
  return false;
}

function compactScales(focusCount: number): readonly number[] {
  return focusCount <= 50
    ? SMALL_COMPACT_SCALES
    : focusCount <= 500
      ? LARGE_COMPACT_SCALES
      : focusCount <= 2_000
        ? ([0.55, 0.65, 0.75] as const)
        : ([0.65] as const);
}

function compactStrategies(focusCount: number): readonly CompactCandidateStrategy[] {
  const preservationStrategies = [
    {
      scale: 1,
      compressRows: false,
      structuralRows: false,
      mirrorSiblings: false,
      straightenChains: false,
    },
    {
      scale: 1,
      compressRows: true,
      structuralRows: false,
      mirrorSiblings: false,
      straightenChains: false,
    },
    {
      scale: 1,
      compressRows: false,
      structuralRows: false,
      mirrorSiblings: false,
      straightenChains: true,
    },
    {
      scale: 1,
      compressRows: false,
      structuralRows: false,
      mirrorSiblings: true,
      straightenChains: false,
    },
  ] as const;
  const compactStrategies = compactScales(focusCount).flatMap((scale) => [
    {
      scale,
      compressRows: false,
      structuralRows: false,
      mirrorSiblings: true,
      straightenChains: true,
    },
    {
      scale,
      compressRows: false,
      structuralRows: true,
      mirrorSiblings: true,
      straightenChains: true,
    },
  ]);
  return [...preservationStrategies, ...compactStrategies];
}

function needsPresentationNormalization(plan: FocusTreePlan): boolean {
  return (
    plan.focuses.some(({ position }) => position.mode !== 'auto') ||
    plan.laneGroups.some(
      ({ minimumX, maximumX }) => minimumX !== undefined || maximumX !== undefined,
    )
  );
}

/**
 * Produces a gameplay-neutral compact-reflow plan. Several deterministic
 * repair and compression candidates are measured with the same layout engine.
 * Invalid geometry cannot win; aesthetic tradeoffs are resolved by the score.
 */
export function compactFocusTreePlan(
  plan: FocusTreePlan,
  requested: CompactFocusSelection = {},
): FocusTreePlan {
  const selection = validatedSelection(plan, requested);
  const currentLayout = layoutFocusTree(plan, { aggressiveAestheticRepair: true });
  if (alreadyPasses(plan, currentLayout, selection)) return plan;
  const normalizedPlan = needsPresentationNormalization(plan)
    ? compactCandidate(
        plan,
        currentLayout,
        {
          scale: 1,
          compressRows: false,
          structuralRows: false,
          mirrorSiblings: false,
          straightenChains: false,
        },
        selection,
      )
    : plan;
  const normalizedLayout =
    normalizedPlan === plan
      ? currentLayout
      : layoutFocusTree(normalizedPlan, {
          aggressiveAestheticRepair: true,
          ...(selection.focusIds === undefined
            ? {}
            : { previous: scopedPrevious(currentLayout, selection.focusIds) }),
        });
  let selected: { plan: FocusTreePlan; layout: FocusLayoutResult } | undefined;
  let fallback: { plan: FocusTreePlan; layout: FocusLayoutResult } | undefined;
  const blockedFocusIds = new Set<string>();
  let blockedSymmetry: ReturnType<typeof symmetryViolations> = [];
  for (const strategy of compactStrategies(plan.focuses.length)) {
    const candidate = compactCandidate(normalizedPlan, normalizedLayout, strategy, selection);
    let layout: FocusLayoutResult;
    try {
      layout = layoutFocusTree(candidate, {
        aggressiveAestheticRepair: true,
        ...(selection.focusIds === undefined
          ? {}
          : { previous: scopedPrevious(currentLayout, selection.focusIds) }),
      });
    } catch (error) {
      if (error instanceof ServiceError && error.code === 'FOCUS_LAYOUT_WORK_BUDGET_BLOCKED')
        continue;
      throw error;
    }
    const moved = movedOutsideSelection(
      currentLayout,
      layout,
      selection.focusIds,
      selection.pinnedFocusIds,
    );
    for (const id of moved) blockedFocusIds.add(id);
    if (moved.length > 0) continue;
    const symmetry = symmetryViolations(layout, selection.symmetryGroups);
    if (symmetry.length > 0) {
      blockedSymmetry = symmetry;
      continue;
    }
    if (fallback === undefined || betterScore(compactScore(layout), compactScore(fallback.layout)))
      fallback = { plan: candidate, layout };
    if (
      candidateRegressions(
        { plan: candidate, layout },
        { plan, layout: currentLayout },
        selection.focusIds !== undefined,
      ).length > 0
    )
      continue;
    if (selected === undefined || betterScore(compactScore(layout), compactScore(selected.layout)))
      selected = { plan: candidate, layout };
  }
  if (selected !== undefined)
    return strictlyBetter(selected.layout, currentLayout) ? selected.plan : plan;
  if (fallback !== undefined) {
    const regressions = candidateRegressions(
      { plan: fallback.plan, layout: fallback.layout },
      { plan, layout: currentLayout },
      selection.focusIds !== undefined,
    );
    // Every candidate is worse than the layout in place on something the gate protects: keep it.
    if (regressions.length > 0) return plan;
    return fallback.plan;
  }
  if (blockedFocusIds.size > 0)
    throw new ServiceError(
      'FOCUS_COMPACT_ANCHOR_CONFLICT',
      'No compact candidate preserves the selected branch boundary and pinned anchors',
      { treeId: plan.id, movedFocusIds: [...blockedFocusIds].sort(compareCodeUnits) },
    );
  if (blockedSymmetry.length > 0)
    throw new ServiceError(
      'FOCUS_COMPACT_SYMMETRY_CONFLICT',
      'No compact candidate satisfies the requested symmetry pairs',
      { treeId: plan.id, pairs: blockedSymmetry },
    );
  throw new ServiceError(
    'FOCUS_COMPACT_LAYOUT_REQUIRED',
    'Compact focus planning did not produce a measurable layout candidate',
    { treeId: plan.id },
  );
}

export interface CompactFocusTreePlanAsyncOptions {
  signal?: AbortSignal;
  /** One ceiling shared by the current layout and every compact candidate. */
  maximumWork?: number;
  focusIds?: readonly string[];
  pinnedFocusIds?: readonly string[];
  symmetryGroups?: NonNullable<CompactFocusSelection['symmetryGroups']>;
}

export interface CompactFocusTreePlanAsyncResult {
  plan: FocusTreePlan;
  currentLayout: FocusLayoutResult;
  proposedLayout: FocusLayoutResult;
  /**
   * `improved`: the plan holds a better layout. `nothing_to_improve`: no candidate beats the layout
   * in place under the in-game connector model, so the plan is returned unchanged.
   */
  outcome: 'improved' | 'nothing_to_improve';
  /** Why a candidate could not replace the layout in place, when the outcome is `nothing_to_improve`. */
  blockedBy?: string[];
  /**
   * `verdict_pass`: the layout already passes every calibrated metric, so no search was run.
   * `no_better_candidate`: no candidate scores better. `candidates_regress`: the best candidate
   * would be worse than the layout in place on something the gate protects (see `blockedBy`).
   */
  reason?: 'verdict_pass' | 'no_better_candidate' | 'candidates_regress';
}

function nothingToImprove(
  plan: FocusTreePlan,
  currentLayout: FocusLayoutResult,
  blockedBy: string[],
  reason: NonNullable<CompactFocusTreePlanAsyncResult['reason']>,
): CompactFocusTreePlanAsyncResult {
  return {
    plan,
    currentLayout,
    proposedLayout: currentLayout,
    outcome: 'nothing_to_improve',
    blockedBy,
    reason,
  };
}

/**
 * A whole-tree reflow of a layout that already passes every calibrated metric has nothing to gain
 * and would only cost 20 to 70 seconds and churn in the source; an explicit branch, pins or
 * symmetry request is still honoured.
 */
function alreadyPasses(
  plan: FocusTreePlan,
  layout: FocusLayoutResult,
  selection: ReturnType<typeof validatedSelection>,
): boolean {
  if (
    selection.focusIds !== undefined ||
    selection.pinnedFocusIds.size > 0 ||
    selection.symmetryGroups.length > 0
  )
    return false;
  const report = evaluateFocusLayoutQuality(plan, layout.nodes).report;
  return report.softMetricsEvaluated && report.verdict === 'pass';
}

/**
 * The candidate beats the layout in place. The score tuple is compared without its trailing layout
 * hash, which only breaks ties between equal layouts, and a tree that is off the centre of its
 * bounding box is improved by recentring it even when the score tuple does not change.
 */
function strictlyBetter(candidate: FocusLayoutResult, current: FocusLayoutResult): boolean {
  const left = compactScore(candidate).slice(0, -1);
  const right = compactScore(current).slice(0, -1);
  if (betterScore(left, right)) return true;
  if (betterScore(right, left)) return false;
  return (
    requiredMetrics(candidate).symmetry.boundingCenterOffsetTwice <
    requiredMetrics(current).symmetry.boundingCenterOffsetTwice - 1
  );
}

/**
 * Cooperative compact planning for protocol handlers. Candidate layouts share
 * one work budget, and the selected layout is returned for validation/rendering.
 */
export async function compactFocusTreePlanAsync(
  plan: FocusTreePlan,
  options: CompactFocusTreePlanAsyncOptions = {},
): Promise<CompactFocusTreePlanAsyncResult> {
  try {
    return await compactWithinBudget(plan, options);
  } catch (error) {
    if (!(error instanceof ServiceError) || error.code !== 'FOCUS_LAYOUT_WORK_BUDGET_BLOCKED')
      throw error;
    const { used, maximumWork, phase } = error.details as {
      used: number;
      maximumWork: number;
      phase: string;
    };
    throw new ServiceError(
      error.code,
      `Compacting ${plan.focuses.length} focuses needs more than the work ceiling of ${maximumWork} (stopped at ${used} in ${phase}). Compact one branch at a time: pass compactFocusIds with the 15 to 30 focus IDs of one branch, then the next.`,
      { ...(error.details as object), treeId: plan.id, focusCount: plan.focuses.length },
    );
  }
}

async function compactWithinBudget(
  plan: FocusTreePlan,
  options: CompactFocusTreePlanAsyncOptions,
): Promise<CompactFocusTreePlanAsyncResult> {
  const selection = validatedSelection(plan, options);
  const workBudget = new FocusLayoutWorkBudget(options.maximumWork ?? COMPACT_LAYOUT_WORK_MAX);
  const layoutOptions = {
    workBudget,
    aggressiveAestheticRepair: true,
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  };
  const currentLayout = await layoutFocusTreeAsync(plan, layoutOptions);
  if (alreadyPasses(plan, currentLayout, selection))
    return nothingToImprove(plan, currentLayout, [], 'verdict_pass');
  const normalizedPlan = needsPresentationNormalization(plan)
    ? compactCandidate(
        plan,
        currentLayout,
        {
          scale: 1,
          compressRows: false,
          structuralRows: false,
          mirrorSiblings: false,
          straightenChains: false,
        },
        selection,
      )
    : plan;
  const normalizedLayout =
    normalizedPlan === plan
      ? currentLayout
      : await layoutFocusTreeAsync(normalizedPlan, {
          ...layoutOptions,
          ...(selection.focusIds === undefined
            ? {}
            : { previous: scopedPrevious(currentLayout, selection.focusIds) }),
        });
  let selected: { plan: FocusTreePlan; layout: FocusLayoutResult } | undefined;
  let fallback: { plan: FocusTreePlan; layout: FocusLayoutResult } | undefined;
  let exhausted: ServiceError | undefined;
  const blockedFocusIds = new Set<string>();
  let blockedSymmetry: ReturnType<typeof symmetryViolations> = [];
  candidateSearch: for (const strategy of compactStrategies(plan.focuses.length)) {
    options.signal?.throwIfAborted();
    const candidate = compactCandidate(normalizedPlan, normalizedLayout, strategy, selection);
    let layout: FocusLayoutResult;
    try {
      layout = await layoutFocusTreeAsync(candidate, {
        ...layoutOptions,
        ...(selection.focusIds === undefined
          ? {}
          : { previous: scopedPrevious(currentLayout, selection.focusIds) }),
      });
    } catch (error) {
      if (error instanceof ServiceError && error.code === 'FOCUS_LAYOUT_WORK_BUDGET_BLOCKED') {
        exhausted = error;
        break candidateSearch;
      }
      throw error;
    }
    const moved = movedOutsideSelection(
      currentLayout,
      layout,
      selection.focusIds,
      selection.pinnedFocusIds,
    );
    for (const id of moved) blockedFocusIds.add(id);
    if (moved.length > 0) continue;
    const symmetry = symmetryViolations(layout, selection.symmetryGroups);
    if (symmetry.length > 0) {
      blockedSymmetry = symmetry;
      continue;
    }
    if (fallback === undefined || betterScore(compactScore(layout), compactScore(fallback.layout)))
      fallback = { plan: candidate, layout };
    if (
      candidateRegressions(
        { plan: candidate, layout },
        { plan, layout: currentLayout },
        selection.focusIds !== undefined,
      ).length > 0
    )
      continue;
    if (selected === undefined || betterScore(compactScore(layout), compactScore(selected.layout)))
      selected = { plan: candidate, layout };
  }

  if (selected !== undefined) {
    if (!strictlyBetter(selected.layout, currentLayout))
      return nothingToImprove(plan, currentLayout, [], 'no_better_candidate');
    return {
      plan: selected.plan,
      currentLayout,
      proposedLayout: selected.layout,
      outcome: 'improved',
    };
  }
  if (exhausted !== undefined) throw exhausted;
  if (fallback !== undefined) {
    const regressions = candidateRegressions(
      { plan: fallback.plan, layout: fallback.layout },
      { plan, layout: currentLayout },
      selection.focusIds !== undefined,
    );
    // Every candidate is worse than the layout in place on something the gate protects: keep it
    // and name what blocked the best one.
    if (regressions.length > 0)
      return nothingToImprove(plan, currentLayout, regressions, 'candidates_regress');
    return {
      plan: fallback.plan,
      currentLayout,
      proposedLayout: fallback.layout,
      outcome: 'improved',
    };
  }
  if (blockedFocusIds.size > 0)
    throw new ServiceError(
      'FOCUS_COMPACT_ANCHOR_CONFLICT',
      'No compact candidate preserves the selected branch boundary and pinned anchors',
      { treeId: plan.id, movedFocusIds: [...blockedFocusIds].sort(compareCodeUnits) },
    );
  if (blockedSymmetry.length > 0)
    throw new ServiceError(
      'FOCUS_COMPACT_SYMMETRY_CONFLICT',
      'No compact candidate satisfies the requested symmetry pairs',
      { treeId: plan.id, pairs: blockedSymmetry },
    );
  throw new ServiceError(
    'FOCUS_COMPACT_LAYOUT_REQUIRED',
    'Compact focus planning did not produce a measurable layout candidate',
    { treeId: plan.id },
  );
}

const REGRESSION_REMEDIES: Record<string, string> = {
  hardLayoutDiagnostics:
    'Fix the hard layout errors first (hoi4.focus_inspect lists them: overlaps, a prerequisite that is not above, lane bounds)',
  connectorCrossingCount:
    'Move one of the crossing connectors to another column, or declare the crossing group as a bundle by giving every parent the same children',
  connectorNodeIntersections:
    'Move the focus a connector runs through out of the column of its parent, or pass compactFocusIds for the branch and pinnedFocusIds for its neighbours',
  sameRowSpacing: 'Keep focuses on one row at least 2 columns apart',
  boundingCenter: 'Recentre the tree: pin the trunk and compact each side with compactFocusIds',
  layoutVerdict:
    'The candidate would be judged worse by hoi4.focus_inspect than the layout in place; compact only keeps layouts that are not worse',
};

function blockingItems(
  regressions: readonly string[],
  proposed: CompactGateSide,
  baseline: CompactGateSide | undefined,
): Array<{ name: string; before: number | null; after: number; remedy: string }> {
  const after = readGate(proposed);
  const before = baseline === undefined ? undefined : readGate(baseline);
  const reading: Record<string, [number | undefined, number]> = {
    layoutVerdict: [
      baseline === undefined
        ? undefined
        : VERDICT_RANK[
            evaluateFocusLayoutQuality(baseline.plan, baseline.layout.nodes).report.verdict
          ],
      VERDICT_RANK[evaluateFocusLayoutQuality(proposed.plan, proposed.layout.nodes).report.verdict],
    ],
    hardLayoutDiagnostics: [before?.hardDiagnostics, after.hardDiagnostics],
    connectorCrossingCount: [before?.crossings, after.crossings],
    connectorNodeIntersections: [before?.stemsThroughPlaques, after.stemsThroughPlaques],
    sameRowSpacing: [before?.tooCloseSameRow, after.tooCloseSameRow],
    boundingCenter: [before?.boundingCenterOffsetTwice, after.boundingCenterOffsetTwice],
  };
  return regressions.map((name) => ({
    name,
    before: reading[name]?.[0] ?? null,
    after: reading[name]?.[1] ?? 0,
    remedy: REGRESSION_REMEDIES[name] ?? 'Inspect the layout and repair the named metric',
  }));
}

/**
 * Refuses compact rewrites that still contain invalid or unreadable geometry. With the plans, the
 * check reads connectors in the in-game model, treats bundles as one bar and only refuses a layout
 * that is worse than the one in place; without them it keeps the strict curved-connector gate.
 */
export function assertCompactLayoutQuality(
  _current: FocusLayoutResult | undefined,
  proposed: FocusLayoutResult,
  relativeToBaseline = false,
  plans?: { current?: FocusTreePlan; proposed: FocusTreePlan },
): void {
  const proposedSide = plans === undefined ? undefined : { plan: plans.proposed, layout: proposed };
  const baselineSide =
    plans?.current === undefined || _current === undefined
      ? undefined
      : { plan: plans.current, layout: _current };
  const regressions = (
    proposedSide !== undefined
      ? candidateRegressions(proposedSide, baselineSide, relativeToBaseline)
      : [
          ...(relativeToBaseline && _current !== undefined
            ? relativeCompactRegressions(_current, proposed)
            : absoluteCompactRegressions(proposed)),
        ]
  ).filter((value, index, all) => all.indexOf(value) === index);
  if (regressions.length === 0) return;
  throw new ServiceError(
    'FOCUS_COMPACT_QUALITY_BLOCKED',
    'Compact focus reflow failed the layout-correctness gate',
    {
      treeId: proposed.treeId,
      regressions,
      ...(proposedSide === undefined
        ? {}
        : { blocking: blockingItems(regressions, proposedSide, baselineSide) }),
      ...(_current === undefined ? {} : { before: requiredMetrics(_current) }),
      proposed: requiredMetrics(proposed),
    },
  );
}
