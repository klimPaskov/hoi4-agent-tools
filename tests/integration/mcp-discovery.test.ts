import { mkdir, mkdtemp } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import type { Transport } from '@modelcontextprotocol/sdk/shared/transport.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import {
  createMcpServer,
  SERVER_INSTRUCTIONS,
} from '../../src/hoi4_agent_tools/mcp/server/create.js';
import type { ServerContext } from '../../src/hoi4_agent_tools/mcp/server/base-tools.js';

const close: Array<() => Promise<void>> = [];
// 105,472: raised by 1 KiB for the stated map baseline (issue 272, ADR 0090).
// 106,880: raised by 1,408 bytes for hoi4.common_write (454-byte description, 836-byte input schema, 654-byte output schema); the list was 106,854 bytes.
// 110,720: raised by 3,840 bytes for hoi4.country_write (440-byte description, 2.6 KB compact input schema); the list was 110,720 bytes.
// 111,616: raised by 896 bytes for 4.22.0, which adds the writers' body and localisation text descriptions, add_landmass and the baselineFingerprint description; the list is 111,587 bytes.
// 111,872: raised by 256 bytes for the blocked-render sentences in the focus_render and gui_render descriptions (issue 367); the list is 111,802 bytes.
// 112,384: raised by 512 bytes for the map_inspect look layer (issue 392).
// 115,456: raised by 3,072 bytes for hoi4.oob_write (458-byte description, compact input schema; about 3,034 bytes listed).
// 115,712: raised by 256 bytes for event window lists in event_render (maxWindows, afterEventId); the list is 115,540 bytes.
// 116,736: raised by 1 KiB for compat_check playset mode (issues 348 to 350).
const toolsListByteBudget = 116_736;
const singleToolByteBudget = 8_192;
const toolInputSchemaByteBudget = 6_144;
const toolOutputSchemaByteBudget = 2_048;
const toolDescriptionByteBudget = 512;
const resourceTemplateListByteBudget = 2_048;
afterEach(async () => Promise.all(close.splice(0).map((callback) => callback())));

