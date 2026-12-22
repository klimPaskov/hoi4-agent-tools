import { appendFile, mkdir, mkdtemp, readFile, readdir, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import { mapTaskTools } from '../../src/hoi4_agent_tools/mcp/tools/map.js';
import type { GeographyModelInput } from '../../src/hoi4_agent_tools/schemas/geography.js';

/**
 * `add_landmass` through hoi4.map_rewrite: a synthetic world (create_world from an invented
 * one-continent model), then an island with relief in its open sea. The island must leave every
 * existing strategic region as it was, add no error-level map finding, and refuse cleanly.
 */

const cleanup: Array<() => Promise<void>> = [];

afterEach(async () => {
  for (const action of cleanup.splice(0).reverse()) await action();
});

interface PublicResult {
  status: string;
  code: string;
  data: Record<string, unknown>;
  changedFiles: string[];
  blockers: Array<{ code: string; message: string }>;
  diagnostics: Array<{ code: string; severity: string; message: string }>;
}

async function fixture() {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-map-landmass-'));
  cleanup.push(() => rm(root, { recursive: true, force: true }));
  for (const kind of ['mod', 'game']) await mkdir(path.join(root, kind));
  const runtimeRoot = path.join(root, 'runtime');
  const engine = new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(root, 'state'),
        storageRoots: [runtimeRoot],
        workspaces: [
          {
            id: 'test',
            name: 'Map landmass fixture',
            root: path.join(root, 'mod'),
            gameRoot: path.join(root, 'game'),
            artifactRoot: path.join(runtimeRoot, 'artifacts'),
            cacheRoot: path.join(runtimeRoot, 'cache'),
          },
        ],
      }),
    ),
  );
  await engine.initialize();
  const server = createMcpServer(engine);
  const client = new Client({ name: 'map-landmass-test', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  cleanup.push(async () => {
    await client.close();
    await server.close();
  });
  return { client, modRoot: path.join(root, 'mod') };
}

/** One invented continent in the west half of the frame. */
function continent(): GeographyModelInput {
  return {
    version: 1,
    seas: [
      {
        id: 'ocean',
        polygons: [
          [
            [0, 0],
            [1, 0],
            [1, 1],
            [0, 1],
          ],
        ],
      },
    ],
    lands: [
      {
        id: 'west',
        kind: 'continent',
        polygons: [
          [
            [0.08, 0.2],
            [0.4, 0.18],
            [0.42, 0.8],
            [0.1, 0.82],
          ],
        ],
      },
    ],
  } as GeographyModelInput;
}

/** The island: a land outline and a ridge across it, in the east sea. */
function island(): GeographyModelInput {
  return {
    version: 1,
    lands: [
      {
        id: 'isle',
        kind: 'island',
        polygons: [
          [
            [0.69, 0.45],
            [0.72, 0.44],
            [0.73, 0.5],
            [0.71, 0.54],
            [0.685, 0.52],
          ],
        ],
      },
    ],
    ranges: [
      {
        id: 'spine',
        path: [
          [0.7, 0.46],
          [0.715, 0.52],
        ],
        peak: 0.55,
        halfWidth: 0.012,
      },
    ],
  } as unknown as GeographyModelInput;
}

function landmass(extra: Record<string, unknown> = {}) {
  return {
    id: 'isle',
    kind: 'add_landmass',
    geography: island(),
    seed: 3,
    states: { owner: 'AAA', provincesPerState: 4, capitalVictoryPoints: 3 },
    region: { name: 'Isle' },
    supply: { nodes: true, railways: true },
    ...extra,
  };
}

const mapRewriteOutput = mapTaskTools.find(({ name }) => name === 'hoi4.map_rewrite')!.outputSchema;

async function rewrite(client: Client, args: Record<string, unknown>): Promise<PublicResult> {
  const result = await client.callTool({
    name: 'hoi4.map_rewrite',
    arguments: { workspaceId: 'test', ...args },
  });
  // Clients of the newer protocol get this exact check before the answer; a field it does not
  // know turned a finished map write into an internal error.
  if (result.structuredContent !== undefined) mapRewriteOutput.parse(result.structuredContent);
  return result.structuredContent as unknown as PublicResult;
}

async function errorFindings(client: Client): Promise<string[]> {
  const result = await client.callTool({
    name: 'hoi4.map_inspect',
    arguments: { workspaceId: 'test' },
  });
  const content = result.structuredContent as unknown as {
    diagnostics?: PublicResult['diagnostics'];
  };
  return (content.diagnostics ?? [])
    .filter(({ severity }) => severity === 'error' || severity === 'blocker')
    .map(({ code, message }) => `${code}: ${message}`)
    .sort();
}

async function fingerprint(client: Client): Promise<string> {
  const result = await client.callTool({
    name: 'hoi4.map_inspect',
    arguments: { workspaceId: 'test' },
  });
  const content = result.structuredContent as unknown as {
    data?: { baselineFingerprint?: string };
  };
  const stated = content.data?.baselineFingerprint;
  expect(stated).toMatch(/^[0-9a-f]{64}$/u);
  return stated!;
}

async function inventory(root: string): Promise<Record<string, number>> {
  const out: Record<string, number> = {};
  async function walk(directory: string): Promise<void> {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const full = path.join(directory, entry.name);
      if (entry.isDirectory()) await walk(full);
      else out[path.relative(root, full).replaceAll('\\', '/')] = (await stat(full)).mtimeMs;
    }
  }
  await walk(root);
  return out;
}

