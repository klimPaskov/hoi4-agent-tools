import { compareCodeUnits, hashCanonical } from '../core/canonical.js';
import {
  RENDER_MAX_DIMENSION,
  RENDER_MAX_PIXELS,
  renderDimensionViolation,
} from '../core/render-budget.js';
import { eventFlowEdges, eventStronglyConnectedComponents } from './algorithms.js';
import type { EventGraphEdge, EventGraphNode, EventGraphSnapshot } from './model.js';

export interface EventLayoutNode {
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
  layer: number;
  componentId: string;
}

export interface EventLayoutEdge {
  id: string;
  from: string;
  to: string;
  points: Array<{ x: number; y: number }>;
}

export interface EventGraphLayout {
  schemaVersion: 'event-layout.v1';
  width: number;
  height: number;
  nodes: EventLayoutNode[];
  edges: EventLayoutEdge[];
  componentCount: number;
  cyclicComponentCount: number;
  layoutHash: string;
}

export interface EventLayoutOptions {
  expandHelpers?: boolean;
  nodeWidth?: number;
  nodeHeight?: number;
  horizontalGap?: number;
  verticalGap?: number;
  padding?: number;
  compact?: boolean;
  signal?: AbortSignal;
}

const STABLE_LAYER_ROWS = 64;

function stableAnchor(id: string): number {
  return Number.parseInt(hashCanonical(id).slice(0, 8), 16) >>> 0;
}

function dimensionsFor(
  nodes: readonly EventLayoutNode[],
  padding: number,
): { width: number; height: number } {
  return {
    width: Math.max(320, ...nodes.map(({ x, width }) => Math.ceil(x + width + padding))),
    height: Math.max(200, ...nodes.map(({ y, height }) => Math.ceil(y + height + padding))),
  };
}

function assignStableSlots(ids: readonly string[], capacity: number): Map<string, number> {
  const assigned = new Map<string, number>();
  const occupied = new Set<number>();
  const ordered = [...ids].sort(
    (left, right) => stableAnchor(left) - stableAnchor(right) || compareCodeUnits(left, right),
  );
  for (const id of ordered) {
    let slot = stableAnchor(id) % capacity;
    while (occupied.has(slot)) slot = (slot + 1) % capacity;
    occupied.add(slot);
    assigned.set(id, slot);
  }
  return assigned;
}

function shardLayout(
  nodes: readonly EventLayoutNode[],
  nodeWidth: number,
  nodeHeight: number,
  horizontalGap: number,
  verticalGap: number,
  padding: number,
): EventLayoutNode[] {
  const columns = Math.max(
    1,
    Math.ceil(Math.sqrt((nodes.length * (nodeHeight + verticalGap)) / (nodeWidth + horizontalGap))),
  );
  const slots = new Map(
    [...nodes]
      .sort(
        (left, right) =>
          stableAnchor(left.id) - stableAnchor(right.id) || compareCodeUnits(left.id, right.id),
      )
      .map(({ id }, index) => [id, index]),
  );
  return nodes.map((node) => {
    const slot = slots.get(node.id) ?? 0;
    return {
      ...node,
      x: padding + (slot % columns) * (nodeWidth + horizontalGap),
      y: padding + Math.floor(slot / columns) * (nodeHeight + verticalGap),
    };
  });
}

/**
 * Rows packed per layer, so a selected chain stays a left-to-right flow without the gaps of the
 * stable slots. A node sits level with the nodes that lead to it, siblings in source order.
 */
function compactRows(
  nodes: readonly EventLayoutNode[],
  edges: readonly EventGraphEdge[],
  sources: ReadonlyMap<string, EventGraphNode>,
  rowHeight: number,
  padding: number,
): EventLayoutNode[] {
  const parents = new Map<string, string[]>();
  for (const { from, to } of edges) {
    const values = parents.get(to);
    if (values === undefined) parents.set(to, [from]);
    else values.push(from);
  }
  const layers = new Map<number, EventLayoutNode[]>();
  for (const node of nodes) {
    const values = layers.get(node.layer);
    if (values === undefined) layers.set(node.layer, [node]);
    else values.push(node);
  }
  const rows = new Map<string, number>();
  const placed: EventLayoutNode[] = [];
  for (const [, members] of [...layers.entries()].sort(([a], [b]) => a - b)) {
    const ordered = members
      .map((node) => {
        const above = (parents.get(node.id) ?? []).flatMap((id) => rows.get(id) ?? []);
        const location = sources.get(node.id)?.location;
        return {
          node,
          wanted:
            above.length === 0
              ? undefined
              : Math.floor(above.reduce((total, row) => total + row, 0) / above.length),
          path: location?.path ?? '',
          offset: location?.start.offset ?? 0,
        };
      })
      .sort(
        (left, right) =>
          (left.wanted ?? Number.MAX_SAFE_INTEGER) - (right.wanted ?? Number.MAX_SAFE_INTEGER) ||
          compareCodeUnits(left.path, right.path) ||
          left.offset - right.offset ||
          compareCodeUnits(left.node.id, right.node.id),
      );
    let next = 0;
    for (const { node, wanted } of ordered) {
      const row = Math.max(next, wanted ?? next);
      next = row + 1;
      rows.set(node.id, row);
      placed.push({ ...node, y: padding + row * rowHeight });
    }
  }
  return placed;
}

