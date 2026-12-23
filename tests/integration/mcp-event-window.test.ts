import { cp, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

const cleanup: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of cleanup.splice(0).reverse()) await action();
});

const EVENTS = `add_namespace = evwin

country_event = {
	id = evwin.1
	title = evwin.1.t
	desc = evwin.1.d
	picture = GFX_synthetic_event_picture
	is_triggered_only = yes
	option = { name = evwin.1.a }
	option = { name = evwin.1.b }
}

news_event = {
	id = evwin.2
	title = evwin.2.t
	desc = { text = evwin.2.d_cond trigger = { has_country_flag = flag_a } }
	desc = { text = evwin.2.d }
	picture = GFX_missing_event_picture
	is_triggered_only = yes
	option = { name = evwin.2.a }
	option = { add_stability = 0.01 }
}

country_event = {
	id = evwin.3
	title = evwin.3.t
	desc = evwin.3.d
	is_triggered_only = yes
	option = { name = evwin.3.a }
}

country_event = {
	id = evwin.4
	hidden = yes
	is_triggered_only = yes
	option = { name = evwin.4.a }
}
`;

const LOCALISATION = `l_english:
 evwin.1.t:0 "A synthetic window"
 evwin.1.d:0 "The description of the first synthetic event."
 evwin.1.a:0 "Accept"
 evwin.1.b:0 "Refuse"
 evwin.2.t:0 "Synthetic news"
 evwin.2.d:0 "The unconditional description."
 evwin.2.d_cond:0 "The conditional description."
 evwin.2.a:0 "Read on"
 evwin.3.t:0 "No picture"
 evwin.3.d:0 "This event has no picture."
 evwin.3.a:0 "Fine"
`;