async function connected(context: ServerContext = {}, workspaceIds: readonly string[] = ['test']) {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-agent-mcp-'));
  await Promise.all(workspaceIds.map((id) => mkdir(path.join(root, id))));
  const config = serverConfigurationSchema.parse({
    version: 1,
    serverStateRoot: path.join(root, 'state'),
    workspaces: workspaceIds.map((id) => ({ id, name: id, root: path.join(root, id) })),
  });
  const engine = new CoreEngine(await WorkspaceResolver.create(config));
  const server = createMcpServer(engine, context);
  const client = new Client({ name: 'test-client', version: '1.0.0' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport as unknown as Transport);
  await client.connect(clientTransport as unknown as Transport);
  close.push(
    async () => client.close(),
    async () => server.close(),
  );
  return client;
}

describe('MCP discovery', () => {
  it('exposes exactly the focused creation and cleanup surface', async () => {
    const client = await connected();
    const tools = await client.listTools();
    expect(tools.tools.map(({ name }) => name)).toEqual([
      'hoi4.focus_inspect',
      'hoi4.focus_render',
      'hoi4.focus_rewrite',
      'hoi4.gui_inspect',
      'hoi4.gui_render',
      'hoi4.gui_rewrite',
      'hoi4.map_inspect',
      'hoi4.map_rewrite',
      'hoi4.localisation_write',
      'hoi4.idea_write',
      'hoi4.oob_write',
      'hoi4.character_write',
      'hoi4.country_write',
      'hoi4.event_write',
      'hoi4.decision_write',
      'hoi4.tech_write',
      'hoi4.doctrine_write',
      'hoi4.common_write',
      'hoi4.reference_search',
      'hoi4.reference_read',
      'hoi4.reference_context',
      'hoi4.source_lookup',
      'hoi4.script_validate',
      'hoi4.error_log',
      'hoi4.explain_error',
      'hoi4.mod_health',
      'hoi4.script_guard',
      'hoi4.mod_index',
      'hoi4.localisation_inspect',
      'hoi4.idea_inspect',
      'hoi4.system_inspect',
      'hoi4.unit_inspect',
      'hoi4.asset_inspect',
      'hoi4.skill',
      'hoi4.compat_check',
      'hoi4.event_inspect',
      'hoi4.event_render',
      'hoi4.impact_inspect',
      'hoi4.decision_inspect',
      'hoi4.mechanic_test',
      'hoi4.package_check',
      'hoi4.scenario_test',
      'hoi4.tech_inspect',
      'hoi4.tech_render',
      'hoi4.probability_inspect',
      'hoi4.probability_analyze',
      'hoi4.job_inspect',
      'hoi4.job_cancel',
    ]);

    for (const name of [
      'hoi4.focus_inspect',
      'hoi4.focus_render',
      'hoi4.gui_inspect',
      'hoi4.gui_render',
      'hoi4.map_inspect',
    ]) {
      expect(tools.tools.find((tool) => tool.name === name)?.annotations, name).toMatchObject({
        readOnlyHint: false,
        destructiveHint: false,
        idempotentHint: true,
        openWorldHint: false,
      });
    }
    for (const name of [
      'hoi4.impact_inspect',
      'hoi4.decision_inspect',
      'hoi4.mechanic_test',
      'hoi4.package_check',
      'hoi4.scenario_test',
      'hoi4.event_inspect',
      'hoi4.event_render',
      'hoi4.tech_inspect',
      'hoi4.tech_render',
      'hoi4.probability_inspect',
      'hoi4.probability_analyze',
      'hoi4.job_inspect',
      'hoi4.reference_search',
      'hoi4.reference_read',
      'hoi4.reference_context',
      'hoi4.source_lookup',
      'hoi4.script_validate',
      'hoi4.error_log',
      'hoi4.explain_error',
      'hoi4.mod_health',
      'hoi4.script_guard',
      'hoi4.mod_index',
      'hoi4.localisation_inspect',
      'hoi4.idea_inspect',
      'hoi4.system_inspect',
      'hoi4.unit_inspect',
      'hoi4.asset_inspect',
      'hoi4.skill',
      'hoi4.compat_check',
    ]) {
      expect(tools.tools.find((tool) => tool.name === name)?.annotations, name).toMatchObject({
        readOnlyHint: true,
        destructiveHint: false,
        idempotentHint: true,
        openWorldHint: false,
      });
    }
    for (const name of [
      'hoi4.focus_rewrite',
      'hoi4.gui_rewrite',
      'hoi4.map_rewrite',
      'hoi4.localisation_write',
      'hoi4.idea_write',
      'hoi4.oob_write',
      'hoi4.character_write',
      'hoi4.country_write',
      'hoi4.event_write',
      'hoi4.decision_write',
      'hoi4.tech_write',
      'hoi4.doctrine_write',
      'hoi4.common_write',
    ]) {
      expect(tools.tools.find((tool) => tool.name === name)?.annotations, name).toMatchObject({
        readOnlyHint: false,
        destructiveHint: true,
        idempotentHint: false,
        openWorldHint: false,
      });
    }

    const focusInspect = tools.tools.find(({ name }) => name === 'hoi4.focus_inspect');
    expect(JSON.stringify(focusInspect?.inputSchema)).toContain('previous');
    expect(JSON.stringify(focusInspect?.inputSchema)).toContain('laneSpacing');
    expect(JSON.stringify(focusInspect?.inputSchema)).toContain('nodeSpacing');
    const guiInspect = tools.tools.find(({ name }) => name === 'hoi4.gui_inspect');
    expect(JSON.stringify(guiInspect?.inputSchema)).toContain('relatedScenarios');
    const guiRewrite = tools.tools.find(({ name }) => name === 'hoi4.gui_rewrite');
    expect(JSON.stringify(guiRewrite?.inputSchema)).toContain('additionalFiles');
    expect(guiRewrite?.description).toContain('binary art');
    const mapInspect = tools.tools.find(({ name }) => name === 'hoi4.map_inspect');
    expect(JSON.stringify(mapInspect?.inputSchema)).toContain('allocationRequests');
    expect(JSON.stringify(mapInspect?.inputSchema)).toContain('provinceIds');
    const eventInspect = tools.tools.find(({ name }) => name === 'hoi4.event_inspect');
    expect(JSON.stringify(eventInspect?.inputSchema)).toContain('explain_path');
    expect(JSON.stringify(eventInspect?.inputSchema)).toContain('state_flow');
    expect(JSON.stringify(eventInspect?.inputSchema)).toContain('impactSubject');

    for (const tool of tools.tools.filter(({ name }) => name !== 'hoi4.job_inspect')) {
      expect(tool.inputSchema).toMatchObject({ type: 'object', additionalProperties: false });
      expect(tool.outputSchema).toMatchObject({
        type: 'object',
        additionalProperties: false,
        properties: {
          status: { enum: ['ok', 'blocked', 'error'] },
          diagnostics: { type: 'array', maxItems: 20 },
          artifacts: { type: 'array', maxItems: 32 },
          data: { type: 'object' },
        },
      });
      expect(Buffer.byteLength(JSON.stringify(tool.outputSchema), 'utf8')).toBeLessThanOrEqual(
        2_048,
      );
      expect(JSON.stringify(tool.outputSchema)).not.toContain('transactionId');
      expect(JSON.stringify(tool.outputSchema)).not.toContain('planHash');
      expect(JSON.stringify(tool.outputSchema)).not.toContain('rollbackStatus');
    }
    expect(
      tools.tools.find(({ name }) => name === 'hoi4.job_inspect')?.outputSchema,
    ).toBeUndefined();

    for (const name of ['hoi4.focus_inspect', 'hoi4.focus_render', 'hoi4.focus_rewrite']) {
      const tool = tools.tools.find((candidate) => candidate.name === name);
      expect(JSON.stringify(tool?.inputSchema)).toContain('continuous');
      expect(JSON.stringify(tool?.inputSchema)).toContain('national');
    }

    expect((await client.listResources()).resources).toEqual([
      expect.objectContaining({ uri: 'hoi4-agent://server/status', mimeType: 'application/json' }),
    ]);
    const statusContent = (await client.readResource({ uri: 'hoi4-agent://server/status' }))
      .contents[0] as { text: string };
    const status = JSON.parse(statusContent.text) as {
      current: { pid: number };
      servers: Array<{ pid: number }>;
    };
    expect(status.current.pid).toBe(process.pid);
    expect(status.servers.map(({ pid }) => pid)).toContain(process.pid);
    const resourceTemplates = (await client.listResourceTemplates()).resourceTemplates;
    expect(resourceTemplates.map(({ uriTemplate }) => uriTemplate)).toEqual([
      'hoi4-agent://workspace/{workspaceId}/artifact/{sha256}/{provenanceHash}/{name}',
      'hoi4-agent://workspace/{workspaceId}/skill/{name}',
    ]);
    expect(resourceTemplates[0]).toMatchObject({
      description: expect.stringContaining('byte offset'),
      _meta: {
        'io.github.hoopsmc/hoi4-agent-tools.artifact-byte-range': {
          version: 1,
          unit: 'byte',
          maxChunkSize: 1_048_576,
          selectors: {
            offset: { type: 'integer', minimum: 0, default: 0 },
            length: {
              type: 'integer',
              minimum: 1,
              maximum: 1_048_576,
              default: 1_048_576,
            },
          },
        },
      },
    });
    expect(client.getInstructions()).toBe(SERVER_INSTRUCTIONS);
    const prompts = await client.listPrompts();
    expect(prompts.prompts.map(({ name }) => name)).toEqual(['hoi4.probability_analysis']);
  });

  it('resolves omitted workspace IDs to the sole configured mod', async () => {
    const client = await connected();
    const result = await client.callTool({ name: 'hoi4.gui_inspect', arguments: {} });
    expect(result.structuredContent).toMatchObject({
      status: 'ok',
      workspaceId: 'test',
    });
  });

  it('keeps discovery metadata within fixed context budgets', async () => {
    const client = await connected();
    const tools = await client.listTools();
    expect(Buffer.byteLength(JSON.stringify(tools), 'utf8')).toBeLessThanOrEqual(
      toolsListByteBudget,
    );
    // Listed schemas carry no dialect declarations or implicit safe-integer bounds.
    const listed = JSON.stringify(tools);
    expect(listed).not.toContain('"$schema"');
    expect(listed).not.toContain(String(Number.MAX_SAFE_INTEGER));
    for (const tool of tools.tools) {
      expect(Buffer.byteLength(JSON.stringify(tool), 'utf8'), tool.name).toBeLessThanOrEqual(
        singleToolByteBudget,
      );
      // Each description says what the tool is for, shows a call and says how big the answer is.
      expect(tool.description ?? '', tool.name).toContain('Example: {');
      expect(
        Buffer.byteLength(JSON.stringify(tool.inputSchema), 'utf8'),
        `${tool.name} input schema`,
      ).toBeLessThanOrEqual(toolInputSchemaByteBudget);
      expect(
        Buffer.byteLength(JSON.stringify(tool.outputSchema ?? {}), 'utf8'),
        `${tool.name} output schema`,
      ).toBeLessThanOrEqual(toolOutputSchemaByteBudget);
      expect(
        Buffer.byteLength(tool.description ?? '', 'utf8'),
        `${tool.name} description`,
      ).toBeLessThanOrEqual(toolDescriptionByteBudget);
    }
    expect(
      Buffer.byteLength(JSON.stringify(await client.listResourceTemplates()), 'utf8'),
    ).toBeLessThanOrEqual(resourceTemplateListByteBudget);
    expect(client.getInstructions()).toBe(SERVER_INSTRUCTIONS);
  });

  it('retains exact nested validation behind compact discovery fields', async () => {
    const client = await connected();
    const tools = await client.listTools();
    const focusRewrite = tools.tools.find(({ name }) => name === 'hoi4.focus_rewrite');
    const guiInspect = tools.tools.find(({ name }) => name === 'hoi4.gui_inspect');
    const mapRewrite = tools.tools.find(({ name }) => name === 'hoi4.map_rewrite');
    const eventInspect = tools.tools.find(({ name }) => name === 'hoi4.event_inspect');
    const probabilityEvaluate = tools.tools.find(({ name }) => name === 'hoi4.probability_inspect');

    expect(JSON.stringify(focusRewrite?.inputSchema)).not.toContain('completionReward');
    expect(JSON.stringify(guiInspect?.inputSchema)).not.toContain('animationTimeSeconds');
    expect(JSON.stringify(mapRewrite?.inputSchema)).not.toContain('move_state_provinces');
    // The event selector is published in full; it was the field agents most often got wrong.
    expect(JSON.stringify(eventInspect?.inputSchema)).toContain('eventId');
    expect(JSON.stringify(probabilityEvaluate?.inputSchema)).not.toContain('uncertainInputs');
    const invalidFocus = await client.callTool({
      name: 'hoi4.focus_rewrite',
      arguments: {
        workspaceId: 'test',
        relativePath: 'common/national_focus/test.txt',
        plan: {},
      },
    });
    expect(invalidFocus).toMatchObject({ isError: true });
    expect(JSON.stringify(invalidFocus.content)).toMatch(/Invalid arguments for hoi4\./u);
    const invalidGui = await client.callTool({
      name: 'hoi4.gui_inspect',
      arguments: { workspaceId: 'test', windowName: 'window', scenario: { id: 7 } },
    });
    expect(invalidGui).toMatchObject({ isError: true });
    expect(JSON.stringify(invalidGui.content)).toMatch(/Invalid arguments for hoi4\./u);
    const invalidMap = await client.callTool({
      name: 'hoi4.map_rewrite',
      arguments: {
        workspaceId: 'test',
        operations: [{ id: 'invalid', kind: 'not-a-map-operation' }],
      },
    });
    expect(invalidMap).toMatchObject({ isError: true });
    expect(JSON.stringify(invalidMap.content)).toMatch(/Invalid arguments for hoi4\./u);
    const invalidEvent = await client.callTool({
      name: 'hoi4.event_inspect',
      arguments: { workspaceId: 'test', mode: 'trace' },
    });
    expect(invalidEvent).toMatchObject({ isError: true });
    expect(JSON.stringify(invalidEvent.content)).toMatch(/Invalid arguments for hoi4\./u);
    const invalidEventSelector = await client.callTool({
      name: 'hoi4.event_inspect',
      arguments: {
        workspaceId: 'test',
        mode: 'trace',
        selector: { kind: 'event', eventId: 4, unknown: true },
      },
    });
    expect(invalidEventSelector).toMatchObject({ isError: true });
    expect(JSON.stringify(invalidEventSelector.content)).toMatch(/Invalid arguments for hoi4\./u);
    const invalidProbability = await client.callTool({
      name: 'hoi4.probability_inspect',
      arguments: {
        workspaceId: 'test',
        adapter: 'event_option_ai_chance',
        source: {},
        scenarioSet: { schemaVersion: '1.0', id: 'empty', scenarios: [] },
      },
    });
    expect(invalidProbability).toMatchObject({ isError: true });
    expect(JSON.stringify(invalidProbability.content)).toMatch(/Invalid arguments for hoi4\./u);
  });

  it('emits progress and honors cancellation for GUI inspection', async () => {
    const client = await connected();
    const progress: number[] = [];
    const inspection = await client.callTool(
      { name: 'hoi4.gui_inspect', arguments: { workspaceId: 'test' } },
      undefined,
      { onprogress: (update) => progress.push(update.progress) },
    );
    expect(progress.at(0)).toBe(0);
    expect(progress.at(-1)).toBe(3);
    expect(progress.length).toBeGreaterThanOrEqual(2);
    expect(progress.every((value, index) => index === 0 || value > progress[index - 1]!)).toBe(
      true,
    );
    const artifacts = (
      inspection.structuredContent as { artifacts: Array<Record<string, unknown>> }
    ).artifacts;
    expect(artifacts.every((artifact) => !('path' in artifact))).toBe(true);

    const controller = new AbortController();
    await expect(
      client.callTool({ name: 'hoi4.gui_inspect', arguments: { workspaceId: 'test' } }, undefined, {
        signal: controller.signal,
        onprogress: () => controller.abort(),
      }),
    ).rejects.toThrow(/abort/iu);
  });

  it('serves large binary artifacts through bounded resource chunks', async () => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-agent-large-resource-'));
    const mod = path.join(root, 'mod');
    await mkdir(mod);
    const config = serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [{ id: 'large', name: 'Large', root: mod }],
    });
    const engine = new CoreEngine(await WorkspaceResolver.create(config));
    const workspace = engine.resolver.get('large');
    const bytes = Buffer.allocUnsafe(2_200_000);
    for (let index = 0; index < bytes.length; index += 1) bytes[index] = index % 251;
    const artifact = await engine.artifacts.put(
      workspace,
      'large-proof.bin',
      'application/octet-stream',
      bytes,
      {
        kind: 'large-resource-acceptance',
        toolVersion: '1.0.0',
        schemaVersion: 'large-resource.v1',
        sourceHashes: {},
      },
    );
    const server = createMcpServer(engine);
    const client = new Client({ name: 'large-resource-client', version: '1.0.0' });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    await server.connect(serverTransport as unknown as Transport);
    await client.connect(clientTransport as unknown as Transport);
    close.push(
      async () => client.close(),
      async () => server.close(),
    );

    const offset = 777_777;
    const resource = await client.readResource({
      uri: `${artifact.uri}?offset=${offset}&length=1048576`,
    });
    const content = resource.contents[0];
    expect(content).toBeDefined();
    if (content === undefined || !('blob' in content)) return;
    const chunk = Buffer.from(content.blob, 'base64');
    expect(chunk).toHaveLength(1_048_576);
    expect(chunk).toEqual(bytes.subarray(offset, offset + 1_048_576));

    await expect(client.readResource({ uri: `${artifact.uri}?length=9999999` })).rejects.toThrow(
      /byte range/u,
    );

    for (const query of [
      'length=NaN',
      'length=Infinity',
      'length=9007199254740992',
      'length=0',
      'offset=NaN',
      'offset=-1',
    ]) {
      await expect(client.readResource({ uri: `${artifact.uri}?${query}` })).rejects.toThrow();
    }
  });
});
