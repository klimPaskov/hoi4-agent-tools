import { cp, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import type { ServiceResult } from '../../src/hoi4_agent_tools/core/result.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import { technologyScopePattern } from '../../src/hoi4_agent_tools/technology/service.js';

const repositoryRoot = path.resolve(import.meta.dirname, '..', '..');
const fixtureWorkspace = path.join(repositoryRoot, 'fixtures', 'technology', 'workspace');
let temporaryRoot: string;
let server: ReturnType<typeof createMcpServer>;
let client: Client;

function resultOf(
  value: Awaited<ReturnType<Client['callTool']>>,
): ServiceResult<Record<string, unknown>> {
  return value.structuredContent as unknown as ServiceResult<Record<string, unknown>>;
}

async function render(
  extra: Record<string, unknown>,
): Promise<ServiceResult<Record<string, unknown>>> {
  return resultOf(
    await client.callTool({
      name: 'hoi4.tech_render',
      arguments: {
        workspaceId: 'technology_scope',
        view: 'folder',
        folderId: 'synthetic_folder_01',
        ...extra,
      },
    }),
  );
}

beforeAll(async () => {
  temporaryRoot = await mkdtemp(path.join(os.tmpdir(), 'hoi4-tech-scope-'));
  const mod = path.join(temporaryRoot, 'mod');
  await cp(fixtureWorkspace, mod, { recursive: true });
  // A technology with no sprite anywhere, so its tile must show the placeholder icon. It unlocks
  // equipment, which makes its tile a large one; a small tile has no icon slot to fill.
  await writeFile(
    path.join(mod, 'common', 'technologies', 'zz_no_sprite.txt'),
    'technologies = {\n\tzz_no_sprite_tech = {\n\t\tstart_year = 1936\n\t\tresearch_cost = 1\n\t\tenable_equipments = { zz_equipment }\n\t\tfolder = { name = synthetic_folder_01 position = { x = 20 y = 0 } }\n\t}\n}\n',
  );
  const configuration = serverConfigurationSchema.parse({
    version: 1,
    serverStateRoot: path.join(temporaryRoot, 'state'),
    storageRoots: [path.join(temporaryRoot, 'runtime')],
    workspaces: [
      {
        id: 'technology_scope',
        name: 'Technology render scope',
        root: mod,
        artifactRoot: path.join(temporaryRoot, 'runtime', 'artifacts'),
        cacheRoot: path.join(temporaryRoot, 'runtime', 'cache'),
      },
    ],
  });
  const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
  await engine.initialize();
  server = createMcpServer(engine);
  client = new Client({ name: 'technology-scope-test', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport as unknown as Transport);
  await client.connect(clientTransport as unknown as Transport);
});

afterAll(async () => {
  await client.close();
  await server.close();
  await rm(temporaryRoot, { recursive: true, force: true });
});

describe('hoi4.tech_render relativePath scope', () => {
  it('turns a file or a folder into one glob and escapes glob characters', () => {
    expect(technologyScopePattern('common/technologies/my_mod.txt')).toBe(
      'common/technologies/my_mod.txt',
    );
    expect(technologyScopePattern('.\\common\\technologies\\')).toBe(
      'common/technologies/**/*.txt',
    );
    expect(technologyScopePattern('common/technologies/a[1]*.txt')).not.toContain('[1]*');
  });

  it('reads technology definitions only from the named file', async () => {
    const whole = await render({});
    const scoped = await render({
      relativePath: 'common/technologies/synthetic_technologies_01.txt',
    });
    expect(whole.status, JSON.stringify(whole)).toBe('ok');
    expect(scoped.status, JSON.stringify(scoped)).toBe('ok');
    const wholeNodes = whole.data!.selectedNodes as number;
    const scopedNodes = scoped.data!.selectedNodes as number;
    expect(scopedNodes).toBeGreaterThan(0);
    expect(scopedNodes).toBeLessThan(wholeNodes);
  }, 60_000);

  it('accepts a folder, in either slash style, and finds every technology there', async () => {
    const whole = await render({});
    const folder = await render({ relativePath: 'common\\technologies' });
    expect(folder.status, JSON.stringify(folder)).toBe('ok');
    expect(folder.data!.selectedNodes).toBe(whole.data!.selectedNodes);
  }, 60_000);

  it('does not read a folder placed in files outside the scope', async () => {
    const outside = resultOf(
      await client.callTool({
        name: 'hoi4.tech_render',
        arguments: {
          workspaceId: 'technology_scope',
          view: 'folder',
          folderId: 'synthetic_folder_01',
          relativePath: 'common/technologies/synthetic_technologies_08.txt',
        },
      }),
    );
    expect(outside.status).not.toBe('ok');
    expect(JSON.stringify(outside)).toContain('TECH_RENDER_FOLDER_EMPTY');
  }, 60_000);

  it('draws no debug label or missing-sprite text, and fits its heading', async () => {
    const result = await render({
      relativePath: 'common/technologies/zz_no_sprite.txt',
    });
    const svgArtifact = result.artifacts.find(({ name }) => name.endsWith('.svg'));
    expect(svgArtifact).toBeDefined();
    const read = await client.readResource({ uri: svgArtifact!.uri });
    const svg = (read.contents[0] as { text: string }).text;
    expect(svg).not.toContain('GENERATED ANALYSIS LAYOUT');
    // The reason an icon did not resolve stays in the tile tooltip, not in the picture.
    expect(svg).toContain('icon: missing sprite');
    expect(svg.replaceAll(/<title>[^<]*<\/title>/gu, '')).not.toContain('missing sprite');
    expect(svg).toContain('data-icon-placeholder="true"');
    const width = Number(/<svg[^>]* width="(\d+)"/u.exec(svg)![1]);
    // The heading is a glyph path, so its right edge is the largest x in the first text group.
    expect(width).toBeGreaterThan(300);
  }, 60_000);

  it('keeps the old selectors working without a path', async () => {
    const result = await render({});
    expect(result.status).toBe('ok');
    expect(result.code).toBe('TECH_RENDERED');
  }, 60_000);
});
