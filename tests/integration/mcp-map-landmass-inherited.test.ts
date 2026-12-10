import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import { discIsland, landmassProvinceAt, writeLandmassWorld } from '../helpers/landmass-world.js';

/**
 * Issue 357: `add_landmass` on a map the mod inherits from the game. The synthetic world of
 * tests/helpers/landmass-world.ts is written to the game root, not the mod, with findings of its
 * own: 150 unit positions that lie in another province and one sea province with a wrong coastal
 * flag, as the base game's map has thousands. The island copies `definition.csv` and
 * `unitstacks.txt` into the mod, so the validation after it reports those old findings at mod
 * paths. With a stated baseline they are pre-existing findings outside the write and do not
 * block it. Without one the refusal names what it counted and the remedy.
 */

const cleanup: Array<() => Promise<void>> = [];

afterEach(async () => {
  for (const action of cleanup.splice(0).reverse()) await action();
});

interface PublicResult {
  status: string;
  code: string;
  changedFiles: string[];
  blockers: Array<{ code: string; message: string; details?: Record<string, unknown> }>;
  diagnostics: Array<{ code: string; severity: string; message: string }>;
}

/** A sea province away from the island whose coastal flag the game file gets wrong. */
const WRONG_COASTAL = landmassProvinceAt(300, 230);
const BAD_POSITIONS = 150;

async function fixture() {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-map-inherited-'));
  cleanup.push(() => rm(root, { recursive: true, force: true }));
  const modRoot = path.join(root, 'mod');
  const gameRoot = path.join(root, 'game');
  for (const directory of [modRoot, gameRoot]) await mkdir(directory);
  // Every land province (ids 1 to 18) gets unit positions in the sea
  // pixels of the bottom row, far from the island.
  const unitstacks = Array.from({ length: BAD_POSITIONS }, (_, index) => {
    const province = 1 + (index % 18);
    const type = Math.floor(index / 18);
    return `${String(province)};${String(type)};${String(470 + (index % 10))}.00;9.50;${String(20 + (Math.floor(index / 10) % 5))}.00;0.00;0.00`;
  }).join('\n');
  await writeLandmassWorld(gameRoot, { 'map/unitstacks.txt': `${unitstacks}\n` });
  const definitionPath = path.join(gameRoot, 'map', 'definition.csv');
  const definitions = await readFile(definitionPath, 'utf8');
  const wrong = new RegExp(`^(${String(WRONG_COASTAL)};\\d+;\\d+;\\d+;sea;)false;`, 'mu');
  expect(definitions).toMatch(wrong);
  await writeFile(definitionPath, definitions.replace(wrong, '$1true;'));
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
            name: 'Inherited map fixture',
            root: modRoot,
            gameRoot,
            artifactRoot: path.join(runtimeRoot, 'artifacts'),
            cacheRoot: path.join(runtimeRoot, 'cache'),
          },
        ],
      }),
    ),
  );
  await engine.initialize();
  const server = createMcpServer(engine);
  const client = new Client({ name: 'map-inherited-test', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  cleanup.push(async () => {
    await client.close();
    await server.close();
  });
  return { client, modRoot };
}

/** A small island inside sea row 2, away from the bad positions and WRONG_COASTAL. */
const ISLAND = {
  id: 'isle',
  kind: 'add_landmass',
  geography: discIsland(400, 160, 20),
  seed: 1,
  states: { owner: 'AAA', provincesPerState: 3 },
  region: { name: 'Isle' },
};

async function fingerprint(client: Client): Promise<string> {
  const inspected = await client.callTool({
    name: 'hoi4.map_inspect',
    arguments: { workspaceId: 'test' },
  });
  const value = (inspected.structuredContent as { data?: { baselineFingerprint?: string } }).data
    ?.baselineFingerprint;
  expect(value).toMatch(/^[0-9a-f]{64}$/u);
  return value!;
}

async function rewrite(
  client: Client,
  baselineFingerprint: string | undefined,
): Promise<{ isError: boolean; content: PublicResult | undefined }> {
  const result = await client.callTool({
    name: 'hoi4.map_rewrite',
    arguments: {
      workspaceId: 'test',
      ...(baselineFingerprint === undefined ? {} : { baselineFingerprint }),
      operations: [ISLAND],
    },
  });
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

describe('add_landmass on an inherited map with pre-existing findings (issue 357)', () => {
  it('writes the island with a stated baseline and leaves the old findings as they were', async () => {
    const { client, modRoot } = await fixture();
    const written = await rewrite(client, await fingerprint(client));
    expect(written.isError, JSON.stringify(written.content?.blockers)).toBe(false);
    expect(written.content?.status, JSON.stringify(written.content?.blockers)).toBe('ok');
    expect(written.content?.changedFiles).toEqual(
      expect.arrayContaining(['map/definition.csv', 'map/unitstacks.txt']),
    );
    // The game's rows came into the mod unchanged, with the island's rows after them.
    const unitstacks = await readFile(path.join(modRoot, 'map', 'unitstacks.txt'), 'utf8');
    expect(unitstacks.split('\n').filter((line) => line.includes(';9.50;')).length).toBe(
      BAD_POSITIONS,
    );
    // After the write, the only errors are the ones the game's files already had.
    const after = await client.callTool({
      name: 'hoi4.map_inspect',
      arguments: { workspaceId: 'test' },
    });
    const errors = (
      (after.structuredContent as unknown as PublicResult | undefined)?.diagnostics ?? []
    ).filter(({ severity }) => severity === 'error' || severity === 'blocker');
    const unexpected = errors.filter(
      ({ code, message }) =>
        !(
          (code === 'MAP_UNIT_POSITION_INVALID' &&
            Number(/province (\d+) /u.exec(message)?.[1]) <= 18) ||
          (code === 'MAP_COASTAL_MISMATCH' &&
            message.startsWith(`Province ${String(WRONG_COASTAL)} `))
        ),
    );
    expect(unexpected).toEqual([]);
    expect(errors.some(({ code }) => code === 'MAP_UNIT_POSITION_INVALID')).toBe(true);
  }, 300_000);

  it('refuses without a baseline, names what it counted and the remedy, and writes nothing', async () => {
    const { client, modRoot } = await fixture();
    const refused = await rewrite(client, undefined);
    expect(refused.isError).toBe(true);
    expect(refused.content?.code).toBe('REWRITE_STRUCTURE_LIMIT');
    const details = refused.content?.blockers[0]?.details ?? {};
    expect(details).toMatchObject({ baselineStated: false });
    expect(details.remedy).toEqual(expect.stringContaining('baselineFingerprint'));
    expect(details.blockingCodes).toEqual(expect.stringContaining('MAP_UNIT_POSITION_INVALID'));
    await expect(readFile(path.join(modRoot, 'map', 'unitstacks.txt'))).rejects.toThrow();
  }, 300_000);

  it('says so when the stated baseline is stale, and writes nothing', async () => {
    const { client, modRoot } = await fixture();
    const refused = await rewrite(client, 'a'.repeat(64));
    expect(refused.isError).toBe(true);
    expect(refused.content?.code).toBe('REWRITE_STRUCTURE_LIMIT');
    const details = refused.content?.blockers[0]?.details ?? {};
    expect(details).toMatchObject({ baselineStated: true, baselineMatched: false });
    expect(details.remedy).toEqual(expect.stringContaining('does not match'));
    await expect(readFile(path.join(modRoot, 'map', 'unitstacks.txt'))).rejects.toThrow();
  }, 300_000);
});
