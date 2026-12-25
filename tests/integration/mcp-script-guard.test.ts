import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { ENGINE_BINARY_ENV } from '../../src/hoi4_agent_tools/core/engine-client.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

const close: Array<() => Promise<void>> = [];
const savedEngine = process.env.HOI4_ENGINE;
afterEach(async () => {
  if (savedEngine === undefined) delete process.env.HOI4_ENGINE;
  else process.env.HOI4_ENGINE = savedEngine;
  for (const action of close.splice(0).reverse()) await action();
});

async function connect(engine: 'real' | 'none') {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-guard-mcp-'));
  close.push(() => rm(root, { recursive: true, force: true }));
  const mod = path.join(root, 'mod');
  await mkdir(path.join(mod, 'events'), { recursive: true });
  await writeFile(path.join(mod, 'descriptor.mod'), 'name="Guard mod"\n');
  await writeFile(
    path.join(mod, 'events', 'guard.txt'),
    'add_namespace = guard\ncountry_event = {\n  id = guard.1\n  immediate = { add_politcal_power = 10 }\n}\n',
  );
  if (engine === 'none') process.env[ENGINE_BINARY_ENV] = path.join(root, 'no-engine-here.exe');
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      // The game's documentation is what makes a name invented.
      workspaces: [
        {
          id: 'guard',
          name: 'Guard mod',
          root: mod,
          gameRoot: path.resolve('engine/fixtures/game'),
        },
      ],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  const client = new Client({ name: 'guard-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  close.push(async () => {
    await client.close();
    await server.close();
  });
  return client;
}

describe('script guard through a client', () => {
  it('reports an invented effect in the file just written, with the real name', async () => {
    const client = await connect('real');
    const result = await client.callTool({
      name: 'hoi4.script_guard',
      arguments: { workspaceId: 'guard' },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    expect(result.structuredContent).toMatchObject({
      code: 'SCRIPT_GUARD_CHECKED',
      validation: { passed: false },
      data: {
        verdict: 'invented',
        filesChecked: 1,
        invented: [
          {
            name: 'add_politcal_power',
            kind: 'effect',
            path: 'events/guard.txt',
            line: 4,
            suggestion: 'add_political_power',
          },
        ],
      },
    });
  });

  it('says so when the engine is not available', async () => {
    const client = await connect('none');
    const result = await client.callTool({
      name: 'hoi4.script_guard',
      arguments: { workspaceId: 'guard', paths: ['events/guard.txt'] },
    });
    expect(result.isError).toBe(true);
    expect(result.structuredContent).toMatchObject({ code: 'ENGINE_UNAVAILABLE' });
  });

  it('refuses a path outside the mod', async () => {
    const client = await connect('real');
    const result = await client.callTool({
      name: 'hoi4.script_guard',
      arguments: { workspaceId: 'guard', paths: ['../elsewhere.txt'] },
    });
    expect(result.isError).toBe(true);
    expect(result.structuredContent).toMatchObject({ code: 'SCRIPT_GUARD_PATH_OUTSIDE_MOD' });
  });
});
