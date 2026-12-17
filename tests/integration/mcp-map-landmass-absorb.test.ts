import { mkdir, mkdtemp, readFile, readdir, rm, stat, truncate, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createBmp } from '../../src/hoi4_agent_tools/map/bmp.js';
import { LANDMASS_MASK_MAX_BYTES } from '../../src/hoi4_agent_tools/map/landmass-source.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import { discIsland, rowOneCell, writeLandmassWorld } from '../helpers/landmass-world.js';

/**
 * `add_landmass` through hoi4.map_rewrite on a synthetic world (tests/helpers/landmass-world.ts):
 * absorbing a sea province the island covers whole (`absorbCoveredSeaProvinces`), its refusals
 * for fleets and scripts that use the province as sea, a custom localisation file, and the mask
 * image refusals. Every refusal leaves the mod byte-identical.
 */

const cleanup: Array<() => Promise<void>> = [];

afterEach(async () => {
  for (const action of cleanup.splice(0).reverse()) await action();
});

interface PublicResult {
  status: string;
  code: string;
  blockers: Array<{ code: string; message: string; details?: Record<string, unknown> }>;
  diagnostics: Array<{ code: string; severity: string; message: string }>;
}

/** The island over the whole sea cell of row 1, column 5 (352..416 x 64..128). */
const CELL = rowOneCell(5);
const OVER_CELL = discIsland(384, 96, 52);

async function fixture(extra: Record<string, string> = {}) {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-map-landmass-absorb-'));
  cleanup.push(() => rm(root, { recursive: true, force: true }));
  for (const kind of ['mod', 'game']) await mkdir(path.join(root, kind));
  const modRoot = path.join(root, 'mod');
  await writeLandmassWorld(modRoot, extra);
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
            name: 'Map landmass absorb fixture',
            root: modRoot,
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
  const client = new Client({ name: 'map-landmass-absorb-test', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  cleanup.push(async () => {
    await client.close();
    await server.close();
  });
  return { client, modRoot };
}

function landmass(extra: Record<string, unknown> = {}) {
  return {
    id: 'isle',
    kind: 'add_landmass',
    geography: OVER_CELL,
    seed: 1,
    absorbCoveredSeaProvinces: true,
    states: { owner: 'AAA', provincesPerState: 3 },
    region: { name: 'Isle' },
    ...extra,
  };
}

async function rewrite(
  client: Client,
  operation: Record<string, unknown>,
): Promise<{ isError: boolean; content: PublicResult | undefined }> {
  // The synthetic world has four-province corners of its own (32-pixel land cells beside 64-pixel
  // sea cells); a stated baseline accepts what was there before, as on any imperfect map.
  const inspected = await client.callTool({
    name: 'hoi4.map_inspect',
    arguments: { workspaceId: 'test' },
  });
  const baseline = (inspected.structuredContent as { data?: { baselineFingerprint?: string } }).data
    ?.baselineFingerprint;
  const result = await client.callTool({
    name: 'hoi4.map_rewrite',
    arguments: { workspaceId: 'test', baselineFingerprint: baseline, operations: [operation] },
  });
  // An error result carries its blockers as JSON text.
  const text = (result.content as Array<{ type: string; text?: string }>).find(
    ({ type }) => type === 'text',
  )?.text;
  const parsed = (() => {
    try {
      return text === undefined ? undefined : (JSON.parse(text) as PublicResult);
    } catch {
      return undefined;
    }
  })();
  return {
    isError: result.isError === true,
    content:
      (result.structuredContent as unknown as PublicResult | undefined) ??
      (result.isError === true ? parsed : undefined),
  };
}

function codes(result: { content: PublicResult | undefined }): string[] {
  return [...(result.content?.blockers ?? []), ...(result.content?.diagnostics ?? [])].map(
    ({ code }) => code,
  );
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

/** Every file under `root` with its bytes, to prove a refusal changed nothing. */
async function snapshot(root: string): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  async function walk(directory: string): Promise<void> {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const full = path.join(directory, entry.name);
      const relative = path.relative(root, full).replaceAll('\\', '/');
      if (relative.startsWith('.hoi4')) continue;
      if (entry.isDirectory()) await walk(full);
      else out[relative] = (await readFile(full)).toString('base64');
    }
  }
  await walk(root);
  return out;
}

describe('add_landmass absorbing a covered sea province', () => {
  it('absorbs the province into the island, edits only its old region and writes names where asked', async () => {
    const { client, modRoot } = await fixture();
    const errorsBefore = await errorFindings(client);
    const region3 = await readFile(path.join(modRoot, 'map/strategicregions/3-sea.txt'), 'utf8');
    const written = await rewrite(
      client,
      landmass({ localisation: { file: 'localisation/english/isle_names_l_english.yml' } }),
    );
    expect(written.isError, JSON.stringify(written.content)).toBe(false);
    expect(written.content?.status, JSON.stringify(written.content?.blockers)).toBe('ok');

    const definitions = await readFile(path.join(modRoot, 'map/definition.csv'), 'utf8');
    expect(definitions).toMatch(new RegExp(`^${String(CELL)};\\d+;\\d+;77;land;`, 'mu'));
    const region7 = await readFile(path.join(modRoot, 'map/strategicregions/7-sea.txt'), 'utf8');
    expect(/provinces=\{([^}]*)\}/u.exec(region7)?.[1]?.trim().split(/\s+/u)).toEqual([
      String(rowOneCell(6)),
      String(rowOneCell(7)),
    ]);
    expect(await readFile(path.join(modRoot, 'map/strategicregions/3-sea.txt'), 'utf8')).toBe(
      region3,
    );
    const names = await readFile(
      path.join(modRoot, 'localisation/english/isle_names_l_english.yml'),
      'utf8',
    );
    expect(names).toMatch(/STRATEGICREGION_\d+:\d* "Isle"/u);
    await expect(
      stat(path.join(modRoot, 'localisation/english/map_landmass_isle_l_english.yml')),
    ).rejects.toThrow();
    const errorsAfter = await errorFindings(client);
    expect(errorsAfter.filter((finding) => !errorsBefore.includes(finding))).toEqual([]);
  }, 300_000);

  it('refuses a covered sea province when the option is off', async () => {
    const { client, modRoot } = await fixture();
    const before = await snapshot(modRoot);
    const { absorbCoveredSeaProvinces: _absorb, ...withoutOption } = landmass();
    const refused = await rewrite(client, withoutOption);
    expect(codes(refused)).toContain('MAP_LANDMASS_SEA_SPLIT');
    expect(await snapshot(modRoot)).toEqual(before);
  }, 300_000);

  it('refuses to absorb a province a fleet is located in', async () => {
    const { client, modRoot } = await fixture({
      'history/units/AAA_naval.txt': `units = {\n\tfleet = {\n\t\tname = "Home Fleet"\n\t\tnaval_base = 1\n\t\ttask_force = {\n\t\t\tname = "First"\n\t\t\tlocation = ${String(CELL)}\n\t\t}\n\t}\n}\n`,
    });
    const before = await snapshot(modRoot);
    const refused = await rewrite(client, landmass());
    expect(codes(refused)).toContain('MAP_LANDMASS_SEA_REFERENCED');
    expect(JSON.stringify(refused.content)).toContain('history/units/AAA_naval.txt');
    expect(await snapshot(modRoot)).toEqual(before);
  }, 300_000);

  it('refuses to absorb a province an event or another common script names', async () => {
    for (const [file, text] of [
      [
        'events/isle.txt',
        `add_namespace = isle\ncountry_event = {\n\tid = isle.1\n\toption = {\n\t\tname = isle.1.a\n\t\tlaunch_nuke = { province = ${String(CELL)} }\n\t}\n}\n`,
      ],
      [
        'common/scripted_guis/isle.txt',
        `scripted_gui = { isle = { effects = { x = { set_province_controller = ${String(CELL)} } } } }\n`,
      ],
    ] as const) {
      const { client, modRoot } = await fixture({ [file]: text });
      const before = await snapshot(modRoot);
      const refused = await rewrite(client, landmass());
      expect(codes(refused), file).toContain('MAP_LANDMASS_SEA_REFERENCED');
      expect(JSON.stringify(refused.content), file).toContain(file);
      expect(await snapshot(modRoot)).toEqual(before);
    }
  }, 600_000);
});