interface Gap {
  horizontalGap: number;
  verticalGap: number;
  padding: number;
}

/**
 * Orthogonal routes. Every edge leaves the right side of its source and enters the left side of
 * its target, on its own attachment point and its own vertical lane, so no two edges share a
 * line. An edge that cannot reach its target without crossing a box, a loop back included, runs
 * through its own channel below the boxes.
 */
function routeEdges(
  edges: readonly EventGraphEdge[],
  nodes: readonly EventLayoutNode[],
  { horizontalGap, verticalGap, padding }: Gap,
): EventLayoutEdge[] {
  const placed = new Map(nodes.map((node) => [node.id, node]));
  const ordered = [...edges]
    .filter(({ from, to }) => placed.has(from) && placed.has(to))
    .sort((left, right) => compareCodeUnits(left.id, right.id));
  const links = ordered.filter(({ from, to }) => from !== to);
  const ports = (end: 'from' | 'to'): Map<string, number> => {
    const other = end === 'from' ? 'to' : 'from';
    const attached = new Map<string, EventGraphEdge[]>();
    for (const edge of links) {
      const values = attached.get(edge[end]);
      if (values === undefined) attached.set(edge[end], [edge]);
      else values.push(edge);
    }
    const result = new Map<string, number>();
    for (const [id, values] of attached) {
      const node = placed.get(id)!;
      values.sort(
        (left, right) =>
          placed.get(left[other])!.y - placed.get(right[other])!.y ||
          placed.get(left[other])!.x - placed.get(right[other])!.x ||
          compareCodeUnits(left.id, right.id),
      );
      values.forEach((edge, index) => {
        result.set(edge.id, node.y + (node.height * (index + 1)) / (values.length + 1));
      });
    }
    return result;
  };
  const outgoing = ports('from');
  const incoming = ports('to');
  const boxes = [...nodes].sort((left, right) => left.y - right.y);
  const crossesBox = (y: number, start: number, end: number): boolean =>
    boxes.some(
      (box) => y >= box.y && y <= box.y + box.height && box.x < end && box.x + box.width > start,
    );
  const bottom = Math.max(0, ...nodes.map((node) => node.y + node.height));

  interface Lane {
    edgeId: string;
    left: number;
    right: number;
    enter: number;
    leave: number;
    x: number;
  }
  const lanes: Lane[] = [];
  const lane = (edgeId: string, left: number, right: number, enter: number, leave: number) => {
    const value = { edgeId, left, right, enter, leave, x: (left + right) / 2 };
    lanes.push(value);
    return value;
  };
  const beforeTarget = (to: EventLayoutNode): number => Math.max(8, to.x - horizontalGap);
  const direct = new Map<string, Lane>();
  const channelled: Array<{ edge: EventGraphEdge; first: Lane; second: Lane }> = [];
  for (const edge of links) {
    const from = placed.get(edge.from)!;
    const to = placed.get(edge.to)!;
    const fromY = outgoing.get(edge.id)!;
    const toY = incoming.get(edge.id)!;
    const start = from.x + from.width;
    const adjacent = to.x > start && to.x - start <= horizontalGap;
    if (adjacent || (to.x > start && !crossesBox(fromY, start, beforeTarget(to) + 1))) {
      if (fromY !== toY) direct.set(edge.id, lane(edge.id, beforeTarget(to), to.x, fromY, toY));
      continue;
    }
    channelled.push({
      edge,
      first: lane(edge.id, start, start + horizontalGap, fromY, bottom),
      second: lane(edge.id, beforeTarget(to), to.x, bottom, toY),
    });
  }
  // Lanes that turn down come first, the lowest start leftmost, then those that turn up, the
  // highest start leftmost. That order keeps neighbouring edges from crossing twice.
  const gaps = new Map<number, Lane[]>();
  for (const value of lanes) {
    const members = gaps.get(value.left);
    if (members === undefined) gaps.set(value.left, [value]);
    else members.push(value);
  }
  for (const members of gaps.values()) {
    const down = (value: Lane): number => (value.leave >= value.enter ? 0 : 1);
    members.sort(
      (left, right) =>
        down(left) - down(right) ||
        (down(left) === 0 ? right.enter - left.enter : left.enter - right.enter) ||
        compareCodeUnits(left.edgeId, right.edgeId),
    );
    members.forEach((value, index) => {
      value.x = value.left + ((value.right - value.left) * (index + 1)) / (members.length + 1);
    });
  }
  const channelStep = Math.min(14, 1_400 / Math.max(1, channelled.length));
  const channels = new Map(
    channelled.map(({ edge, first, second }, index) => [
      edge.id,
      { first, second, y: bottom + verticalGap / 2 + index * channelStep },
    ]),
  );
  return ordered.map((edge) => {
    const from = placed.get(edge.from)!;
    const to = placed.get(edge.to)!;
    const identity = { id: edge.id, from: edge.from, to: edge.to };
    if (from.id === to.id) {
      const loopRight = from.x + from.width + horizontalGap / 2;
      const loopTop = Math.max(4, from.y - verticalGap / 2);
      return {
        ...identity,
        points: [
          { x: from.x + from.width, y: from.y + from.height - 8 },
          { x: loopRight, y: from.y + from.height - 8 },
          { x: loopRight, y: loopTop },
          { x: from.x + from.width / 2, y: loopTop },
          { x: from.x + from.width / 2, y: from.y },
        ],
      };
    }
    const start = { x: from.x + from.width, y: outgoing.get(edge.id)! };
    const end = { x: to.x, y: incoming.get(edge.id)! };
    const channel = channels.get(edge.id);
    if (channel !== undefined)
      return {
        ...identity,
        points: [
          start,
          { x: channel.first.x, y: start.y },
          { x: channel.first.x, y: channel.y },
          { x: channel.second.x, y: channel.y },
          { x: channel.second.x, y: end.y },
          end,
        ],
      };
    const turn = direct.get(edge.id);
    return {
      ...identity,
      points:
        turn === undefined
          ? [start, end]
          : [start, { x: turn.x, y: start.y }, { x: turn.x, y: end.y }, end],
    };
  });
}

