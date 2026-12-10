import { cp, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

interface RenderResult {
  status: 'ok' | 'blocked' | 'error';
  code: string;
  diagnostics: Array<{ code: string; severity: string }>;
  artifacts: Array<{ mimeType: string }>;
  validation: { passed: boolean };
  blockers: Array<{ code: string; message: string }>;
  data: Record<string, unknown>;
}

const repositoryRoot = path.resolve(import.meta.dirname, '..', '..');
const cleanup: Array<() => Promise<void>> = [];

afterEach(async () => {
  await Promise.all(cleanup.splice(0).map((callback) => callback()));
});

async function connect(id: string, fixture: string, edit: (mod: string) => Promise<void>) {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-render-incomplete-'));
  const mod = path.join(temporary, 'mod');
  await cp(path.join(repositoryRoot, 'fixtures', fixture, 'workspace'), mod, { recursive: true });
  await edit(mod);
  const configuration = serverConfigurationSchema.parse({
    version: 1,
    serverStateRoot: path.join(temporary, 'server-state'),
    workspaces: [{ id, name: id, root: mod }],
  });
  const engine = new CoreEngine(await WorkspaceResolver.create(configuration));
  await engine.initialize();
  const server = createMcpServer(engine);
  const client = new Client({ name: 'render-incomplete', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport as unknown as Transport);
  await client.connect(clientTransport as unknown as Transport);
  cleanup.push(
    async () => client.close(),
    async () => server.close(),
    async () => rm(temporary, { recursive: true, force: true }),
  );
  return client;
}

async function replaceInFile(file: string, from: string, to: string): Promise<void> {
  const source = await readFile(file, 'utf8');
  expect(source).toContain(from);
  await writeFile(file, source.replaceAll(from, to));
}

describe('renders with error diagnostics are not plain ok', () => {
  it('focus_render whose icon sprite is not defined answers blocked, keeps the picture and the findings', async () => {
    const relativePath = 'common/national_focus/synthetic_acceptance.txt';
    const client = await connect('focus', 'focus', (mod) =>
      replaceInFile(
        path.join(mod, 'interface', 'synthetic_acceptance.gfx'),
        'name = "GFX_synthetic_focus"',
        'name = "GFX_unrelated_sprite"',
      ),
    );
    const result = (
      await client.callTool(
        {
          name: 'hoi4.focus_render',
          arguments: { workspaceId: 'focus', relativePath, treeId: 'synthetic_acceptance_tree' },
        },
        undefined,
        { timeout: 120_000 },
      )
    ).structuredContent as unknown as RenderResult;
    expect(result.diagnostics).toContainEqual(
      expect.objectContaining({ code: 'FOCUS_ICON_REFERENCE_MISSING', severity: 'error' }),
    );
    expect(result.status).toBe('blocked');
    expect(result.code).toBe('FOCUS_RASTERIZED');
    expect(result.data.incomplete).toBe(true);
    expect(result.validation.passed).toBe(false);
    expect(result.blockers.map(({ code }) => code)).toContain('FOCUS_ICON_REFERENCE_MISSING');
    expect(result.artifacts.some(({ mimeType }) => mimeType === 'image/png')).toBe(true);
  }, 180_000);

  it('gui_render with a missing sprite and a missing font answers blocked, keeps the picture', async () => {
    const client = await connect('gui', 'gui', async (mod) => {
      const gui = path.join(mod, 'interface', 'synthetic_acceptance.gui');
      await replaceInFile(gui, '"GFX_syn_panel"', '"GFX_sprite_nobody_defined"');
      await replaceInFile(gui, 'font = "synthetic_fixture_font"', 'font = "font_nobody_defined"');
    });
    const result = (
      await client.callTool(
        {
          name: 'hoi4.gui_render',
          arguments: { workspaceId: 'gui', windowName: 'synthetic_gui_window' },
        },
        undefined,
        { timeout: 120_000 },
      )
    ).structuredContent as unknown as RenderResult;
    const errors = result.diagnostics.filter(({ severity }) => severity === 'error');
    expect(errors.length).toBeGreaterThan(0);
    expect(result.status).toBe('blocked');
    expect(result.code).toBe('GUI_RENDERED');
    expect(result.data.incomplete).toBe(true);
    expect(result.validation.passed).toBe(false);
    expect(result.blockers.length).toBeGreaterThan(0);
    expect(result.artifacts.some(({ mimeType }) => mimeType === 'image/png')).toBe(true);
  }, 180_000);
});
