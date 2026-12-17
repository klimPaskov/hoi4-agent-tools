import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { EventChainViewer } from '../../src/hoi4_agent_tools/event/index.js';
import type { EventGraphLayout } from '../../src/hoi4_agent_tools/event/layout.js';
import { renderEvents } from '../../src/hoi4_agent_tools/event/operations.js';

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) await rm(root, { recursive: true, force: true });
});

const chain = `add_namespace = flow
country_event = {
\tid = flow.1
\tis_triggered_only = yes
\toption = { name = flow.1.a country_event = flow.2 }
\toption = { name = flow.1.b }
}
country_event = {
\tid = flow.2
\tis_triggered_only = yes
\toption = { name = flow.2.a country_event = flow.1 }
\toption = { name = flow.2.b }
}
`;
const unrelated = Array.from(
  { length: 20 },
  (_, index) =>
    `country_event = { id = other.${index} is_triggered_only = yes option = { name = other.${index}.a } }`,
).join('\n');

async function fixture(): Promise<EventChainViewer> {
  const root = await mkdtemp(path.join(os.tmpdir(), 'hoi4-event-flow-'));
  roots.push(root);
  const mod = path.join(root, 'mod');
  await mkdir(path.join(mod, 'events'), { recursive: true });
  await writeFile(path.join(mod, 'events', 'flow.txt'), chain);
  await writeFile(path.join(mod, 'events', 'other.txt'), `add_namespace = other\n${unrelated}\n`);
  const engine = new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(root, 'state'),
        workspaces: [{ id: 'flow', name: 'Flow', root: mod }],
      }),
    ),
  );
  return new EventChainViewer(engine);
}

type Point = { x: number; y: number };

/** The length two axis-parallel segments of different edges have in common. */
function sharedLength([a, b]: [Point, Point], [c, d]: [Point, Point]): number {
  const overlap = (one: number, two: number, three: number, four: number): number =>
    Math.min(Math.max(one, two), Math.max(three, four)) -
    Math.max(Math.min(one, two), Math.min(three, four));
  if (a.x === b.x && c.x === d.x && a.x === c.x) return Math.max(0, overlap(a.y, b.y, c.y, d.y));
  if (a.y === b.y && c.y === d.y && a.y === c.y) return Math.max(0, overlap(a.x, b.x, c.x, d.x));
  return 0;
}

function expectReadableFlow(layout: EventGraphLayout): void {
  const nodes = new Map(layout.nodes.map((node) => [node.id, node]));
  const segments = layout.edges.map((edge) =>
    edge.points.slice(1).map((point, index): [Point, Point] => [edge.points[index]!, point]),
  );
  for (const [index, edge] of layout.edges.entries()) {
    const to = nodes.get(edge.to)!;
    const end = edge.points.at(-1)!;
    const before = edge.points.at(-2)!;
    // The arrow points right, into the left side of the target.
    expect(end.x).toBe(to.x);
    expect(before.x).toBeLessThan(end.x);
    for (const { x, y } of edge.points) {
      expect(x).toBeGreaterThanOrEqual(8);
      expect(x).toBeLessThanOrEqual(layout.width - 8);
      expect(y).toBeLessThanOrEqual(layout.height - 24);
    }
    for (const other of segments.slice(index + 1))
      for (const left of segments[index]!)
        for (const right of other) expect(sharedLength(left, right)).toBe(0);
  }
}

describe('event chain picture of a selected event (#369)', () => {
  it('flows left to right with separate connectors and stays on the selection', async () => {
    const viewer = await fixture();
    const request = {
      workspaceId: 'flow',
      view: 'overview' as const,
      selector: { kind: 'event' as const, eventId: 'flow.1' },
    };
    const { render } = await viewer.renderAndStore(request);

    const at = (label: string) => {
      const graph = JSON.parse(render.json) as { nodes: Array<{ id: string; label: string }> };
      const id = graph.nodes.find((node) => node.label === label)!.id;
      return render.layout.nodes.find((node) => node.id === id)!;
    };
    expect(at('flow.1').x).toBeLessThan(at('flow.1.a').x);
    expect(at('flow.1.a').y).toBeLessThan(at('flow.1.b').y);
    expectReadableFlow(render.layout);

    expect(render.omittedNodeCount).toBe(0);
    expect(render.svg).not.toContain('not shown');
    expect(render.svg).not.toContain('other.');
    expect(Object.keys(JSON.parse(render.json).sourceHashes)).toEqual(['mod:events/flow.txt']);

    const result = await renderEvents(viewer, request);
    expect(result.data.counts.events).toBe(2);
    expect(result.data.counts.options).toBe(4);
    expect(result.data.counts.edges).toBeLessThan(12);
  });

  it('counts what the chain itself holds beyond the picture', async () => {
    const viewer = await fixture();
    const { render } = await viewer.renderAndStore({
      workspaceId: 'flow',
      view: 'overview',
      selector: { kind: 'event', eventId: 'flow.1' },
      maxNodes: 3,
    });
    expect(render.omittedNodeCount).toBeGreaterThan(0);
    expect(render.omittedNodeCount).toBeLessThan(10);
    expect(render.svg).toContain('more in this chain not shown');
  });

  it('answers not-found instead of drawing other events for an unknown selector', async () => {
    const viewer = await fixture();
    await expect(
      viewer.renderAndStore({
        workspaceId: 'flow',
        view: 'overview',
        selector: { kind: 'event', eventId: 'flow.99' },
      }),
    ).rejects.toMatchObject({ code: 'EVENT_NOT_FOUND' });
  });
});