function retainedGraph(
  graph: EventGraphSnapshot,
  selectedNodeIds?: ReadonlySet<string>,
  expandHelpers = false,
): { nodes: EventGraphNode[]; edges: EventGraphEdge[] } {
  const nodes = graph.nodes.filter(
    ({ id }) => selectedNodeIds === undefined || selectedNodeIds.has(id),
  );
  const ids = new Set(nodes.map(({ id }) => id));
  return {
    nodes: nodes.sort((left, right) => compareCodeUnits(left.id, right.id)),
    edges: eventFlowEdges(graph, expandHelpers).filter(
      ({ from, to }) => ids.has(from) && ids.has(to),
    ),
  };
}

export function layoutEventGraph(
  graph: EventGraphSnapshot,
  selectedNodeIds?: ReadonlySet<string>,
  options: EventLayoutOptions = {},
): EventGraphLayout {
  options.signal?.throwIfAborted();
  const nodeWidth = options.nodeWidth ?? 220;
  const nodeHeight = options.nodeHeight ?? 72;
  const horizontalGap = options.horizontalGap ?? 96;
  const verticalGap = options.verticalGap ?? 36;
  const padding = options.padding ?? 48;
  const retained = retainedGraph(graph, selectedNodeIds, options.expandHelpers ?? false);
  const retainedIds = new Set(retained.nodes.map(({ id }) => id));
  const components = eventStronglyConnectedComponents(
    graph,
    options.expandHelpers ?? false,
    retainedIds,
    options.signal,
  );
  const componentByNode = new Map<string, string>();
  const componentMembers = new Map<string, string[]>();
  for (const component of components) {
    componentMembers.set(component.id, component.nodeIds);
    for (const nodeId of component.nodeIds) componentByNode.set(nodeId, component.id);
  }
  const componentEdges = new Map<string, Set<string>>();
  const incomingCount = new Map<string, number>();
  for (const edge of retained.edges) {
    const from = componentByNode.get(edge.from);
    const to = componentByNode.get(edge.to);
    if (from === undefined || to === undefined || from === to) continue;
    const targets = componentEdges.get(from) ?? new Set<string>();
    if (!targets.has(to)) incomingCount.set(to, (incomingCount.get(to) ?? 0) + 1);
    targets.add(to);
    componentEdges.set(from, targets);
  }
  const roots = components
    .map(({ id }) => id)
    .filter((id) => (incomingCount.get(id) ?? 0) === 0)
    .sort(compareCodeUnits);
  const layers = new Map<string, number>(components.map(({ id }) => [id, 0]));
  const queue =
    roots.length > 0 ? [...roots] : components.map(({ id }) => id).sort(compareCodeUnits);
  let cursor = 0;
  while (cursor < queue.length) {
    if ((cursor & 255) === 0) options.signal?.throwIfAborted();
    const component = queue[cursor++]!;
    const layer = layers.get(component) ?? 0;
    for (const target of [...(componentEdges.get(component) ?? [])].sort(compareCodeUnits)) {
      const next = Math.max(layers.get(target) ?? 0, layer + 1);
      if (next !== layers.get(target)) layers.set(target, next);
      incomingCount.set(target, (incomingCount.get(target) ?? 1) - 1);
      if (incomingCount.get(target) === 0) queue.push(target);
    }
  }
  const byLayer = new Map<number, string[]>();
  for (const component of components) {
    const layer = layers.get(component.id) ?? 0;
    const values = byLayer.get(layer) ?? [];
    values.push(component.id);
    byLayer.set(layer, values);
  }
  for (const values of byLayer.values()) values.sort(compareCodeUnits);
  let layoutNodes: EventLayoutNode[] = [];
  for (const [layer, componentIds] of [...byLayer.entries()].sort(([a], [b]) => a - b)) {
    const layerMembers = componentIds.flatMap((componentId) =>
      (componentMembers.get(componentId) ?? []).map((nodeId) => ({ nodeId, componentId })),
    );
    if (options.compact === true || layerMembers.length > STABLE_LAYER_ROWS) {
      for (const { nodeId, componentId } of layerMembers) {
        layoutNodes.push({
          id: nodeId,
          x: padding + layer * (nodeWidth + horizontalGap),
          y: padding,
          width: nodeWidth,
          height: nodeHeight,
          layer,
          componentId,
        });
      }
      continue;
    }
    const slots = assignStableSlots(
      layerMembers.map(({ nodeId }) => nodeId),
      STABLE_LAYER_ROWS,
    );
    for (const { nodeId, componentId } of layerMembers) {
      layoutNodes.push({
        id: nodeId,
        x: padding + layer * (nodeWidth + horizontalGap),
        y: padding + (slots.get(nodeId) ?? 0) * (nodeHeight + verticalGap),
        width: nodeWidth,
        height: nodeHeight,
        layer,
        componentId,
      });
    }
  }
  if (options.compact === true)
    layoutNodes = compactRows(
      layoutNodes,
      retained.edges,
      new Map(retained.nodes.map((node) => [node.id, node])),
      nodeHeight + verticalGap,
      padding,
    );
  const gap = { horizontalGap, verticalGap, padding };
  const route = (): { layoutEdges: EventLayoutEdge[]; width: number; height: number } => {
    const layoutEdges = routeEdges(retained.edges, layoutNodes, gap);
    const points = layoutEdges.flatMap((edge) => edge.points);
    const size = dimensionsFor(layoutNodes, padding);
    return {
      layoutEdges,
      width: points.reduce((most, { x }) => Math.max(most, Math.ceil(x + padding / 2)), size.width),
      height: points.reduce((most, { y }) => Math.max(most, Math.ceil(y + padding)), size.height),
    };
  };
  const overlapping =
    new Set(layoutNodes.map(({ x, y }) => `${x}:${y}`)).size !== layoutNodes.length;
  let routed = overlapping ? undefined : route();
  if (
    routed === undefined ||
    renderDimensionViolation(routed.width, routed.height, 'event graph layout', {
      maximumDimension: RENDER_MAX_DIMENSION,
      maximumPixels: RENDER_MAX_PIXELS,
    }) !== undefined
  ) {
    layoutNodes = shardLayout(
      layoutNodes,
      nodeWidth,
      nodeHeight,
      horizontalGap,
      verticalGap,
      padding,
    );
    routed = route();
  }
  layoutNodes.sort((left, right) => compareCodeUnits(left.id, right.id));
  const { layoutEdges, width, height } = routed;
  const withoutHash = {
    schemaVersion: 'event-layout.v1' as const,
    width,
    height,
    nodes: layoutNodes,
    edges: layoutEdges,
    componentCount: components.length,
    cyclicComponentCount: components.filter(({ cyclic }) => cyclic).length,
  };
  return { ...withoutHash, layoutHash: hashCanonical(withoutHash) };
}