describe('add_landmass mask image refusals', () => {
  async function maskFixture() {
    const ready = await fixture();
    const pixels = new Uint8Array(40 * 40 * 3);
    for (let y = 8; y < 32; y += 1)
      for (let x = 8; x < 32; x += 1) pixels.set([255, 255, 255], (y * 40 + x) * 3);
    await writeFile(
      path.join(ready.modRoot, 'mask.bmp'),
      createBmp({ width: 40, height: 40, bitsPerPixel: 24, rgbBytes: pixels }),
    );
    return ready;
  }

  function masked(maskImage: Record<string, unknown>) {
    return {
      id: 'isle',
      kind: 'add_landmass',
      geography: { version: 1 },
      maskImage,
      seed: 1,
      states: { owner: 'AAA' },
    };
  }

  it('adds an island drawn as a mask image', async () => {
    const { client, modRoot } = await maskFixture();
    const countRows = async () =>
      (await readFile(path.join(modRoot, 'map/definition.csv'), 'utf8')).trimEnd().split(/\r?\n/u)
        .length;
    const rowsBefore = await countRows();
    const result = await rewrite(client, masked({ path: 'mask.bmp', x: 300, y: 100 }));
    expect(result.content?.status, JSON.stringify(result.content?.blockers)).toBe('ok');
    expect(await countRows()).toBeGreaterThan(rowsBefore);
  }, 300_000);

  it('refuses a path outside the mod, an unsupported format, an oversized file and a mask past the map', async () => {
    const { client, modRoot } = await maskFixture();
    await writeFile(path.join(modRoot, 'mask.gif'), 'GIF89a');
    await writeFile(path.join(modRoot, 'huge.bmp'), '');
    await truncate(path.join(modRoot, 'huge.bmp'), LANDMASS_MASK_MAX_BYTES + 1);
    const before = await snapshot(modRoot);
    const cases: Array<[{ path: string; x: number; y: number }, RegExp]> = [
      [{ path: '../outside.bmp', x: 280, y: 100 }, /./u],
      [{ path: 'mask.gif', x: 280, y: 100 }, /MAP_LANDMASS_MASK_PATH_INVALID/u],
      [{ path: 'huge.bmp', x: 280, y: 100 }, /MAP_LANDMASS_MASK_TOO_LARGE/u],
      [{ path: 'mask.bmp', x: 492, y: 100 }, /MAP_LANDMASS_AT_EDGE/u],
    ];
    for (const [maskImage, expected] of cases) {
      const result = await rewrite(client, masked(maskImage));
      const text = JSON.stringify(result.content ?? result);
      expect(result.isError || result.content?.status !== 'ok', text).toBe(true);
      expect(text, maskImage.path).toMatch(expected);
    }
    expect(await snapshot(modRoot)).toEqual(before);
  }, 600_000);
});
