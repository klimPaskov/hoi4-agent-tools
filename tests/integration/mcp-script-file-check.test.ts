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

const section = (name: string, scopes: string, body = `Documentation for ${name}.`) =>
  `## ${name}\n\n* Supported Scopes: ${scopes}\n* Supported Targets: none\n\n\`\`\`\n${body}\n\`\`\`\n`;

async function client() {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-script-file-'));
  close.push(() => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }));
  const mod = path.join(root, 'mod');
  const game = path.join(root, 'game');
  const docs = path.join(game, 'documentation');
  for (const folder of [
    docs,
    path.join(mod, 'events'),
    path.join(mod, 'common', 'buildings'),
    path.join(mod, 'common', 'scripted_effects'),
    path.join(mod, 'common', 'decisions'),
    path.join(mod, 'common', 'scripted_localisation'),
    path.join(mod, 'localisation', 'english'),
  ])
    await mkdir(folder, { recursive: true });
  await writeFile(path.join(mod, 'descriptor.mod'), 'name="Script file check"\n');
  await writeFile(
    path.join(docs, 'effects_documentation.md'),
    [section('add_power', 'COUNTRY'), section('add_population', 'STATE')].join('\n'),
  );
  await writeFile(
    path.join(docs, 'triggers_documentation.md'),
    [
      section('has_flag', 'COUNTRY'),
      section('has_country_flag', 'COUNTRY'),
      section('custom_trigger_tooltip', 'any'),
      section('hidden_trigger', 'any'),
      section(
        'building_count_trigger',
        'STATE, COUNTRY',
        'Checks building counts.\nUsage: <Building> < <int>\nSupported buildings: infrastructure, arms_factory.',
      ),
    ].join('\n'),
  );
  await writeFile(
    path.join(docs, 'dynamic_variables_documentation.md'),
    '# Dynamic variables\n\n## num_owned_states\n\nNumber of owned states.\n',
  );
  await writeFile(
    path.join(mod, 'common', 'buildings', 'towers.txt'),
    'buildings = {\n\tsignal_tower = { base_cost = 1 }\n}\n',
  );
  await writeFile(
    path.join(mod, 'common', 'scripted_effects', 'helpers.txt'),
    'grant_power = {\n\tadd_power = 1\n}\n',
  );
  await writeFile(
    path.join(mod, 'events', 'checks.txt'),
    [
      'add_namespace = check',
      'country_event = {',
      '\tid = check.1',
      '\ttrigger = {',
      '\t\thas_flag = ready',
      '\t\tarms_factory > 1',
      '\t\tsignal_tower > 0',
      '\t\tnum_owned_states > 1',
      '\t}',
      '\timmediate = {',
      '\t\tcapital_scope = { add_population = 1 OWNER = { add_power = 1 } }',
      '\t\tcapital_scope = { overlord = { add_power = 1 } }',
      '\t\tgrant_power = yes',
      '\t\tFROM = { add_power = 1 }',
      '\t\tadd_powr = 1',
      '\t}',
      '\toption = { name = check.1.a add_power = 1 }',
      '}',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'common', 'scripted_effects', 'arguments.txt'),
    [
      'kb_add = {',
      '\tadd_to_variable = { kb_var = $AMOUNT$ }',
      '\tcustom_effect_tooltip = "$NOT_AN_ARGUMENT$"',
      '}',
      'kb_plain = { add_power = 1 }',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'events', 'arguments.txt'),
    [
      'add_namespace = args',
      'country_event = {',
      '\tid = args.1',
      '\timmediate = {',
      '\t\tkb_add = { AMOUNT = 12 }',
      '\t\tkb_plain = yes',
      '\t\tadd_to_variable = { kb_var = 1 }',
      '\t\tcountry_event = { id = args.1 }',
      '\t}',
      '\toption = { name = args.1.a }',
      '}',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'events', 'leaders.txt'),
    [
      'add_namespace = leader',
      // A unit leader event runs in the owner country, as vanilla 1.19.4.1 options do.
      'unit_leader_event = {',
      '\tid = leader.1',
      '\ttrigger = { has_flag = ready }',
      '\toption = { name = leader.1.a add_power = 1 controller = { add_power = 1 } }',
      '}',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'events', 'news.txt'),
    [
      'news_event = {',
      '\tid = news.1',
      '\ttitle = news.1.t',
      '\tdesc = news.1.d',
      '\toption = { name = news.1.a }',
      '}',
      'country_event = {',
      '\tid = news.2',
      '\ttitle = news.2.t',
      '\toption = { name = news.2.a }',
      '}',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'events', 'loops.txt'),
    [
      'news_event = { id = loop.major major = yes option = { name = loop.a } }',
      'country_event = { id = loop.visible option = { name = loop.a } }',
      'country_event = { id = loop.hidden hidden = yes }',
      'country_event = {',
      '\tid = loop.1',
      '\timmediate = {',
      '\t\tevery_country = {',
      '\t\t\tlimit = { has_flag = ready }',
      '\t\t\tnews_event = { id = loop.major }',
      '\t\t\tcountry_event = loop.visible',
      '\t\t\tROOT = { country_event = { id = loop.visible days = 1 } }',
      '\t\t\tROOT = { country_event = loop.hidden }',
      '\t\t}',
      '\t\tnews_event = loop.major',
      '\t}',
      '\toption = { name = loop.a }',
      '}',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'common', 'decisions', 'checks.txt'),
    [
      'check_category = {',
      '\tcheck_decision = {',
      '\t\tvisible = { has_country_flag = listing_flag }',
      '\t\tavailable = {',
      '\t\t\thas_country_flag = raw_flag',
      '\t\t\thas_country_flag = named_flag',
      '\t\t\thidden_trigger = { has_country_flag = hidden_flag }',
      '\t\t\tcustom_trigger_tooltip = { tooltip = check_tt has_country_flag = covered_flag }',
      '\t\t}',
      '\t}',
      '}',
      '',
    ].join('\n'),
  );
  await writeFile(
    path.join(mod, 'common', 'scripted_localisation', 'moods.txt'),
    'defined_text = { name = GetMood text = { trigger = { always = yes } localization_key = MOOD_HAPPY } }\n',
  );
  await writeFile(
    path.join(mod, 'localisation', 'english', 'checks_l_english.yml'),
    `\uFEFF${[
      'l_english:',
      ' news.1.t: "§YExtra§! edition"',
      ' news.1.d: "The city is [GetMood]."',
      ' news.1.a: "TODO write this"',
      ' news.2.t: "§RRed§! is fine outside news"',
      ' news.2.a: "Understood"',
      ' MOOD_HAPPY: "§Ghappy§!"',
      ' named_flag: "Named requirement"',
      ' check_decision: "Check"',
      ' check_decision_desc: "This decision was reworked."',
    ].join('\n')}\n`,
  );
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [{ id: 'fixture', name: 'Fixture', root: mod, gameRoot: game }],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  const mcp = new Client({ name: 'script-file-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await mcp.connect(clientTransport);
  close.push(async () => {
    await mcp.close();
    await server.close();
  });
  return mcp;
}

interface Finding {
  code: string;
  command: string;
  line: number;
  scope: string;
  message: string;
}

describe('script_validate file mode', () => {
  it('checks every script body of a mod file with the scope its structure fixes', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: { workspaceId: 'fixture', path: 'events/checks.txt', limit: 32 },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const data = (
      result.structuredContent as {
        data: {
          valid: boolean | null;
          findings: Finding[];
          file: { family: string; roots: number; unknownScopeRoots: number };
        };
      }
    ).data;
    expect(data.valid).toBe(false);
    expect(data.file).toMatchObject({ family: 'events', roots: 3, unknownScopeRoots: 0 });
    const found = data.findings
      .filter(({ code }) => !code.startsWith('KNOWN_MISTAKE_'))
      .map(({ code, command, line }) => ({ code, command, line }));
    expect(found).toEqual([
      { code: 'SCRIPT_DYNAMIC_VARIABLE_AS_TRIGGER', command: 'num_owned_states', line: 8 },
      { code: 'SCRIPT_SCOPE_LINK_WRONG_SCOPE', command: 'overlord', line: 12 },
      { code: 'SCRIPT_COMMAND_UNRESOLVED', command: 'add_powr', line: 15 },
    ]);
  });

  it('names why a scripted helper file is only partly checked (#65)', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: { workspaceId: 'fixture', path: 'common/scripted_effects/helpers.txt' },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const structured = result.structuredContent as {
      code: string;
      data: { valid: boolean | null; unresolvedCount: number; partialReasons?: string[] };
    };
    // Before, this was SCRIPT_CHECK_PARTIAL with unresolvedCount 0 and no reason.
    expect(structured.code).toBe('SCRIPT_CHECK_PARTIAL');
    expect(structured.data.unresolvedCount).toBe(0);
    expect(structured.data.partialReasons).toEqual([
      expect.stringMatching(/^1 block runs in a scope this file does not fix .*line 1\)/u),
    ]);
    expect(JSON.stringify(result.content)).toContain('Script checks are partial: 1 block runs');
  });

  it('checks a unit leader event in its owner country', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: { workspaceId: 'fixture', path: 'events/leaders.txt', limit: 32 },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const data = (result.structuredContent as { data: { findings: Finding[] } }).data;
    expect(
      data.findings.filter(({ code }) => code.startsWith('SCRIPT_')).map(({ code }) => code),
    ).toEqual([]);
  });

  it('checks player-facing text and requirement tooltips', async () => {
    const mcp = await client();
    const check = async (file: string) => {
      const result = await mcp.callTool({
        name: 'hoi4.script_validate',
        arguments: { workspaceId: 'fixture', path: file, limit: 32 },
      });
      expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
      return (
        result.structuredContent as {
          data: { checksPerformed: string[]; findings: Array<Finding & { status: string }> };
        }
      ).data;
    };
    const news = await check('events/news.txt');
    expect(news.checksPerformed).toContain('player_text');
    expect(
      news.findings
        .filter(({ code }) => !code.startsWith('KNOWN_MISTAKE_'))
        .map(({ code, line, status }) => ({ code, line, status })),
    ).toEqual([
      { code: 'SCRIPT_NEWS_TEXT_COLOUR_CODE', line: 3, status: 'warning' },
      { code: 'SCRIPT_NEWS_TEXT_COLOUR_CODE', line: 4, status: 'warning' },
      { code: 'SCRIPT_TEXT_IMPLEMENTATION_WORDING', line: 5, status: 'warning' },
    ]);
    expect(news.findings.find(({ message }) => message.includes('MOOD_HAPPY'))).toBeDefined();
    const decisions = await check('common/decisions/checks.txt');
    expect(decisions.findings.map(({ code, command, line }) => ({ code, command, line }))).toEqual([
      { code: 'SCRIPT_TEXT_IMPLEMENTATION_WORDING', command: 'check_decision', line: 2 },
      { code: 'SCRIPT_FLAG_TOOLTIP_UNLOCALISED', command: 'has_country_flag', line: 5 },
    ]);
  });

  it('flags the reviewed known mistakes of a checked events file with their fixes', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: { workspaceId: 'fixture', path: 'events/news.txt', limit: 32 },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const data = (
      result.structuredContent as {
        data: {
          valid: boolean | null;
          checksPerformed: string[];
          findings: Array<Finding & { status: string }>;
        };
      }
    ).data;
    expect(data.checksPerformed).toContain('known_mistakes');
    expect(data.valid).toBe(false);
    const known = data.findings.filter(({ code }) => code.startsWith('KNOWN_MISTAKE_'));
    expect(known.map(({ code, line, status }) => ({ code, line, status }))).toEqual([
      { code: 'KNOWN_MISTAKE_EVENT_NAMESPACE_MISSING', line: 2, status: 'error' },
      { code: 'KNOWN_MISTAKE_EVENT_NAMESPACE_MISSING', line: 8, status: 'error' },
      { code: 'KNOWN_MISTAKE_EVENT_FIRES_EVERY_DAY', line: 1, status: 'warning' },
      { code: 'KNOWN_MISTAKE_NEWS_EVENT_NOT_MAJOR', line: 1, status: 'warning' },
      { code: 'KNOWN_MISTAKE_EVENT_FIRES_EVERY_DAY', line: 7, status: 'warning' },
    ]);
    expect(known[0]?.message).toContain('add_namespace');
  });

  it('flags scripted effect arguments in the definition and in each block call (#338)', async () => {
    const mcp = await client();
    const known = async (file: string) => {
      const result = await mcp.callTool({
        name: 'hoi4.script_validate',
        arguments: { workspaceId: 'fixture', path: file, limit: 32 },
      });
      expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
      const data = (
        result.structuredContent as { data: { findings: Array<Finding & { status: string }> } }
      ).data;
      return data.findings
        .filter(({ code }) => code === 'KNOWN_MISTAKE_SCRIPTED_ARGUMENTS')
        .map(({ command, line, status, message }) => ({ command, line, status, message }));
    };
    const definition = await known('common/scripted_effects/arguments.txt');
    expect(definition.map(({ command, line, status }) => ({ command, line, status }))).toEqual([
      { command: 'kb_add', line: 1, status: 'error' },
    ]);
    expect(definition[0]?.message).toContain('$AMOUNT$');
    expect(definition[0]?.message).not.toContain('NOT_AN_ARGUMENT');
    expect(definition[0]?.message).toContain('set_temp_variable');
    const calls = await known('events/arguments.txt');
    expect(calls.map(({ command, line }) => ({ command, line }))).toEqual([
      { command: 'kb_add', line: 5 },
    ]);
  });

  it('reports visible events that reach one player once per loop member', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: { workspaceId: 'fixture', path: 'events/loops.txt', limit: 32 },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
    const data = (
      result.structuredContent as {
        data: { checksPerformed: string[]; findings: Array<Finding & { status: string }> };
      }
    ).data;
    expect(data.checksPerformed).toContain('event_popups');
    const repeated = data.findings.filter(({ code }) => code === 'SCRIPT_EVENT_POPUP_REPEATED');
    expect(
      repeated.map(({ line, message }) => ({ line, major: message.includes('major') })),
    ).toEqual([
      { line: 9, major: true },
      { line: 11, major: false },
    ]);
  });

  it('rejects a file path together with a snippet and names the field', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: { workspaceId: 'fixture', path: 'events/checks.txt', source: 'x = 1' },
    });
    expect(result.isError).toBe(true);
    expect(JSON.stringify(result.content)).toContain('INVALID_ARGUMENTS');
  });

  it('ignores a kind and scope sent with a file path', async () => {
    const mcp = await client();
    const result = await mcp.callTool({
      name: 'hoi4.script_validate',
      arguments: {
        workspaceId: 'fixture',
        path: 'events/checks.txt',
        kind: 'effect',
        scope: 'country',
        limit: 99,
      },
    });
    expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
  });

  it('infers the kind of a snippet that does not name one', async () => {
    const mcp = await client();
    const call = async (source: string) => {
      const result = await mcp.callTool({
        name: 'hoi4.script_validate',
        arguments: { workspaceId: 'fixture', snippet: source },
      });
      expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
      return (result.structuredContent as { data: { findings: Array<{ kind: string }> } }).data;
    };
    expect((await call('add_power = 10')).findings.map(({ kind }) => kind)).not.toContain(
      'trigger',
    );
    expect((await call('has_flag = x')).findings.map(({ kind }) => kind)).not.toContain('effect');
  });
});
