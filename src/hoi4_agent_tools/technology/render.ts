import sharp from '../core/lazy-native.js';
import { canonicalJson, compareCodeUnits, sha256Bytes } from '../core/canonical.js';
import { RenderBudget, RENDER_MAX_PIXELS } from '../core/render-budget.js';
import { ServiceError } from '../core/result.js';
import { DeterministicSvgTextRenderer } from '../core/svg-text.js';
import type { TechnologyGraphComparison } from './compare.js';
import { traceTechnology } from './queries.js';
import type {
  TechnologyGraphSnapshot,
  TechnologyBackground,
  TechnologyPlacement,
  TechnologyYearMarker,
} from './model.js';

export type TechnologyRenderView =
  | 'summary'
  | 'folder'
  | 'dependencies'
  | 'technology'
  | 'doctrine'
  | 'exclusive'
  | 'memberships'
  | 'bonuses'
  | 'grants'
  | 'unlocks'
  | 'metadata'
  | 'assets'
  | 'unresolved'
  | 'comparison';

export interface TechnologyRenderOptions {
  view: TechnologyRenderView;
  folderId?: string;
  technologyId?: string;
  categoryId?: string;
  targetId?: string;
  maxNodes?: number;
  includeHtml?: boolean;
  /** Read-only structural presentation. Dynamic country conditions remain unresolved. */
  scenario?: { year: number; researchedTechnologyIds: readonly string[] };
  comparison?: TechnologyGraphComparison;
  /** Decoded sprite frames keyed by the Clausewitz sprite name. */
  iconDataUris?: Readonly<Record<string, string>>;
  spriteDimensions?: Readonly<
    Record<string, { width: number; height: number; borderWidth?: number; borderHeight?: number }>
  >;
  budget?: RenderBudget;
  signal?: AbortSignal;
}

export interface TechnologyRenderBundle {
  view: TechnologyRenderView;
  graphRevision: string;
  selectedIds: string[];
  omittedNodeCount: number;
  renderedIconCount: number;
  unresolvedIconSprites: string[];
  sourceAccurate: boolean;
  generatedAnalysisLayout: boolean;
  width: number;
  height: number;
  json: string;
  svg: string;
  png: Buffer;
  html?: string;
  hashes: { json: string; svg: string; png: string; html?: string };
}

interface RenderNode {
  id: string;
  label: string;
  subtitle: string;
  scenarioStatus?:
    'researched' | 'exclusive_conflict' | 'missing_prerequisite' | 'structural_candidate';
  missingPrerequisiteIds?: string[];
  exclusiveConflictIds?: string[];
  aheadOfTimeYears?: number;
  kind:
    | 'technology'
    | 'legacy_doctrine'
    | 'folder'
    | 'category'
    | 'doctrine'
    | 'source'
    | 'unlock'
    | 'issue'
    | 'unresolved'
    | 'added'
    | 'removed';
  sourcePath?: string;
  sourceLine?: number;
  placement?: TechnologyPlacement;
  layoutSize?: 'small' | 'large' | 'unknown';
  iconSprite?: string;
  /** Why the icon sprite did not resolve, for the tooltip. The picture shows a placeholder. */
  iconStatus?: string;
  itemBackgroundSprite?: string;
  iconPosition?: { x: number; y: number; centered: boolean };
  designTeamIcon?: { sprite: string; x: number; y: number };
  namePosition?: { x: number; y: number; maxWidth?: number };
  subTechnologies?: Array<{
    id: string;
    iconSprite?: string;
    placementStatus: 'source_slot' | 'missing_source_slot';
    slot?: {
      index: number;
      position: { x: number; y: number };
      size: { width: number; height: number };
    };
  }>;
}

interface RenderEdge {
  id: string;
  from: string;
  to: string;
  kind: string;
}