async function fixture(withWindow = true) {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-event-window-'));
  cleanup.push(() => rm(root, { recursive: true, force: true }));
  const mod = path.join(root, 'mod');
  await mkdir(path.join(mod, 'events'), { recursive: true });
  await mkdir(path.join(mod, 'localisation', 'english'), { recursive: true });
  await writeFile(path.join(mod, 'events', 'evwin.txt'), EVENTS);
  await writeFile(
    path.join(mod, 'localisation', 'english', 'evwin_l_english.yml'),
    `\uFEFF${LOCALISATION}`,
  );
  if (withWindow) {
    await mkdir(path.join(mod, 'interface'), { recursive: true });
    await cp(
      path.resolve('tests', 'fixtures', 'event-window', 'eventwindow.gui'),
      path.join(mod, 'interface', 'eventwindow.gui'),
    );
    await cp(
      path.resolve('tests', 'fixtures', 'event-window', 'eventwindow.gfx'),
      path.join(mod, 'interface', 'eventwindow.gfx'),
    );
    await cp(path.resolve('fixtures', 'gui', 'workspace', 'gfx'), path.join(mod, 'gfx'), {
      recursive: true,
    });
  }
  const runtimeRoot = path.join(root, 'runtime');
  const engine = new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(root, 'state'),
        storageRoots: [runtimeRoot],
        maxSharedTools: 1,
        workspaces: [
          {
            id: 'test',
            name: 'Event window fixture',
            root: mod,
            artifactRoot: path.join(runtimeRoot, 'artifacts'),
            cacheRoot: path.join(runtimeRoot, 'cache'),
          },
        ],
      }),
    ),
  );
  await engine.initialize();
  const server = createMcpServer(engine);
  const client = new Client({ name: 'event-window-test', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  cleanup.push(async () => {
    await client.close();
    await server.close();
  });
  return { client };
}

interface RenderedContent {
  structuredContent: {
    status: string;
    code: string;
    diagnostics: Array<{ code: string; severity: string }>;
    blockers: Array<{ code: string }>;
    artifacts: Array<{ name: string; mimeType: string }>;
    data: Record<string, unknown>;
  };
  content: Array<{ type: string; mimeType?: string; data?: string }>;
  isError?: boolean;
}

async function renderWindow(client: Client, eventId: string): Promise<RenderedContent> {
  return (await client.callTool(
    {
      name: 'hoi4.event_render',
      arguments: { workspaceId: 'test', view: 'window', selector: { kind: 'event', eventId } },
    },
    undefined,
    { timeout: TEST_TIMEOUT_MS },
  )) as unknown as RenderedContent;
}

/** A render rasterizes five variants and galleries; a loaded machine needs minutes. */
const TEST_TIMEOUT_MS = 300_000;
const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

describe('hoi4.event_render view window', { timeout: TEST_TIMEOUT_MS }, () => {
  it('renders the event popup as PNG artifacts and an inline image, marked offline', async () => {
    const { client } = await fixture();
    const result = await renderWindow(client, 'evwin.1');
    expect(result.isError).not.toBe(true);
    const { structuredContent } = result;
    expect(structuredContent.status).toBe('ok');
    expect(structuredContent.code).toBe('EVENT_WINDOW_RENDERED');
    expect(structuredContent.data).toMatchObject({
      view: 'window',
      eventId: 'evwin.1',
      eventType: 'country_event',
      windowName: 'EventWindow',
      optionCount: 2,
      picture: 'GFX_synthetic_event_picture',
      offlineRepresentation: true,
    });
    expect(String(structuredContent.data.fidelityNote)).toContain('stretches the description');
    expect(String(structuredContent.data.fidelityNote)).toContain('not an in-game capture');
    expect(structuredContent.artifacts.some(({ mimeType }) => mimeType === 'image/png')).toBe(true);
    const image = result.content.find(({ type }) => type === 'image');
    expect(image?.mimeType).toBe('image/png');
    expect(Buffer.from(image?.data ?? '', 'base64').subarray(0, 8)).toEqual(PNG_SIGNATURE);
    const codes = structuredContent.diagnostics.map(({ code }) => code);
    expect(codes).not.toContain('EVENT_WINDOW_PICTURE_SPRITE_MISSING');
    // The GUI renderer's lint of the vanilla window layout is not part of an event preview.
    expect(codes).not.toContain('GUI_RESOLUTION_DRIFT');
  });

  it('uses the news window, the first unconditional desc and warns about a missing picture sprite and option name', async () => {
    const { client } = await fixture();
    const result = await renderWindow(client, 'evwin.2');
    expect(result.structuredContent.status).toBe('ok');
    expect(result.structuredContent.data).toMatchObject({
      windowName: 'EventWindow_News',
      eventType: 'news_event',
      optionCount: 2,
    });
    const diagnostics = result.structuredContent.diagnostics;
    const byCode = new Map(diagnostics.map(({ code, severity }) => [code, severity]));
    expect(byCode.get('EVENT_WINDOW_PICTURE_SPRITE_MISSING')).toBe('warning');
    expect(byCode.get('EVENT_WINDOW_OPTION_NAME_MISSING')).toBe('warning');
    expect(byCode.get('EVENT_WINDOW_TEXT_VARIANT_APPROXIMATED')).toBe('info');
    expect(byCode.has('GUI_SPRITE_MISSING')).toBe(false);
    expect(result.content.some(({ type }) => type === 'image')).toBe(true);
  });

  it('renders without a picture and reports it as info', async () => {
    const { client } = await fixture();
    const result = await renderWindow(client, 'evwin.3');
    expect(result.structuredContent.status).toBe('ok');
    expect(result.structuredContent.data).not.toHaveProperty('picture');
    expect(
      result.structuredContent.diagnostics.find(
        ({ code }) => code === 'EVENT_WINDOW_PICTURE_MISSING',
      )?.severity,
    ).toBe('info');
  });

  it('refuses a hidden event with a clear blocker and renders nothing', async () => {
    const { client } = await fixture();
    const result = await renderWindow(client, 'evwin.4');
    expect(result.structuredContent.status).toBe('blocked');
    expect(result.structuredContent.code).toBe('EVENT_WINDOW_HIDDEN_BLOCKED');
    expect(result.content.some(({ type }) => type === 'image')).toBe(false);
    expect(result.structuredContent.artifacts).toEqual([]);
  });

  it('requires an event selector and names an unknown event', async () => {
    const { client } = await fixture();
    const missing = (await client.callTool({
      name: 'hoi4.event_render',
      arguments: { workspaceId: 'test', view: 'window' },
    })) as unknown as RenderedContent;
    expect(missing.structuredContent.status).toBe('error');
    expect(missing.structuredContent.code).toBe('EVENT_WINDOW_SELECTOR_REQUIRED');
    const unknown = await renderWindow(client, 'evwin.99');
    expect(unknown.structuredContent.code).toBe('EVENT_NOT_FOUND');
  });

  it('draws the windows of a file page by page, the same pictures as single calls', async () => {
    const { client } = await fixture();
    const windows = async (extra: Record<string, unknown>): Promise<RenderedContent> =>
      (await client.callTool(
        {
          name: 'hoi4.event_render',
          arguments: {
            workspaceId: 'test',
            view: 'window',
            selector: { kind: 'file', sourcePath: 'events/evwin.txt' },
            ...extra,
          },
        },
        undefined,
        { timeout: TEST_TIMEOUT_MS },
      )) as unknown as RenderedContent;
    const first = await windows({ maxWindows: 2 });
    expect(first.structuredContent.code).toBe('EVENT_WINDOWS_RENDERED');
    expect(first.structuredContent.data).toMatchObject({
      selectedEvents: 4,
      nextAfterEventId: 'evwin.2',
      skipped: [],
      windows: [
        { eventId: 'evwin.1', windowName: 'EventWindow' },
        { eventId: 'evwin.2', windowName: 'EventWindow_News' },
      ],
    });
    expect(first.structuredContent.artifacts).toHaveLength(2);
    expect(first.content.filter(({ type }) => type === 'image')).toHaveLength(2);
    expect(first.structuredContent.diagnostics.map(({ code }) => code)).toContain(
      'EVENT_WINDOW_PICTURE_SPRITE_MISSING',
    );
    const second = await windows({ maxWindows: 2, afterEventId: 'evwin.2' });
    expect(second.structuredContent.data).toMatchObject({
      skipped: [{ eventId: 'evwin.4', code: 'EVENT_WINDOW_HIDDEN' }],
      windows: [{ eventId: 'evwin.3' }],
    });
    expect(second.structuredContent.data).not.toHaveProperty('nextAfterEventId');

    const link = first.structuredContent.artifacts[0] as unknown as { uri: string };
    const stored = (await client.readResource({ uri: link.uri })).contents[0] as { blob?: string };
    const single = await renderWindow(client, 'evwin.1');
    expect(stored.blob).toBe(single.content.find(({ type }) => type === 'image')?.data);

    const wrong = await windows({ afterEventId: 'evwin.99' });
    expect(wrong.structuredContent.code).toBe('EVENT_WINDOW_CURSOR_NOT_FOUND');
  });

  it('draws a list of event IDs and names the unknown ones', async () => {
    const { client } = await fixture();
    const result = (await client.callTool(
      {
        name: 'hoi4.event_render',
        arguments: {
          workspaceId: 'test',
          view: 'window',
          selector: { kind: 'manifest', manifest: { eventIds: ['evwin.3', 'evwin.99'] } },
        },
      },
      undefined,
      { timeout: TEST_TIMEOUT_MS },
    )) as unknown as RenderedContent;
    expect(result.structuredContent.data).toMatchObject({
      windows: [{ eventId: 'evwin.3' }],
      skipped: [{ eventId: 'evwin.99', code: 'EVENT_NOT_FOUND' }],
    });
  });

  it('says what is missing when no interface file defines the event window', async () => {
    const { client } = await fixture(false);
    const result = await renderWindow(client, 'evwin.1');
    expect(result.structuredContent.status).toBe('error');
    expect(result.structuredContent.code).toBe('EVENT_WINDOW_GUI_UNAVAILABLE');
    expect(result.content.some(({ type }) => type === 'image')).toBe(false);
  });
});