async function regionFiles(modRoot: string): Promise<Record<string, string>> {
  const directory = path.join(modRoot, 'map', 'strategicregions');
  const out: Record<string, string> = {};
  for (const name of await readdir(directory))
    out[name] = await readFile(path.join(directory, name), 'utf8');
  return out;
}

describe('add_landmass through hoi4.map_rewrite', () => {
  it('adds an island with its own region, no new errors and every old region unchanged', async () => {
    const { client, modRoot } = await fixture();
    const world = await rewrite(client, {
      operations: [
        {
          id: 'world',
          kind: 'create_world',
          geography: continent(),
          width: 2048,
          height: 1024,
          landProvincePixels: 6000,
          seaProvincePixels: 200000,
          countries: [{ tag: 'AAA', name: 'Aster' }],
        },
      ],
    });
    expect(world.status).toBe('ok');
    const errorsBefore = await errorFindings(client);
    const regionsBefore = await regionFiles(modRoot);

    const before = await inventory(modRoot);
    const preview = await rewrite(client, { preview: true, operations: [landmass()] });
    expect(preview.status, JSON.stringify(preview.blockers)).toBe('ok');
    expect(await inventory(modRoot)).toEqual(before);

    const stated = await fingerprint(client);
    const checked = await rewrite(client, {
      preview: true,
      baselineFingerprint: stated,
      operations: [landmass()],
    });
    expect(checked.status, JSON.stringify(checked.blockers)).toBe('ok');
    expect(checked.data).toMatchObject({ baseline: { stated, matched: true } });
    expect(await inventory(modRoot)).toEqual(before);

    const written = await rewrite(client, {
      baselineFingerprint: stated,
      operations: [landmass()],
    });
    expect(written.status, JSON.stringify(written.blockers)).toBe('ok');
    expect(JSON.stringify(written)).not.toMatch(/transactionId|planHash/u);
    // The written-file list is long enough that the response is cut to its essentials.
    expect(written.changedFiles.length + written.diagnostics.length).toBeGreaterThan(0);

    const regionsAfter = await regionFiles(modRoot);
    for (const [name, text] of Object.entries(regionsBefore)) expect(regionsAfter[name]).toBe(text);
    const added = Object.keys(regionsAfter).filter((name) => !(name in regionsBefore));
    expect(added).toHaveLength(1);
    expect(regionsAfter[added[0]!]).toMatch(/strategic_region=\{/u);
    expect(await errorFindings(client)).toEqual(errorsBefore);

    // The island's states and region have English names, written in the same transaction.
    const localisation = await readFile(
      path.join(modRoot, 'localisation', 'english', 'map_landmass_isle_l_english.yml'),
      'utf8',
    );
    expect(localisation).toMatch(/^[^l]?l_english:/u);
    expect(localisation).toMatch(/STATE_\d+:\d* "Isle/u);
    expect(localisation).toMatch(/STRATEGICREGION_\d+:\d* "Isle"/u);
  }, 300_000);

  it('refuses an island over existing land and leaves the mod untouched', async () => {
    const { client, modRoot } = await fixture();
    await rewrite(client, {
      operations: [
        {
          id: 'world',
          kind: 'create_world',
          geography: continent(),
          width: 2048,
          height: 1024,
          landProvincePixels: 6000,
          seaProvincePixels: 200000,
          countries: [{ tag: 'AAA', name: 'Aster' }],
        },
      ],
    });
    const before = await inventory(modRoot);
    const over = island();
    (over.lands![0] as { polygons: number[][][] }).polygons = [
      [
        [0.2, 0.4],
        [0.3, 0.4],
        [0.3, 0.6],
        [0.2, 0.6],
      ],
    ];
    const refused = await rewrite(client, { operations: [landmass({ geography: over })] });
    expect(refused.status).not.toBe('ok');
    expect(refused.blockers.map(({ code }) => code)).toContain('MAP_LANDMASS_OVER_LAND');
    expect(await inventory(modRoot)).toEqual(before);

    // A map source that changed after its baseline was taken refuses the island, untouched.
    const stated = await fingerprint(client);
    await appendFile(path.join(modRoot, 'map', 'supply_nodes.txt'), '\n');
    const changed = await inventory(modRoot);
    const stale = await rewrite(client, { baselineFingerprint: stated, operations: [landmass()] });
    expect(stale.status).not.toBe('ok');
    expect([...stale.blockers, ...stale.diagnostics].map(({ code }) => code)).toContain(
      'MAP_BASELINE_STALE',
    );
    expect(await inventory(modRoot)).toEqual(changed);
  }, 300_000);

  it('rejects an operation with both geography and geographyPath', async () => {
    const { client } = await fixture();
    const result = await client.callTool({
      name: 'hoi4.map_rewrite',
      arguments: {
        workspaceId: 'test',
        operations: [landmass({ geographyPath: 'isle.json' })],
      },
    });
    expect(result.isError).toBe(true);
  });
});
