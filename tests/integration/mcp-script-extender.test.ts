import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

const close: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of close.splice(0).reverse()) await action();
});

/** A mod that closes a state for good, without a stub or a fallback, and reads a random weight. */
const FILES: Readonly<Record<string, string>> = {
  'descriptor.mod': 'name="Extender mod"\n',
  'events/shut.txt':
    'add_namespace = shut\ncountry_event = {\n  id = shut.1\n  immediate = {\n    64 = { set_state_flag = hse_closed }\n  }\n}\n',
  'common/decisions/shut.txt':
    'shut = {\n  shut_now = {\n    ai_will_do = { base = constant:shut.weight }\n  }\n}\n',
};

async function connect() {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-hse-mcp-'));
  close.push(() => rm(root, { recursive: true, force: true }));
  const mod = path.join(root, 'mod');
  for (const [name, text] of Object.entries(FILES)) {
    await mkdir(path.dirname(path.join(mod, name)), { recursive: true });
    await writeFile(path.join(mod, name), text);
  }
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [{ id: 'hse', name: 'Extender mod', root: mod }],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  const client = new Client({ name: 'hse-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  close.push(async () => {
    await client.close();
    await server.close();
  });
  return async (name: string, args: Record<string, unknown>) => {
    const result = await client.callTool({ name, arguments: { workspaceId: 'hse', ...args } });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    return (result.structuredContent as { data: Record<string, unknown> }).data;
  };
}

describe.skipIf(!process.env.HOI4_ENGINE)('the script extender through a client', () => {
  it('reports the rules in a file check, the guard and the whole mod', async () => {
    const call = await connect();
    const validated = await call('hoi4.script_validate', { path: 'events/shut.txt' });
    const found = (validated.findings as Array<{ code: string; line: number }>).filter(({ code }) =>
      code.startsWith('HSE_'),
    );
    expect(found.map(({ code, line }) => [code, line]).sort()).toEqual([
      ['HSE_NEVER_REOPENED', 5],
      ['HSE_NO_FALLBACK', 5],
      ['HSE_STUB_MISSING', 5],
    ]);

    const guard = await call('hoi4.script_guard', {
      paths: ['events/shut.txt', 'common/decisions/shut.txt'],
    });
    // Without a game the flag command itself is undocumented, so only the rules are asked for.
    expect(guard.verdict).not.toBe('clean');
    expect((guard.problems as Array<{ code: string }>).map(({ code }) => code)).toContain(
      'LINT_CONSTANT_BASE_RANDOM',
    );

    const health = await call('hoi4.mod_health', { checks: ['engine_check'] });
    expect((health.problems as Array<{ code: string }>).map(({ code }) => code)).toEqual(
      expect.arrayContaining(['HSE_STUB_MISSING', 'LINT_CONSTANT_BASE_RANDOM']),
    );
  });

  it('answers what the extender can do, and the hit can be read', async () => {
    const call = await connect();
    const search = await call('hoi4.reference_search', {
      query: 'script extender close a border',
    });
    const hit = (search.results as Array<{ id: string; revision: string; path: string }>).find(
      ({ path: file }) => file === 'script-extender.md',
    )!;
    expect(hit).toBeDefined();
    const read = await call('hoi4.reference_read', { id: hit.id, revision: hit.revision });
    expect(read.text).toContain('hse_');
    const skill = await call('hoi4.skill', { name: 'script-extender' });
    expect((skill.skill as { text: string }).text).toContain('set_global_flag = hse_border_closed');
  });
});