interface PositionedNode extends RenderNode {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface PositionedYearMarker extends TechnologyYearMarker {
  x: number;
  y: number;
}

interface PositionedBackground extends TechnologyBackground {
  x: number;
  y: number;
}

const MAX_RENDER_NODES = 2_000;
const LARGE_NODE_WIDTH = 183;
const LARGE_NODE_HEIGHT = 84;
const SMALL_NODE_WIDTH = 72;
const SMALL_NODE_HEIGHT = 72;
const GAP_X = 42;
const GAP_Y = 42;
const GENERATED_NODE_WIDTH = 180;
const GENERATED_NODE_HEIGHT = 64;
const GENERATED_GAP = 24;
const GENERATED_LAYER_COLUMNS = 40;
const GENERATED_LAYER_ROWS = 32;
const GENERATED_BAND_GAP = 32;
const PADDING = 42;
const HEADER_HEIGHT = 86;

function itemBackgroundSprites(sprite: string): string[] {
  if (!sprite.includes('_unavailable_item_bg')) return [sprite];
  return [
    sprite,
    sprite.replace('_unavailable_item_bg', '_available_item_bg'),
    sprite.replace('_unavailable_item_bg', '_researched_item_bg'),
  ];
}

function escapeXml(value: string): string {
  return value
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&apos;');
}

function technologyNode(
  graph: TechnologyGraphSnapshot,
  technologyId: string,
  placement?: TechnologyPlacement,
): RenderNode | undefined {
  const technology = graph.technologies.find(({ id }) => id === technologyId);
  if (technology === undefined) return undefined;
  const itemLayout = graph.itemLayouts.find(({ id }) => id === placement?.itemLayoutId);
  return {
    id: technology.id,
    label: technology.localisation.name ?? technology.id,
    subtitle: [
      technology.startYear === undefined ? undefined : `year ${technology.startYear}`,
      technology.researchCost === undefined ? undefined : `cost ${technology.researchCost}`,
    ]
      .filter((value): value is string => value !== undefined)
      .join(' · '),
    kind: technology.kind,
    sourcePath: technology.source.path,
    sourceLine: technology.source.location.start.line,
    layoutSize: placement?.layoutSize ?? technology.layoutSize,
    iconSprite: technology.icon.sprite,
    ...(technology.icon.status === 'resolved'
      ? {}
      : { iconStatus: technology.icon.status.replaceAll('_', ' ') }),
    ...(itemLayout?.backgroundSprite === undefined
      ? {}
      : { itemBackgroundSprite: itemLayout.backgroundSprite }),
    ...(itemLayout?.iconPosition === undefined ? {} : { iconPosition: itemLayout.iconPosition }),
    ...(itemLayout?.designTeamIcon === undefined
      ? {}
      : { designTeamIcon: itemLayout.designTeamIcon }),
    ...(itemLayout?.namePosition === undefined ? {} : { namePosition: itemLayout.namePosition }),
    ...(placement === undefined || technology.subTechnologies.length === 0
      ? {}
      : {
          subTechnologies: technology.subTechnologies.map((id, index) => {
            const definition = graph.technologies.find((candidate) => candidate.id === id);
            const slot = itemLayout?.subTechnologySlots?.find(
              (candidate) => candidate.index === index,
            );
            const iconSprite = slot?.sprite ?? definition?.icon.sprite;
            return {
              id,
              ...(iconSprite === undefined ? {} : { iconSprite }),
              placementStatus: slot === undefined ? 'missing_source_slot' : 'source_slot',
              ...(slot === undefined ? {} : { slot }),
            };
          }),
        }),
    ...(placement === undefined ? {} : { placement }),
  };
}

function sortedUniqueNodes(values: readonly RenderNode[]): RenderNode[] {
  const result = new Map<string, RenderNode>();
  for (const value of values) if (!result.has(value.id)) result.set(value.id, value);
  return [...result.values()].sort((left, right) => compareCodeUnits(left.id, right.id));
}

function presentScenario(
  graph: TechnologyGraphSnapshot,
  nodes: readonly RenderNode[],
  scenario: NonNullable<TechnologyRenderOptions['scenario']>,
): RenderNode[] {
  const known = new Map(graph.technologies.map((technology) => [technology.id, technology]));
  const researched = new Set(scenario.researchedTechnologyIds);
  for (const id of researched)
    if (!known.has(id))
      throw new ServiceError(
        'TECH_RENDER_SCENARIO_TECH_UNKNOWN',
        `Scenario references unknown researched technology ${id}`,
        { technologyId: id },
      );
  return nodes.map((node) => {
    const technology = known.get(node.id);
    if (technology === undefined) return node;
    const missingPrerequisiteIds = graph.edges
      .filter(
        ({ kind, to, from }) => kind === 'prerequisite' && to === node.id && !researched.has(from),
      )
      .map(({ from }) => from)
      .sort(compareCodeUnits);
    const exclusiveConflictIds = graph.edges
      .filter(
        ({ kind, to, from }) =>
          kind === 'exclusive' &&
          ((to === node.id && researched.has(from)) || (from === node.id && researched.has(to))),
      )
      .map(({ to, from }) => (to === node.id ? from : to))
      .sort(compareCodeUnits);
    const parsedYear = Number(technology.startYear);
    const aheadOfTimeYears =
      technology.startYear !== undefined &&
      /^\d+$/u.test(technology.startYear) &&
      Number.isSafeInteger(parsedYear)
        ? Math.max(0, parsedYear - scenario.year)
        : undefined;
    const scenarioStatus = researched.has(node.id)
      ? 'researched'
      : exclusiveConflictIds.length > 0
        ? 'exclusive_conflict'
        : missingPrerequisiteIds.length > 0
          ? 'missing_prerequisite'
          : 'structural_candidate';
    return {
      ...node,
      scenarioStatus,
      missingPrerequisiteIds,
      exclusiveConflictIds,
      ...(aheadOfTimeYears === undefined ? {} : { aheadOfTimeYears }),
    };
  });
}

function viewSelection(
  graph: TechnologyGraphSnapshot,
  options: TechnologyRenderOptions,
): {
  nodes: RenderNode[];
  edges: RenderEdge[];
  yearMarkers: TechnologyYearMarker[];
  backgrounds: TechnologyBackground[];
  sourceAccurate: boolean;
  title: string;
  payload: Record<string, unknown>;
} {
  const nodes: RenderNode[] = [];
  const edges: RenderEdge[] = [];
  let yearMarkers: TechnologyYearMarker[] = [];
  let backgrounds: TechnologyBackground[] = [];
  let title: string;
  let sourceAccurate = false;
  if (options.view === 'summary') {
    title = 'Technology workspace summary';
    for (const folder of graph.folders) {
      nodes.push({
        id: `folder:${folder.id}`,
        label: folder.localisation.name ?? folder.id,
        subtitle: `${graph.placements.filter(({ folderId }) => folderId === folder.id).length} placements${folder.doctrine ? ' · legacy doctrine' : ''}`,
        kind: 'folder',
        sourcePath: folder.source.path,
        sourceLine: folder.source.location.start.line,
      });
    }
    for (const folder of graph.doctrineDefinitions.filter(({ kind }) => kind === 'folder'))
      nodes.push({
        id: `doctrine-folder:${folder.id}`,
        label: folder.nameKey ?? folder.id,
        subtitle: 'modern doctrine folder',
        kind: 'doctrine',
        sourcePath: folder.source.path,
        sourceLine: folder.source.location.start.line,
      });
    for (const classification of [
      'confirmed_error',
      'probable_defect',
      'design_warning',
      'unresolved_analysis',
    ]) {
      const count = graph.issues.filter((issue) => issue.classification === classification).length;
      if (count > 0)
        nodes.push({
          id: `issues:${classification}`,
          label: classification.replaceAll('_', ' '),
          subtitle: `${count} findings`,
          kind: classification === 'unresolved_analysis' ? 'unresolved' : 'issue',
        });
    }
  } else if (options.view === 'folder') {
    if (options.folderId === undefined)
      throw new ServiceError('TECH_RENDER_FOLDER_REQUIRED', 'Folder rendering requires folderId');
    title = `Source folder layout · ${options.folderId}`;
    const placements = graph.placements.filter(({ folderId }) => folderId === options.folderId);
    if (placements.length === 0)
      throw new ServiceError(
        'TECH_RENDER_FOLDER_EMPTY',
        `Technology folder ${options.folderId} has no source placements`,
      );
    for (const placement of placements) {
      const node = technologyNode(graph, placement.technologyId, placement);
      if (node !== undefined) nodes.push(node);
    }
    const selected = new Set(nodes.map(({ id }) => id));
    edges.push(
      ...graph.edges
        .filter(({ from, to }) => selected.has(from) && selected.has(to))
        .map(({ id, from, to, kind }) => ({ id, from, to, kind })),
    );
    sourceAccurate = nodes.every(({ placement }) => placement?.geometryStatus === 'source_pixel');
    yearMarkers = graph.yearMarkers.filter(({ folderId }) => folderId === options.folderId);
    backgrounds = (graph.backgrounds ?? []).filter(({ folderId }) => folderId === options.folderId);
  } else if (options.view === 'dependencies' || options.view === 'technology') {
    const ids =
      options.technologyId === undefined
        ? graph.technologies.map(({ id }) => id)
        : traceTechnology(graph, {
            technologyId: options.technologyId,
            direction: 'both',
            maxDepth: 64,
            maxNodes: options.maxNodes ?? 1_000,
            includeSubTechnologies: true,
            ...(options.signal === undefined ? {} : { signal: options.signal }),
          }).nodes;
    title =
      options.technologyId === undefined
        ? 'Generated semantic dependency overview'
        : `Generated dependency view · ${options.technologyId}`;
    for (const id of ids) {
      const node = technologyNode(graph, id);
      if (node !== undefined) nodes.push(node);
    }
    const selected = new Set(ids);
    edges.push(
      ...graph.edges
        .filter(({ from, to }) => selected.has(from) && selected.has(to))
        .map(({ id, from, to, kind }) => ({ id, from, to, kind })),
    );
  } else if (options.view === 'doctrine') {
    title = 'Doctrine branches';
    for (const definition of graph.doctrineDefinitions.filter(
      ({ folderId, id }) =>
        options.folderId === undefined || folderId === options.folderId || id === options.folderId,
    ))
      nodes.push({
        id: `doctrine:${definition.kind}:${definition.id}`,
        label: definition.nameKey ?? definition.id,
        subtitle: `${definition.kind.replaceAll('_', ' ')}${definition.xpCost === undefined ? '' : ` · ${definition.xpCost} ${definition.xpType ?? 'xp'}`}`,
        kind: 'doctrine',
        sourcePath: definition.source.path,
        sourceLine: definition.source.location.start.line,
        ...(definition.icon === undefined ? {} : { iconSprite: definition.icon.sprite }),
      });
    for (const definition of graph.doctrineDefinitions) {
      const from = `doctrine:${definition.kind}:${definition.id}`;
      if (!nodes.some(({ id }) => id === from)) continue;
      for (const trackId of definition.trackIds) {
        const target = graph.doctrineDefinitions.find(
          ({ kind, id }) => kind === 'track' && id === trackId,
        );
        if (target !== undefined)
          edges.push({
            id: `${from}:track:${trackId}`,
            from,
            to: `doctrine:track:${trackId}`,
            kind: 'track',
          });
      }
      if (definition.parentId !== undefined) {
        const parent = graph.doctrineDefinitions.find(({ id }) => id === definition.parentId);
        if (parent !== undefined)
          edges.push({
            id: `${from}:parent:${definition.parentId}`,
            from: `doctrine:${parent.kind}:${parent.id}`,
            to: from,
            kind: 'reward',
          });
      }
    }
    for (const technology of graph.technologies.filter(({ kind }) => kind === 'legacy_doctrine')) {
      const node = technologyNode(graph, technology.id);
      if (node !== undefined) nodes.push(node);
    }
  } else if (options.view === 'exclusive') {
    title = 'Exclusive technology and doctrine choices';
    const exclusiveEdges = graph.edges.filter(({ kind }) => kind === 'exclusive');
    const ids = new Set(exclusiveEdges.flatMap(({ from, to }) => [from, to]));
    for (const id of ids) {
      const node = technologyNode(graph, id);
      if (node !== undefined) nodes.push(node);
    }
    edges.push(...exclusiveEdges.map(({ id, from, to, kind }) => ({ id, from, to, kind })));
    for (const doctrine of graph.doctrineDefinitions.filter(
      ({ exclusiveIds }) => exclusiveIds.length > 0,
    )) {
      const from = `doctrine:${doctrine.kind}:${doctrine.id}`;
      nodes.push({
        id: from,
        label: doctrine.nameKey ?? doctrine.id,
        subtitle: doctrine.kind,
        kind: 'doctrine',
        sourcePath: doctrine.source.path,
        sourceLine: doctrine.source.location.start.line,
        ...(doctrine.icon === undefined ? {} : { iconSprite: doctrine.icon.sprite }),
      });
      for (const targetId of doctrine.exclusiveIds) {
        const target = graph.doctrineDefinitions.find(({ id }) => id === targetId);
        const to =
          target === undefined ? `unresolved:${targetId}` : `doctrine:${target.kind}:${target.id}`;
        if (!nodes.some(({ id }) => id === to))
          nodes.push({
            id: to,
            label: target?.nameKey ?? targetId,
            subtitle: target?.kind ?? 'missing target',
            kind: target === undefined ? 'unresolved' : 'doctrine',
            ...(target === undefined
              ? {}
              : {
                  sourcePath: target.source.path,
                  sourceLine: target.source.location.start.line,
                  ...(target.icon === undefined ? {} : { iconSprite: target.icon.sprite }),
                }),
          });
        edges.push({ id: `${from}:xor:${to}`, from, to, kind: 'exclusive' });
      }
    }
  } else if (options.view === 'memberships') {
    title = 'Technology category membership matrix';
    const categories = graph.categories.filter(
      ({ id }) => options.categoryId === undefined || id === options.categoryId,
    );
    for (const category of categories)
      nodes.push({
        id: `category:${category.id}`,
        label: category.localisation ?? category.id,
        subtitle: `${graph.technologies.filter(({ categories }) => categories.includes(category.id)).length} technologies`,
        kind: 'category',
        sourcePath: category.source.path,
        sourceLine: category.source.location.start.line,
      });
    for (const technology of graph.technologies) {
      const memberships = technology.categories.filter((category) =>
        categories.some(({ id }) => id === category),
      );
      if (memberships.length === 0) continue;
      const node = technologyNode(graph, technology.id);
      if (node !== undefined) nodes.push(node);
      for (const category of memberships)
        edges.push({
          id: `membership:${technology.id}:${category}`,
          from: `category:${category}`,
          to: technology.id,
          kind: 'membership',
        });
    }
  } else if (options.view === 'bonuses' || options.view === 'grants') {
    const referenceKinds =
      options.view === 'bonuses'
        ? new Set(['research_bonus', 'technology_sharing'])
        : new Set(['grant', 'starting_technology']);
    title =
      options.view === 'bonuses'
        ? 'Research bonus coverage'
        : 'External and starting technology grants';
    const references = graph.externalReferences.filter(
      ({ kind, technologyId, categoryId }) =>
        referenceKinds.has(kind) &&
        (options.technologyId === undefined || technologyId === options.technologyId) &&
        (options.categoryId === undefined || categoryId === options.categoryId),
    );
    for (const reference of references) {
      const sourceId = `source:${reference.sourceKind}:${reference.sourceId}`;
      if (!nodes.some(({ id }) => id === sourceId))
        nodes.push({
          id: sourceId,
          label: reference.sourceId,
          subtitle: reference.sourceKind.replaceAll('_', ' '),
          kind: 'source',
          sourcePath: reference.location.path,
          sourceLine: reference.location.start.line,
        });
      const targetId = reference.technologyId ?? `category:${reference.categoryId ?? '<dynamic>'}`;
      if (!nodes.some(({ id }) => id === targetId)) {
        const technology =
          reference.technologyId === undefined ? undefined : technologyNode(graph, targetId);
        nodes.push(
          technology ?? {
            id: targetId,
            label: reference.categoryId ?? reference.expression,
            subtitle: reference.dynamic ? 'dynamic unresolved target' : 'technology category',
            kind: reference.dynamic ? 'unresolved' : 'category',
          },
        );
      }
      edges.push({ id: reference.id, from: sourceId, to: targetId, kind: reference.kind });
    }
  } else if (options.view === 'unlocks') {
    title = 'Technology unlock impact';
    const unlocks = graph.unlocks.filter(
      ({ technologyId, targetId }) =>
        (options.technologyId === undefined || technologyId === options.technologyId) &&
        (options.targetId === undefined || targetId === options.targetId),
    );
    for (const unlock of unlocks) {
      const technology = technologyNode(graph, unlock.technologyId);
      if (technology !== undefined) nodes.push(technology);
      const targetId = `unlock:${unlock.kind}:${unlock.targetId}`;
      if (!nodes.some(({ id }) => id === targetId))
        nodes.push({
          id: targetId,
          label: unlock.targetId,
          subtitle: `${unlock.kind.replaceAll('_', ' ')}${unlock.resolved === false ? ' · missing' : ''}`,
          kind: unlock.resolved === false ? 'unresolved' : 'unlock',
        });
      edges.push({ id: unlock.id, from: unlock.technologyId, to: targetId, kind: 'unlocks' });
    }
  } else if (options.view === 'metadata') {
    title = 'Technology year, cost, and AI metadata';
    for (const technology of graph.technologies) {
      const node = technologyNode(graph, technology.id);
      if (node !== undefined)
        nodes.push({
          ...node,
          subtitle: `year ${technology.startYear ?? '?'} · cost ${technology.researchCost ?? '?'} · AI ${technology.ai.present ? (technology.ai.zero === true ? 'zero' : 'defined') : 'missing'}`,
        });
    }
    edges.push(
      ...graph.edges
        .filter(({ kind }) => kind === 'prerequisite')
        .map(({ id, from, to, kind }) => ({ id, from, to, kind })),
    );
  } else if (options.view === 'assets') {
    title = 'Technology icon and localisation coverage';
    for (const technology of graph.technologies.filter(
      ({ icon, localisation }) => icon.status !== 'resolved' || localisation.status !== 'resolved',
    )) {
      const node = technologyNode(graph, technology.id);
      if (node !== undefined)
        nodes.push({
          ...node,
          subtitle: `icon ${technology.icon.status.replaceAll('_', ' ')} · localisation ${technology.localisation.status}`,
          kind:
            technology.icon.status === 'partial' || technology.localisation.status === 'partial'
              ? 'unresolved'
              : 'issue',
        });
    }
  } else if (options.view === 'unresolved') {
    title = 'Unresolved technology analysis';
    for (const item of graph.unresolved)
      nodes.push({
        id: item.id,
        label: item.expression,
        subtitle: item.kind.replaceAll('_', ' '),
        kind: 'unresolved',
        ...(item.location === undefined
          ? {}
          : { sourcePath: item.location.path, sourceLine: item.location.start.line }),
      });
  } else {
    if (options.comparison === undefined)
      throw new ServiceError(
        'TECH_RENDER_COMPARISON_REQUIRED',
        'Comparison rendering requires a technology comparison',
      );
    title = 'Technology structural comparison';
    for (const id of options.comparison.technologies.added)
      nodes.push({ id: `added:${id}`, label: id, subtitle: 'technology added', kind: 'added' });
    for (const id of options.comparison.technologies.removed)
      nodes.push({
        id: `removed:${id}`,
        label: id,
        subtitle: 'technology removed',
        kind: 'removed',
      });
    for (const rename of options.comparison.technologies.renamed) {
      const from = `removed:${rename.beforeId}`;
      const to = `added:${rename.afterId}`;
      if (!nodes.some(({ id }) => id === from))
        nodes.push({
          id: from,
          label: rename.beforeId,
          subtitle: 'rename source',
          kind: 'removed',
        });
      if (!nodes.some(({ id }) => id === to))
        nodes.push({
          id: to,
          label: rename.afterId,
          subtitle: `rename candidate · ${rename.confidence}`,
          kind: 'added',
        });
      edges.push({
        id: `rename:${rename.beforeId}:${rename.afterId}`,
        from,
        to,
        kind: 'rename candidate',
      });
    }
    for (const issue of options.comparison.issues.introduced.slice(0, 200))
      nodes.push({
        id: `introduced:${issueKey(issue)}`,
        label: issue.code,
        subtitle: issue.message,
        kind: 'issue',
        ...(issue.location === undefined
          ? {}
          : { sourcePath: issue.location.path, sourceLine: issue.location.start.line }),
      });
  }
  const selectedNodes = sortedUniqueNodes(nodes);
  const selectedIds = new Set(selectedNodes.map(({ id }) => id));
  const selectedEdges = edges
    .filter(({ from, to }) => selectedIds.has(from) && selectedIds.has(to))
    .sort((left, right) => compareCodeUnits(left.id, right.id));
  return {
    nodes: selectedNodes,
    edges: selectedEdges,
    yearMarkers,
    backgrounds,
    sourceAccurate,
    title,
    payload: {
      view: options.view,
      title,
      sourceAccurate,
      generatedAnalysisLayout: !sourceAccurate,
      nodes: selectedNodes,
      edges: selectedEdges,
      yearMarkers,
      graphRevision: graph.revision,
      analysisBoundary: graph.analysisBoundary,
    },
  };
}

function issueKey(issue: { code: string; details: Record<string, unknown> }): string {
  return sha256Bytes(canonicalJson({ code: issue.code, details: issue.details })).slice(0, 20);
}

function layoutFolder(
  nodes: readonly RenderNode[],
  yearMarkers: readonly TechnologyYearMarker[],
  backgrounds: readonly TechnologyBackground[],
): {
  nodes: PositionedNode[];
  yearMarkers: PositionedYearMarker[];
  yearAxis?: 'horizontal' | 'vertical';
} {
  const dimensions = (node: RenderNode): { width: number; height: number } =>
    node.placement?.layoutWidth !== undefined && node.placement.layoutHeight !== undefined
      ? { width: node.placement.layoutWidth, height: node.placement.layoutHeight }
      : node.layoutSize === 'small'
        ? { width: SMALL_NODE_WIDTH, height: SMALL_NODE_HEIGHT }
        : { width: LARGE_NODE_WIDTH, height: LARGE_NODE_HEIGHT };
  const sourcePixel = nodes.filter(
    ({ placement }) => placement?.pixelX !== undefined && placement.pixelY !== undefined,
  );
  if (sourcePixel.length === nodes.length && sourcePixel.length > 0) {
    const placedBackgrounds = backgrounds.filter(({ name }) => name !== 'folder_panel');
    const sourceNodeX = (node: RenderNode): number =>
      node.placement!.pixelX! + (node.placement?.layoutOffsetX ?? 0);
    const sourceNodeY = (node: RenderNode): number =>
      node.placement!.pixelY! + (node.placement?.layoutOffsetY ?? 0);
    const minimumX = Math.min(
      ...sourcePixel.map(sourceNodeX),
      ...yearMarkers.map(({ position }) => position.x),
      ...placedBackgrounds.map(({ position }) => position.x),
    );
    const minimumY = Math.min(
      ...sourcePixel.map(sourceNodeY),
      ...yearMarkers.map(({ position }) => position.y),
      ...placedBackgrounds.map(({ position }) => position.y),
    );
    const positionedNodes = sourcePixel.map((node) => {
      const size = dimensions(node);
      return {
        ...node,
        x: PADDING + sourceNodeX(node) - minimumX,
        y: PADDING + sourceNodeY(node) - minimumY,
        ...size,
      };
    });
    const positionedYearMarkers = yearMarkers.map((marker) => ({
      ...marker,
      x: PADDING + marker.position.x - minimumX,
      y: PADDING + marker.position.y - minimumY,
    }));
    const xValues = yearMarkers.map(({ position }) => position.x);
    const yValues = yearMarkers.map(({ position }) => position.y);
    const xSpan = xValues.length === 0 ? 0 : Math.max(...xValues) - Math.min(...xValues);
    const ySpan = yValues.length === 0 ? 0 : Math.max(...yValues) - Math.min(...yValues);
    return {
      nodes: positionedNodes,
      yearMarkers: positionedYearMarkers,
      ...(yearMarkers.length === 0
        ? {}
        : { yearAxis: xSpan >= ySpan ? ('horizontal' as const) : ('vertical' as const) }),
    };
  }
  const branchRoots = [
    ...new Set(nodes.map(({ placement }) => placement?.branchRootId ?? '<unresolved>')),
  ].sort(compareCodeUnits);
  const lanes = new Map(branchRoots.map((id, index) => [id, index]));
  return {
    nodes: nodes.map((node, index) => {
      const placement = node.placement;
      const lane = lanes.get(placement?.branchRootId ?? '<unresolved>') ?? 0;
      const size = dimensions(node);
      const x = PADDING + lane * 680 + (placement?.x ?? index % 3) * (LARGE_NODE_WIDTH + GAP_X);
      const y =
        HEADER_HEIGHT +
        PADDING +
        (placement?.y ?? Math.floor(index / 3)) * (LARGE_NODE_HEIGHT + GAP_Y);
      return { ...node, x, y, ...size };
    }),
    yearMarkers: [],
  };
}

function layoutGenerated(
  nodes: readonly RenderNode[],
  edges: readonly RenderEdge[],
): PositionedNode[] {
  const ids = new Set(nodes.map(({ id }) => id));
  const incoming = new Map(nodes.map(({ id }) => [id, 0]));
  const outgoing = new Map(nodes.map(({ id }) => [id, [] as string[]]));
  const directionalEdges = edges.filter(
    ({ kind }) =>
      !kind.includes('exclusive') && kind !== 'membership' && kind !== 'rename candidate',
  );
  for (const edge of directionalEdges) {
    if (!ids.has(edge.from) || !ids.has(edge.to)) continue;
    incoming.set(edge.to, (incoming.get(edge.to) ?? 0) + 1);
    outgoing.get(edge.from)!.push(edge.to);
  }
  const layer = new Map<string, number>();
  const pending = [...nodes]
    .filter(({ id }) => (incoming.get(id) ?? 0) === 0)
    .map(({ id }) => id)
    .sort(compareCodeUnits);
  for (const id of pending) layer.set(id, 0);
  let cursor = 0;
  while (cursor < pending.length) {
    const current = pending[cursor++]!;
    for (const target of (outgoing.get(current) ?? []).sort(compareCodeUnits)) {
      layer.set(target, Math.max(layer.get(target) ?? 0, (layer.get(current) ?? 0) + 1));
      incoming.set(target, (incoming.get(target) ?? 1) - 1);
      if (incoming.get(target) === 0) pending.push(target);
    }
  }
  for (const node of nodes) if (!layer.has(node.id)) layer.set(node.id, 0);
  const byLayer = new Map<number, RenderNode[]>();
  for (const node of nodes) {
    const depth = layer.get(node.id) ?? 0;
    const group = byLayer.get(depth) ?? [];
    group.push(node);
    byLayer.set(depth, group);
  }
  const result: PositionedNode[] = [];
  const orderedLayers = [...byLayer].sort(([left], [right]) => left - right);
  const visualColumns = orderedLayers.flatMap(([, group]) => {
    const ordered = group.sort((left, right) => compareCodeUnits(left.id, right.id));
    const chunks: RenderNode[][] = [];
    for (let offset = 0; offset < ordered.length; offset += GENERATED_LAYER_ROWS)
      chunks.push(ordered.slice(offset, offset + GENERATED_LAYER_ROWS));
    return chunks;
  });
  const bandHeights: number[] = [];
  for (const [columnIndex, group] of visualColumns.entries()) {
    const band = Math.floor(columnIndex / GENERATED_LAYER_COLUMNS);
    bandHeights[band] = Math.max(bandHeights[band] ?? 0, group.length);
  }
  const bandOffsets = bandHeights.map((_, band) =>
    bandHeights
      .slice(0, band)
      .reduce(
        (total, rows) =>
          total + rows * (GENERATED_NODE_HEIGHT + GENERATED_GAP) + GENERATED_BAND_GAP,
        0,
      ),
  );
  for (const [columnIndex, group] of visualColumns.entries()) {
    const band = Math.floor(columnIndex / GENERATED_LAYER_COLUMNS);
    const column = columnIndex % GENERATED_LAYER_COLUMNS;
    for (const [row, node] of group.entries())
      result.push({
        ...node,
        x: PADDING + column * (GENERATED_NODE_WIDTH + GENERATED_GAP),
        y:
          HEADER_HEIGHT +
          PADDING +
          (bandOffsets[band] ?? 0) +
          row * (GENERATED_NODE_HEIGHT + GENERATED_GAP),
        width: GENERATED_NODE_WIDTH,
        height: GENERATED_NODE_HEIGHT,
      });
  }
  return result;
}

function colours(kind: RenderNode['kind']): { fill: string; stroke: string } {
  return {
    technology: { fill: '#16324a', stroke: '#6bb9e8' },
    legacy_doctrine: { fill: '#352a4a', stroke: '#bd8bed' },
    folder: { fill: '#2d3c26', stroke: '#8fc86e' },
    category: { fill: '#3a351e', stroke: '#dbc55a' },
    doctrine: { fill: '#34254a', stroke: '#c294ef' },
    source: { fill: '#183d37', stroke: '#6bd5c3' },
    unlock: { fill: '#3a2e20', stroke: '#e2a75f' },
    issue: { fill: '#4a2828', stroke: '#ef7d7d' },
    unresolved: { fill: '#403b43', stroke: '#c6a8d3' },
    added: { fill: '#1e452d', stroke: '#6bdb91' },
    removed: { fill: '#4a2828', stroke: '#ef7d7d' },
  }[kind];
}

function svgFor(
  titleText: string,
  positioned: readonly PositionedNode[],
  edges: readonly RenderEdge[],
  sourceAccurate: boolean,
  iconDataUris: Readonly<Record<string, string>>,
  spriteDimensions: Readonly<
    Record<string, { width: number; height: number; borderWidth?: number; borderHeight?: number }>
  >,
  yearMarkers: readonly PositionedYearMarker[],
  backgrounds: readonly PositionedBackground[],
  yearAxis?: 'horizontal' | 'vertical',
  folderView = false,
): { svg: string; width: number; height: number } {
  const text = new DeterministicSvgTextRenderer();
  const modeText = sourceAccurate ? 'Source placement' : 'Analysis view, not the in-game screen';
  const maximumX = Math.max(
    PADDING + LARGE_NODE_WIDTH,
    // The heading is part of the picture, so the canvas is at least as wide as the heading.
    folderView ? 0 : PADDING + Math.max(text.measure(titleText, 24), text.measure(modeText, 12)),
    ...positioned.map(({ x, width }) => x + width),
    ...positioned.flatMap(({ x, subTechnologies }) =>
      (subTechnologies ?? []).flatMap(({ slot }) =>
        slot === undefined ? [] : [x + slot.position.x + slot.size.width],
      ),
    ),
    ...yearMarkers.map(({ x }) => x + 70),
    ...backgrounds
      .filter(({ name }) => name !== 'folder_panel')
      .map(({ x, size, sprite }) => x + (size.width ?? spriteDimensions[sprite]?.width ?? 0)),
  );
  const maximumY = Math.max(
    (folderView ? PADDING : HEADER_HEIGHT) + LARGE_NODE_HEIGHT,
    ...positioned.map(({ y, height }) => y + height),
    ...positioned.flatMap(({ y, subTechnologies }) =>
      (subTechnologies ?? []).flatMap(({ slot }) =>
        slot === undefined ? [] : [y + slot.position.y + slot.size.height],
      ),
    ),
    ...yearMarkers.map(({ y }) => y + 30),
    ...backgrounds
      .filter(({ name }) => name !== 'folder_panel')
      .map(({ y, size, sprite }) => y + (size.height ?? spriteDimensions[sprite]?.height ?? 0)),
  );
  const width = Math.ceil(maximumX + PADDING);
  const height = Math.ceil(maximumY + PADDING);
  if (width > 16_384 || height > 16_384 || width * height > RENDER_MAX_PIXELS)
    throw new ServiceError(
      'TECH_RENDER_DIMENSIONS_BLOCKED',
      'Technology render exceeds fixed dimensions',
      {
        width,
        height,
      },
    );
  const byId = new Map(positioned.map((node) => [node.id, node]));
  const panel = folderView ? backgrounds.find(({ name }) => name === 'folder_panel') : undefined;
  const panelDimensions = panel === undefined ? undefined : spriteDimensions[panel.sprite];
  const panelUri = panel === undefined ? undefined : iconDataUris[panel.sprite];
  const borderWidth = panelDimensions?.borderWidth ?? Math.floor((panelDimensions?.width ?? 0) / 3);
  const borderHeight =
    panelDimensions?.borderHeight ?? Math.floor((panelDimensions?.height ?? 0) / 3);
  const tileWidth = (panelDimensions?.width ?? 0) - 2 * borderWidth;
  const tileHeight = (panelDimensions?.height ?? 0) - 2 * borderHeight;
  const panelPattern =
    panelUri !== undefined && panelDimensions !== undefined && tileWidth > 0 && tileHeight > 0
      ? `<pattern id="tech-folder-panel" patternUnits="userSpaceOnUse" width="${tileWidth}" height="${tileHeight}"><image href="${escapeXml(panelUri)}" x="${-borderWidth}" y="${-borderHeight}" width="${panelDimensions.width}" height="${panelDimensions.height}"/></pattern>`
      : '';
  const backgroundSvg = backgrounds.flatMap((background) => {
    if (background.name === 'folder_panel') return [];
    const uri = iconDataUris[background.sprite];
    const width = background.size.width ?? spriteDimensions[background.sprite]?.width;
    const height = background.size.height ?? spriteDimensions[background.sprite]?.height;
    if (uri === undefined || width === undefined || height === undefined) return [];
    return [
      `<image data-tech-background="${escapeXml(background.name)}" data-sprite="${escapeXml(background.sprite)}" data-source-path="${escapeXml(background.sourcePath)}" data-source-line="${background.location.start.line}" href="${escapeXml(uri)}" x="${background.x}" y="${background.y}" width="${width}" height="${height}" preserveAspectRatio="xMinYMin meet"/>`,
    ];
  });
  const yearGuideSvg = yearMarkers.map((marker) => {
    const guide = folderView
      ? ''
      : yearAxis === 'vertical'
        ? `<line x1="${PADDING}" y1="${marker.y + 15}" x2="${width - PADDING}" y2="${marker.y + 15}" stroke="#34495c" stroke-width="1" stroke-dasharray="5 7"/>`
        : `<line x1="${marker.x + 24}" y1="${HEADER_HEIGHT}" x2="${marker.x + 24}" y2="${height - PADDING}" stroke="#34495c" stroke-width="1" stroke-dasharray="5 7"/>`;
    const fontSize = Math.max(10, Math.min(32, (marker.style?.maxHeight ?? 24) * 0.75));
    const measuredWidth = text.measure(String(marker.year), fontSize);
    const alignment = marker.style?.format?.toLowerCase();
    const labelX =
      alignment === 'center'
        ? marker.x + ((marker.style?.maxWidth ?? measuredWidth) - measuredWidth) / 2
        : alignment === 'right'
          ? marker.x + (marker.style?.maxWidth ?? measuredWidth) - measuredWidth
          : marker.x;
    const label = text.render(String(marker.year), {
      x: labelX,
      y: marker.y + fontSize,
      fontSize,
      fill: marker.style?.colour?.match(/^#[0-9a-fA-F]{6}$/u) ? marker.style.colour : '#dadada',
      weight: 700,
    });
    return `<g data-tech-year="${marker.year}" data-year-axis="${yearAxis ?? 'horizontal'}" data-source-path="${escapeXml(marker.sourcePath)}" data-source-line="${marker.location.start.line}" data-font="${escapeXml(marker.style?.fontName ?? '')}" data-format="${escapeXml(marker.style?.format ?? '')}">${guide}${label}</g>`;
  });
  const edgeSvg = edges.flatMap((edge) => {
    const from = byId.get(edge.from);
    const to = byId.get(edge.to);
    if (from === undefined || to === undefined) return [];
    const x1 = folderView ? from.x + from.width / 2 : from.x + from.width;
    const y1 = from.y + from.height / 2;
    const x2 = folderView ? to.x + to.width / 2 : to.x;
    const y2 = to.y + to.height / 2;
    const middle = (x1 + x2) / 2;
    const colour = edge.kind.includes('exclusive') ? '#a47942' : folderView ? '#70716e' : '#8298ad';
    const dash = edge.kind.includes('exclusive') ? ' stroke-dasharray="7 5"' : '';
    if (folderView) {
      const horizontal = Math.abs(x2 - x1) >= Math.abs(y2 - y1);
      const route = horizontal
        ? `M ${x1} ${y1} H ${middle} V ${y2} H ${x2}`
        : `M ${x1} ${y1} V ${(y1 + y2) / 2} H ${x2} V ${y2}`;
      return `<path d="${route}" fill="none" stroke="#242523" stroke-width="6"/><path d="${route}" fill="none" stroke="${colour}" stroke-width="3"${dash}><title>${escapeXml(edge.kind)}</title></path>`;
    }
    const route = `M ${x1} ${y1} H ${middle} V ${y2} H ${x2}`;
    return `<path d="${route}" fill="none" stroke="#0a1118" stroke-width="6" stroke-linejoin="round"/><path d="${route}" fill="none" stroke="${colour}" stroke-width="3" stroke-linejoin="round" marker-end="url(#tech-arrow)"${dash}><title>${escapeXml(edge.kind)}</title></path>`;
  });
  const nodeSvg = positioned.map((node) => {
    if (folderView && node.placement !== undefined) {
      const preferredSprite =
        node.itemBackgroundSprite === undefined
          ? undefined
          : node.scenarioStatus === 'researched'
            ? node.itemBackgroundSprite.replace('_unavailable_item_bg', '_researched_item_bg')
            : node.scenarioStatus === 'structural_candidate'
              ? node.itemBackgroundSprite.replace('_unavailable_item_bg', '_available_item_bg')
              : node.itemBackgroundSprite;
      const itemSkin =
        preferredSprite === undefined
          ? undefined
          : (iconDataUris[preferredSprite] ?? iconDataUris[node.itemBackgroundSprite!]);
      const icon = node.iconSprite === undefined ? undefined : iconDataUris[node.iconSprite];
      const nativeIconSize =
        node.layoutSize === 'large' && node.iconSprite !== undefined
          ? spriteDimensions[node.iconSprite]
          : undefined;
      const fallbackIconSize = node.layoutSize === 'small' ? 62 : 70;
      const iconWidth = nativeIconSize?.width ?? fallbackIconSize;
      const iconHeight = nativeIconSize?.height ?? fallbackIconSize;
      const center = node.iconPosition ?? { x: node.width / 2, y: node.height / 2, centered: true };
      const iconX = node.x + center.x - (center.centered ? iconWidth / 2 : 0);
      const iconY = node.y + center.y - (center.centered ? iconHeight / 2 : 0);
      const name = node.namePosition ?? { x: 3, y: -3, maxWidth: node.width - 6 };
      const labelWidth = Math.min(name.maxWidth ?? node.width - 6, node.width - name.x - 3);
      let fittedLabel = node.label;
      while (fittedLabel.length > 1 && text.measure(fittedLabel, 12) > labelWidth)
        fittedLabel = `${fittedLabel.slice(0, -2)}…`;
      const label =
        node.layoutSize === 'small'
          ? ''
          : text.render(fittedLabel, {
              x: node.x + name.x,
              y: node.y + name.y + 15,
              fontSize: 12,
              fill: '#e8e7e1',
              weight: 600,
            });
      const skin =
        itemSkin === undefined
          ? `<rect x="${node.x}" y="${node.y}" width="${node.width}" height="${node.height}" rx="3" fill="#3a3936" stroke="#8b8b86" stroke-width="1"/>`
          : `<image data-item-background-sprite="${escapeXml(preferredSprite!)}" href="${escapeXml(itemSkin)}" x="${node.x}" y="${node.y}" width="${node.width}" height="${node.height}" preserveAspectRatio="none"/>`;
      const iconSvg =
        icon === undefined
          ? ''
          : `<image data-tech-icon-sprite="${escapeXml(node.iconSprite!)}" href="${escapeXml(icon)}" x="${iconX}" y="${iconY}" width="${iconWidth}" height="${iconHeight}" preserveAspectRatio="xMidYMid meet"/>`;
      const designTeamSprite = node.designTeamIcon?.sprite;
      const designTeamImage =
        designTeamSprite === undefined ? undefined : iconDataUris[designTeamSprite];
      const designTeamSize =
        designTeamSprite === undefined ? undefined : spriteDimensions[designTeamSprite];
      const designTeamSvg =
        designTeamImage === undefined || node.designTeamIcon === undefined
          ? ''
          : `<image data-design-team-icon="${escapeXml(designTeamSprite!)}" href="${escapeXml(designTeamImage)}" x="${node.x + node.designTeamIcon.x}" y="${node.y + node.designTeamIcon.y}" width="${designTeamSize?.width ?? 20}" height="${designTeamSize?.height ?? 20}" preserveAspectRatio="xMinYMin meet"/>`;
      const subTechnologySvg = (node.subTechnologies ?? []).flatMap(({ id, iconSprite, slot }) => {
        if (slot === undefined) return [];
        const x = node.x + slot.position.x;
        const y = node.y + slot.position.y;
        const subIcon = iconSprite === undefined ? undefined : iconDataUris[iconSprite];
        return [
          `<g data-subtechnology-id="${escapeXml(id)}" data-slot-index="${slot.index}" data-icon-sprite="${escapeXml(iconSprite ?? '')}"><rect x="${x}" y="${y}" width="${slot.size.width}" height="${slot.size.height}" rx="3" fill="#3a3936" stroke="#8b8b86" stroke-width="1"/>${subIcon === undefined ? '' : `<image href="${escapeXml(subIcon)}" x="${x + 2}" y="${y + 2}" width="${Math.max(1, slot.size.width - 4)}" height="${Math.max(1, slot.size.height - 4)}" preserveAspectRatio="xMidYMid meet"/>`}<title>${escapeXml(id)}</title></g>`,
        ];
      });
      return `<g data-node-id="${escapeXml(node.id)}"${node.scenarioStatus === undefined ? '' : ` data-scenario-status="${node.scenarioStatus}"`} data-layout-size="${node.layoutSize ?? 'unknown'}" data-icon-sprite="${escapeXml(node.iconSprite ?? '')}"${node.sourcePath === undefined ? '' : ` data-source-path="${escapeXml(node.sourcePath)}" data-source-line="${node.sourceLine ?? 1}"`}>${skin}${iconSvg}${label}${subTechnologySvg.join('')}${designTeamSvg}<title>${escapeXml(node.id)}</title></g>`;
    }
    const colour =
      node.scenarioStatus === 'researched'
        ? { fill: '#214c38', stroke: '#79d29b' }
        : node.scenarioStatus === 'exclusive_conflict'
          ? { fill: '#503039', stroke: '#e27878' }
          : node.scenarioStatus === 'missing_prerequisite'
            ? { fill: '#423c29', stroke: '#e0b66b' }
            : colours(node.kind);
    const small = node.layoutSize === 'small';
    const iconDataUri = node.iconSprite === undefined ? undefined : iconDataUris[node.iconSprite];
    const compactIcon = iconDataUri !== undefined && small && node.width <= SMALL_NODE_WIDTH;
    // A technology whose sprite does not resolve keeps its icon slot with a placeholder glyph, so
    // the tile reads as a technology and the reason sits in the tooltip, not in the picture.
    const placeholderIcon =
      iconDataUri === undefined &&
      !small &&
      (node.kind === 'technology' || node.kind === 'legacy_doctrine');
    const iconSize =
      iconDataUri === undefined
        ? placeholderIcon
          ? Math.max(1, Math.min(56, node.height - 16))
          : 0
        : compactIcon
          ? Math.max(1, Math.min(node.width - 12, node.height - 12))
          : Math.max(1, Math.min(64, node.height - 16, Math.floor(node.width * 0.36)));
    const textInset =
      iconDataUri === undefined && !placeholderIcon ? (small ? 6 : 12) : iconSize + 18;
    const availableTextWidth = Math.max(1, node.width - textInset - (small ? 6 : 12));
    const labelLimit = small ? 12 : 34;
    const label =
      node.label.length > labelLimit
        ? `${node.label.slice(0, Math.max(1, labelLimit - 1))}…`
        : node.label;
    const subtitle = node.subtitle.length > 48 ? `${node.subtitle.slice(0, 45)}…` : node.subtitle;
    const labelSvg = compactIcon
      ? ''
      : text.render(label, {
          x: node.x + textInset,
          y: node.y + (small ? 27 : 30),
          fontSize: small ? 9 : 15,
          fill: '#f1f5f8',
          weight: 600,
          targetWidth: Math.min(
            availableTextWidth,
            Math.max(1, text.measure(label, small ? 9 : 15)),
          ),
        });
    const subtitleSvg = compactIcon
      ? ''
      : text.render(small ? 'SMALL' : subtitle, {
          x: node.x + textInset,
          y: node.y + (small ? 51 : 58),
          fontSize: small ? 8 : 11,
          fill: '#b8c4ce',
          targetWidth: Math.min(
            availableTextWidth,
            Math.max(1, text.measure(small ? 'SMALL' : subtitle, small ? 8 : 11)),
          ),
        });
    const placeholderX = node.x + 8;
    const placeholderY = node.y + (node.height - iconSize) / 2;
    const placeholderCentre = { x: placeholderX + iconSize / 2, y: placeholderY + iconSize / 2 };
    const iconSvg =
      iconDataUri !== undefined
        ? `<image href="${escapeXml(iconDataUri)}" x="${node.x + (compactIcon ? 6 : 8)}" y="${node.y + (node.height - iconSize) / 2}" width="${iconSize}" height="${iconSize}" preserveAspectRatio="xMidYMid meet"/>`
        : placeholderIcon
          ? `<g data-icon-placeholder="true"><rect x="${placeholderX}" y="${placeholderY}" width="${iconSize}" height="${iconSize}" rx="3" fill="#0b141c" stroke="${colour.stroke}" stroke-opacity="0.55" stroke-width="1.5"/><circle cx="${placeholderCentre.x}" cy="${placeholderCentre.y}" r="${iconSize * 0.26}" fill="none" stroke="${colour.stroke}" stroke-opacity="0.8" stroke-width="${Math.max(2, iconSize * 0.09)}"/><circle cx="${placeholderCentre.x}" cy="${placeholderCentre.y}" r="${iconSize * 0.08}" fill="${colour.stroke}" fill-opacity="0.8"/>${[
              0, 45, 90, 135,
            ]
              .map(
                (angle) =>
                  `<rect x="${placeholderCentre.x - iconSize * 0.05}" y="${placeholderCentre.y - iconSize * 0.37}" width="${iconSize * 0.1}" height="${iconSize * 0.74}" rx="1" fill="${colour.stroke}" fill-opacity="0.8" transform="rotate(${angle} ${placeholderCentre.x} ${placeholderCentre.y})"/>`,
              )
              .join('')}</g>`
          : '';
    const layoutAttribute =
      node.layoutSize === undefined ? '' : ` data-layout-size="${node.layoutSize}"`;
    const iconAttribute =
      node.iconSprite === undefined ? '' : ` data-icon-sprite="${escapeXml(node.iconSprite)}"`;
    const subTechnologySvg = (node.subTechnologies ?? []).flatMap(({ id, iconSprite, slot }) => {
      if (slot === undefined) return [];
      const x = node.x + slot.position.x;
      const y = node.y + slot.position.y;
      const image = iconSprite === undefined ? undefined : iconDataUris[iconSprite];
      return [
        `<g data-subtechnology-id="${escapeXml(id)}" data-slot-index="${slot.index}" data-icon-sprite="${escapeXml(iconSprite ?? '')}"><rect x="${x}" y="${y}" width="${slot.size.width}" height="${slot.size.height}" rx="3" fill="#23364b" stroke="#91a9bd" stroke-width="1"/>${image === undefined ? '' : `<image href="${escapeXml(image)}" x="${x + 2}" y="${y + 2}" width="${Math.max(1, slot.size.width - 4)}" height="${Math.max(1, slot.size.height - 4)}" preserveAspectRatio="xMidYMid meet"/>`}<title>${escapeXml(id)}</title></g>`,
      ];
    });
    return `<g data-node-id="${escapeXml(node.id)}"${node.scenarioStatus === undefined ? '' : ` data-scenario-status="${node.scenarioStatus}"`}${layoutAttribute}${iconAttribute}${node.sourcePath === undefined ? '' : ` data-source-path="${escapeXml(node.sourcePath)}" data-source-line="${node.sourceLine ?? 1}"`}><rect x="${node.x}" y="${node.y}" width="${node.width}" height="${node.height}" rx="4" fill="${colour.fill}" stroke="${colour.stroke}" stroke-width="2"/><rect x="${node.x}" y="${node.y}" width="${node.width}" height="${node.height}" rx="4" fill="url(#tech-sheen)"/><rect x="${node.x + 3}" y="${node.y + 3}" width="${node.width - 6}" height="${node.height - 6}" rx="2" fill="none" stroke="#ffffff" stroke-opacity="0.12" stroke-width="1"/><title>${escapeXml(`${node.id}${node.layoutSize === undefined ? '' : ` · ${node.layoutSize} layout`}${node.sourcePath === undefined ? '' : ` · ${node.sourcePath}:${node.sourceLine ?? 1}`}${node.iconStatus === undefined ? '' : ` · icon: ${node.iconStatus}`}`)}</title>${iconSvg}${labelSvg}${subtitleSvg}${subTechnologySvg.join('')}</g>`;
  });
  const title = text.render(titleText, {
    x: PADDING,
    y: 38,
    fontSize: 24,
    fill: '#f5f8fa',
    weight: 700,
  });
  const mode = text.render(modeText, {
    x: PADDING,
    y: 66,
    fontSize: 12,
    fill: sourceAccurate ? '#79d29b' : '#8fa3b3',
    weight: 600,
  });
  return {
    width,
    height,
    svg: `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" role="img" aria-label="${escapeXml(titleText)}"><defs><marker id="tech-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" fill="#8298ad"/></marker><linearGradient id="tech-sheen" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffffff" stop-opacity="0.16"/><stop offset="0.5" stop-color="#ffffff" stop-opacity="0.02"/><stop offset="1" stop-color="#000000" stop-opacity="0.22"/></linearGradient>${panelPattern}${text.definitions()}</defs><rect width="100%" height="100%" fill="${panelPattern === '' ? (folderView ? '#171715' : '#0d1721') : 'url(#tech-folder-panel)'}"/><g>${backgroundSvg.join('')}</g>${folderView ? '' : title + mode}<g>${yearGuideSvg.join('')}</g><g>${edgeSvg.join('')}</g><g>${nodeSvg.join('')}</g></svg>`,
  };
}

function htmlFor(title: string, svg: string, json: string): string {
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>${escapeXml(title)}</title><style>html,body{margin:0;background:#0d1721;color:#f1f5f8;font-family:system-ui,sans-serif}main{padding:16px}details{margin-top:16px}pre{white-space:pre-wrap;overflow-wrap:anywhere;background:#111e29;padding:12px}</style></head><body><main>${svg}<details><summary>Authoritative JSON</summary><pre>${escapeXml(json)}</pre></details></main></body></html>`;
}

export async function renderTechnologyGraph(
  graph: TechnologyGraphSnapshot,
  options: TechnologyRenderOptions,
): Promise<TechnologyRenderBundle> {
  options.signal?.throwIfAborted();
  const maximum = Math.max(1, Math.min(options.maxNodes ?? 600, MAX_RENDER_NODES));
  const selection = viewSelection(graph, options);
  const retained =
    options.scenario === undefined
      ? selection.nodes.slice(0, maximum)
      : presentScenario(graph, selection.nodes.slice(0, maximum), options.scenario);
  const retainedIds = new Set(retained.map(({ id }) => id));
  const edges = selection.edges.filter(
    ({ from, to }) => retainedIds.has(from) && retainedIds.has(to),
  );
  const folderLayout =
    options.view === 'folder'
      ? layoutFolder(retained, selection.yearMarkers, selection.backgrounds)
      : { nodes: layoutGenerated(retained, edges), yearMarkers: [] as PositionedYearMarker[] };
  const positioned = folderLayout.nodes;
  const iconDataUris = options.iconDataUris ?? {};
  const spriteDimensions = options.spriteDimensions ?? {};
  const firstSourceNode =
    positioned.length > 0 &&
    positioned.every(
      ({ placement }) => placement?.pixelX !== undefined && placement.pixelY !== undefined,
    )
      ? positioned[0]
      : undefined;
  const positionedBackgrounds: PositionedBackground[] =
    firstSourceNode === undefined
      ? []
      : selection.backgrounds.map((background) => ({
          ...background,
          x:
            background.position.x +
            firstSourceNode.x -
            firstSourceNode.placement!.pixelX! -
            (firstSourceNode.placement!.layoutOffsetX ?? 0),
          y:
            background.position.y +
            firstSourceNode.y -
            firstSourceNode.placement!.pixelY! -
            (firstSourceNode.placement!.layoutOffsetY ?? 0),
        }));
  const requestedIconSprites = [
    ...new Set([
      ...retained.flatMap(
        ({ iconSprite, itemBackgroundSprite, designTeamIcon, subTechnologies }) => [
          ...(iconSprite === undefined ? [] : [iconSprite]),
          ...(designTeamIcon === undefined ? [] : [designTeamIcon.sprite]),
          ...(itemBackgroundSprite === undefined
            ? []
            : itemBackgroundSprites(itemBackgroundSprite)),
          ...(subTechnologies ?? []).flatMap((sub) =>
            sub.iconSprite === undefined ? [] : [sub.iconSprite],
          ),
        ],
      ),
      ...selection.backgrounds.map(({ sprite }) => sprite),
    ]),
  ].sort(compareCodeUnits);
  const renderedIconSprites = requestedIconSprites.filter(
    (sprite) => iconDataUris[sprite] !== undefined,
  );
  const unresolvedIconSprites = requestedIconSprites.filter(
    (sprite) => iconDataUris[sprite] === undefined,
  );
  const rendered = svgFor(
    selection.title,
    positioned,
    edges,
    selection.sourceAccurate,
    iconDataUris,
    spriteDimensions,
    folderLayout.yearMarkers,
    positionedBackgrounds,
    folderLayout.yearAxis,
    options.view === 'folder' && selection.sourceAccurate,
  );
  const budget = options.budget ?? new RenderBudget();
  budget.reserve(rendered.width, rendered.height, `technology ${options.view} render`);
  budget.reserveRasterOperation(
    `technology-render:${graph.revision}:${options.view}:${sha256Bytes(rendered.svg)}`,
    `technology ${options.view} rasterization`,
  );
  const png = await sharp(Buffer.from(rendered.svg, 'utf8'), {
    limitInputPixels: RENDER_MAX_PIXELS,
  })
    .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
    .toBuffer();
  options.signal?.throwIfAborted();
  const json = `${canonicalJson({
    ...selection.payload,
    ...(options.scenario === undefined
      ? {}
      : {
          scenarioPresentation: {
            year: options.scenario.year,
            researchedTechnologyIds: [...new Set(options.scenario.researchedTechnologyIds)].sort(
              compareCodeUnits,
            ),
            interpretation:
              'Structural prerequisites and exclusivity only; dynamic country conditions remain unresolved',
          },
        }),
    nodes: retained,
    edges,
    omittedNodeCount: Math.max(0, selection.nodes.length - retained.length),
    iconCoverage: {
      requested: requestedIconSprites.length,
      rendered: renderedIconSprites.length,
      unresolvedSprites: unresolvedIconSprites,
    },
    render: { width: rendered.width, height: rendered.height },
    yearGuide: {
      axis: folderLayout.yearAxis ?? null,
      markerCount: folderLayout.yearMarkers.length,
    },
    backgrounds: selection.backgrounds.map((background) => ({
      id: background.id,
      folderId: background.folderId,
      name: background.name,
      sprite: background.sprite,
      sourcePath: background.sourcePath,
      sourceLine: background.location.start.line,
      placement: positionedBackgrounds.find(({ id }) => id === background.id) ?? null,
      status:
        positionedBackgrounds.some(({ id }) => id === background.id) &&
        iconDataUris[background.sprite] !== undefined &&
        (background.size.width ?? spriteDimensions[background.sprite]?.width) !== undefined &&
        (background.size.height ?? spriteDimensions[background.sprite]?.height) !== undefined
          ? 'rendered'
          : 'unresolved',
    })),
  })}\n`;
  const html =
    options.includeHtml === true ? htmlFor(selection.title, rendered.svg, json) : undefined;
  return {
    view: options.view,
    graphRevision: graph.revision,
    selectedIds: retained.map(({ id }) => id),
    omittedNodeCount: Math.max(0, selection.nodes.length - retained.length),
    renderedIconCount: renderedIconSprites.length,
    unresolvedIconSprites,
    sourceAccurate: selection.sourceAccurate,
    generatedAnalysisLayout: !selection.sourceAccurate,
    width: rendered.width,
    height: rendered.height,
    json,
    svg: rendered.svg,
    png,
    ...(html === undefined ? {} : { html }),
    hashes: {
      json: sha256Bytes(json),
      svg: sha256Bytes(rendered.svg),
      png: sha256Bytes(png),
      ...(html === undefined ? {} : { html: sha256Bytes(html) }),
    },
  };
}

/** Return only the sprite names that the bounded render selection will display. */
export function technologyRenderIconSprites(
  graph: TechnologyGraphSnapshot,
  options: TechnologyRenderOptions,
): string[] {
  const maximum = Math.max(1, Math.min(options.maxNodes ?? 600, MAX_RENDER_NODES));
  const selection = viewSelection(graph, options);
  return [
    ...new Set([
      ...selection.nodes
        .slice(0, maximum)
        .flatMap(({ iconSprite, itemBackgroundSprite, designTeamIcon, subTechnologies }) => [
          ...(iconSprite === undefined ? [] : [iconSprite]),
          ...(designTeamIcon === undefined ? [] : [designTeamIcon.sprite]),
          ...(itemBackgroundSprite === undefined
            ? []
            : itemBackgroundSprites(itemBackgroundSprite)),
          ...(subTechnologies ?? []).flatMap((sub) =>
            sub.iconSprite === undefined ? [] : [sub.iconSprite],
          ),
        ]),
      ...selection.backgrounds.map(({ sprite }) => sprite),
    ]),
  ].sort(compareCodeUnits);
}
