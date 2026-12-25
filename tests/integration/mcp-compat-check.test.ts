import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import {
  compatModDataSchema,
  compatPatchDataSchema,
  compatPlaysetDataSchema,
} from '../../src/hoi4_agent_tools/schemas/compat.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

/**
 * hoi4.compat_check through an MCP client. Patch mode runs with a fake `hoi4-engine` script that
 * answers `check` with a written report; the mod and playset modes run on the built engine. No
 * game files and no third-party mod files are involved.
 */
const FAKE_ENGINE = `import { readFileSync } from 'node:fs';
const report = JSON.parse(readFileSync(process.env.FAKE_CHECK_FILE, 'utf8'));
report.inputs.game_version = process.env.FAKE_BUILD ?? '1.0';
process.stdout.write(JSON.stringify(report));
`;

const close: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of close.splice(0).reverse()) await action();
});

async function write(root: string, relative: string, text: string): Promise<void> {
  const file = path.join(root, ...relative.split('/'));
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, text);
}

/** Alpha calls a vanilla scripted effect; Beta, and a Workshop copy of it, replace that folder. */
async function connect(fake = false) {
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), 'hoi4-compat-mcp-')));
  const previous = {
    HOI4_ENGINE: process.env.HOI4_ENGINE,
    FAKE_CHECK_FILE: process.env.FAKE_CHECK_FILE,
    FAKE_BUILD: process.env.FAKE_BUILD,
  };
  close.push(async () => {
    for (const [key, value] of Object.entries(previous))
      if (value === undefined) Reflect.deleteProperty(process.env, key);
      else process.env[key] = value;
    await rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });
  const game = path.join(root, 'steamapps', 'common', 'Hearts of Iron IV');
  const alpha = path.join(root, 'alpha');
  const beta = path.join(root, 'beta');
  const parent = 'name="Beta"\nreplace_path="common/scripted_effects"\n';
  await write(game, 'events/e.txt', 'one\ntwo\n');
  await write(game, 'common/scripted_effects/g.txt', 'vanilla_effect = { add_stability = 0.1 }\n');
  await write(alpha, 'descriptor.mod', 'name="Alpha"\n');
  await write(
    alpha,
    'events/a.txt',
    'add_namespace = a\ncountry_event = {\n id = a.1\n immediate = { vanilla_effect = yes }\n}\n',
  );
  await write(beta, 'descriptor.mod', parent);
  await write(
    root,
    'steamapps/workshop/content/394360/123/descriptor.mod',
    parent.replace('Beta', 'Workshop Beta'),
  );
  if (fake) {
    await write(
      root,
      'check.json',
      JSON.stringify({
        schema: 'hoi4-engine-report/1',
        engine_version: 'fake',
        verdict: 'pass',
        inputs: {
          layers: [
            { kind: 'game', name: 'game', path: game, replace_paths: [] },
            { kind: 'mod', name: 'Alpha', path: alpha, replace_paths: [] },
          ],
          game_version: '1.0',
        },
        summary: { errors: 0, warnings: 0, infos: 0, by_code: {} },
        stats: {},
        overrides: [{ path: 'events/e.txt', winner: 'Alpha', replaced: ['game:events/e.txt'] }],
        findings: [],
      }),
    );
    await write(root, 'fake-engine.mjs', FAKE_ENGINE);
    process.env.HOI4_ENGINE = path.join(root, 'fake-engine.mjs');
    process.env.FAKE_CHECK_FILE = path.join(root, 'check.json');
    process.env.FAKE_BUILD = '1.0';
  }
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [
        { id: 'alpha', name: 'Alpha', root: alpha, gameRoot: game, includeGameDlc: false },
        { id: 'beta', name: 'Beta', root: beta, gameRoot: game, includeGameDlc: false },
      ],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  const mcp = new Client({ name: 'compat-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await mcp.connect(clientTransport);
  close.push(async () => {
    await mcp.close();
    await server.close();
  });
  return {
    root,
    game,
    call: (args: Record<string, unknown>) =>
      mcp.callTool({ name: 'hoi4.compat_check', arguments: { workspaceId: 'alpha', ...args } }),
    tools: () => mcp.listTools(),
  };
}

interface Structured {
  status: string;
  code: string;
  validation: { passed: boolean };
  blockers: Array<{ code: string }>;
  data: unknown;
}

describe('hoi4.compat_check through MCP', () => {
  it('is advertised read-only', async () => {
    const { tools } = await connect();
    const tool = (await tools()).tools.find(({ name }) => name === 'hoi4.compat_check');
    expect(tool?.annotations).toMatchObject({
      readOnlyHint: true,
      destructiveHint: false,
      idempotentHint: true,
      openWorldHint: false,
    });
  });

  it.skipIf(!process.env.HOI4_ENGINE)(
    'reports a call the other mod removes, and never calls the pair compatible',
    async () => {
      const { call } = await connect();
      for (const other of ['beta', '123']) {
        const result = await call({ mode: 'mod', other });
        expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
        const structured = result.structuredContent as unknown as Structured;
        expect(structured.code).toBe('COMPAT_MOD_CHECKED');
        expect(structured.validation.passed).toBe(false);
        const data = compatModDataSchema.parse(structured.data);
        expect(data.verdict).toBe('conflicts');
        expect(data.loadOrders[0]?.missingReferences).toMatchObject([
          { kind: 'scripted_effect', count: 1, items: [{ name: 'vanilla_effect' }] },
        ]);
      }
    },
  );

  it.skipIf(!process.env.HOI4_ENGINE)(
    'lists what an ordered playset no longer defines',
    async () => {
      const { call } = await connect();
      const result = await call({ mode: 'playset', playset: ['123'] });
      expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
      const structured = result.structuredContent as unknown as Structured;
      expect(structured.code).toBe('COMPAT_PLAYSET_CHECKED');
      const data = compatPlaysetDataSchema.parse(structured.data);
      expect(data.verdict).toBe('missing_references');
      expect(data.loadOrder.map(({ id }) => id)).toEqual(['123', 'alpha']);
      expect(data.missingReferences).toMatchObject([
        { kind: 'scripted_effect', items: [{ name: 'vanilla_effect', layer: 'Alpha' }] },
      ]);
    },
  );

  it('refuses an unknown other mod and a missing other', async () => {
    const { call } = await connect();
    const unknown = await call({ mode: 'mod', other: 'no_such_mod' });
    expect(unknown.isError).toBe(true);
    expect(JSON.stringify(unknown.structuredContent)).toContain('WORKSPACE_NOT_REGISTERED');
    const missing = await call({ mode: 'mod' });
    expect(missing.isError).toBe(true);
    expect(JSON.stringify(missing.content)).toContain('other');
  });

  it('records a baseline and then reports what a game update changed', async () => {
    const { call, game } = await connect(true);
    const first = await call({ mode: 'patch' });
    expect(first.isError, JSON.stringify(first.content)).not.toBe(true);
    const baseline = first.structuredContent as unknown as Structured;
    expect(baseline.code).toBe('COMPAT_PATCH_CHECKED');
    const base = compatPatchDataSchema.parse(baseline.data);
    expect(base.recorded).toMatchObject({ build: '1.0', files: 1 });
    expect(base.comparison).toBeNull();
    process.env.FAKE_BUILD = '1.1';
    await writeFile(path.join(game, 'events', 'e.txt'), 'one\nTWO\nthree\n');
    const second = await call({ mode: 'patch' });
    const compared = compatPatchDataSchema.parse(
      (second.structuredContent as unknown as Structured).data,
    );
    expect(compared.comparison).toMatchObject({ from: '1.0', to: '1.1', changed: 1 });
    expect(compared.comparison?.files[0]).toMatchObject({
      path: 'events/e.txt',
      change: 'changed',
      linesAdded: 2,
      linesRemoved: 1,
    });
    expect(compared.comparison?.files[0]?.firstHunk).toContain('+TWO');
  });
});
