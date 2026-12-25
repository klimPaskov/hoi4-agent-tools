import { cp, mkdir, mkdtemp, readdir, rm, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import { HEALTH_ENGINE_TOOLS } from '../../src/hoi4_agent_tools/reference/health-ops.js';

/**
 * Temporary: the same calls through the TypeScript handlers and through `hoi4-health`, on the
 * engine fixtures. It goes with the TypeScript path.
 */
const fixtures = path.resolve('engine', 'fixtures');
const tools = [...HEALTH_ENGINE_TOOLS];
const close: Array<() => Promise<void>> = [];
let mcp: Client;
let folders: { mod: string; user: string };

const section = (name: string, scopes: string) =>
  `## ${name}\n\n* Supported Scopes: ${scopes}\n* Supported Targets: none\n\n\`\`\`\nDocumentation for ${name}.\n\`\`\`\n`;

const lines = (...text: string[]) => `${text.join('\n')}\n`;

beforeAll(async () => {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-health-parity-'));
  close.push(() => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }));
  const game = path.join(root, 'game');
  const mod = path.join(root, 'mod');
  const user = path.join(root, 'user');
  folders = { mod, user };
  await cp(path.join(fixtures, 'game'), game, { recursive: true });
  await cp(path.join(fixtures, 'mods', 'b001'), mod, { recursive: true });
  await cp(path.join(fixtures, 'hse-demos', 'hse_demo'), mod, { recursive: true, force: false });
  const put = async (file: string, text: string, base = mod) => {
    await mkdir(path.dirname(path.join(base, file)), { recursive: true });
    await writeFile(path.join(base, file), text);
  };
  await put(
    'documentation/effects_documentation.md',
    [
      section('add_political_power', 'COUNTRY'),
      section('add_stability', 'COUNTRY'),
      section('add_ideas', 'COUNTRY'),
      section('add_population', 'STATE'),
      section('set_country_flag', 'COUNTRY'),
      section('set_global_flag', 'any'),
      section('create_unit', 'any'),
      section('set_temp_variable', 'any'),
      section('add_to_variable', 'any'),
      section('custom_effect_tooltip', 'any'),
      section('country_event', 'COUNTRY'),
      section('news_event', 'COUNTRY'),
      section('every_country', 'any'),
      section('every_owned_state', 'COUNTRY'),
      section('add_building_construction', 'STATE'),
      section('hidden_effect', 'any'),
    ].join('\n'),
    game,
  );
  await put(
    'documentation/triggers_documentation.md',
    [
      section('has_country_flag', 'COUNTRY'),
      section('is_ai', 'COUNTRY'),
      section('is_core_of', 'STATE'),
      section('has_dlc', 'any'),
      section('date', 'any'),
      section('custom_trigger_tooltip', 'any'),
      section('hidden_trigger', 'any'),
    ].join('\n'),
    game,
  );
  await put(
    'events/parity.txt',
    lines(
      'add_namespace = par',
      'country_event = {',
      '\tid = par.1',
      '\ttitle = par.1.t',
      '\tis_triggered_only = yes',
      '\tmean_time_to_happen = { days = 3 }',
      '\timmediate = {',
      '\t\tset_country_flag = { flag = timed days = 30 }',
      '\t\tset_temp_variable = { t = 1 }',
      '\t\tadd_to_variable = { v = ROOT.t }',
      '\t\tadd_politcal_power = 5',
      '\t\tgrant_power = { amount = 1 }',
      '\t}',
      '\toption = { name = par.1.a }',
      '}',
      'news_event = { id = par.100000 option = { name = par.a } }',
      'country_event = { id = other.1 trigger = { date > 1936.1.1 date < 1936.1.5 } }',
    ),
  );
  await put(
    'common/scripted_effects/parity.txt',
    lines('grant_power = { add_political_power = $AMOUNT$ }', 'same_name = { add_stability = 1 }'),
  );
  await put(
    'common/decisions/parity.txt',
    lines(
      'parity_category = {',
      '\tsame_name = {',
      '\t\tavailable = { has_country_flag = raw_flag }',
      '\t\tcomplete_effect = { add_ideas = missing_idea }',
      '\t}',
      '}',
    ),
  );
  await put(
    'common/ideas/parity.txt',
    lines(
      'ideas = { country = { parity_idea = { hidden = yes modifier = { bad_modifier = 1 } } } }',
    ),
  );
  await put(
    'localisation/english/parity_l_english.yml',
    `\uFEFF${lines(
      'l_english:',
      ' par.1.t: "TODO write this"',
      ' par.1.a: "§RRed§!"',
      ' raw_flag_x: "Unused"',
    )}`,
  );
  await put(
    'events/rules.txt',
    lines(
      'add_namespace = rules',
      'country_event = {',
      '\tid = rules.1',
      '\ttrigger = { hse_featur_battles = yes hse_feature_naval = yes }',
      '\timmediate = {',
      '\t\tset_country_flag = hse_no_such_flag',
      '\t\tset_global_flag = hse_present',
      '\t\tcreate_unit = { owner = ROOT }',
      '\t\tadd_political_power = OWNER.id',
      '\t}',
      '\toption = { name = rules.1.a }',
      '}',
    ),
  );
  await put(
    'common/on_actions/rules.txt',
    lines(
      'on_actions = {',
      '\thse_on_technology_finished = {',
      '\t\teffect = { FROM = { add_population = 1 } FROM.FROM = { add_stability = 1 } }',
      '\t}',
      '}',
    ),
  );
  await put('events/latin.txt', '');
  await writeFile(
    path.join(mod, 'events', 'latin.txt'),
    Buffer.from([0x61, 0x20, 0x3d, 0x20, 0xe9, 0x0a]),
  );
  await put('interface/credits.txt', 'one\r\ntwo\r\nthree');
  await put(
    'interface/parity.gfx',
    'spriteTypes = { spriteType = { name = "GFX_parity" texturefile = "gfx/none.dds" } }\n',
  );
  await put(
    'logs/error.log',
    lines(
      '[10:00:00][effect.cpp:12]: Unknown effect-type: add_politcal_power, near line: 11 file: "events/parity.txt"',
      '[10:00:01][lexer.cpp:40]: Unexpected token: }, near line: 3 file: "events/parity.txt"',
      '[10:00:01][lexer.cpp:40]: Unexpected token: }, near line: 3 file: "events/parity.txt"',
      '[10:00:02][localization.cpp:5]: Missing localisation key par.a',
      'a line without a header',
    ),
    user,
  );
  // The log is newer than every file of the mod, so it is not reported as stale.
  const later = new Date(Date.now() + 3_600_000);
  await utimes(path.join(user, 'logs', 'error.log'), later, later);
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      gameUserRoot: user,
      workspaces: [{ id: 'fixture', name: 'Fixture', root: mod, gameRoot: game }],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  mcp = new Client({ name: 'health-parity', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await mcp.connect(clientTransport);
  close.push(async () => {
    await mcp.close();
    await server.close();
  });
});

afterAll(async () => {
  for (const action of close.splice(0).reverse()) await action();
});

/** Times differ between two runs; everything else has to match. */
function stable(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stable);
  if (value !== null && typeof value === 'object')
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>)
        .filter(([key]) => !['ms', 'durationMs', 'uri', 'resourceUri', 'createdAt'].includes(key))
        .map(([key, entry]) => [key, stable(entry)]),
    );
  return value;
}

async function call(tool: string, args: Record<string, unknown>) {
  const result = await mcp.callTool({
    name: tool,
    arguments: { workspaceId: 'fixture', ...args },
  });
  return stable({ isError: result.isError ?? false, structured: result.structuredContent });
}

const validate: Array<Record<string, unknown>> = [
  { path: 'events/parity.txt', limit: 32 },
  { path: 'events/parity.txt', limit: 2 },
  { path: 'events/b001_test.txt' },
  { path: 'events/hse_demo.txt' },
  { path: 'common/scripted_effects/parity.txt' },
  { path: 'common/decisions/parity.txt' },
  { path: 'common/ideas/parity.txt' },
  { path: 'events/none.txt' },
  { path: 'descriptor.mod' },
  { path: 'events/latin.txt' },
  { path: '../outside.txt' },
  { source: 'add_political_power = 50\nadd_stability = 0.05', kind: 'effect', scope: 'country' },
  { source: 'has_country_flag = x\nNOT = { is_ai = yes }', kind: 'trigger', scope: 'country' },
  { source: 'add_ideas = SOME_MISSING_IDEA\nadd_to_variable = { v = 1 }', scope: 'country' },
  { source: 'invented_command = yes', kind: 'effect', scope: 'state' },
  {
    source: 'every_owned_state = { limit = { is_core_of = ROOT } add_population = 1 }',
    scope: 'country',
  },
  { source: 'add_population = 1', scope: 'country', documentation: 'script_doc' },
  {
    source: 'FROM = { add_population = 1 }',
    scope: 'country',
    bindings: [{ name: 'FROM', scope: 'state' }],
  },
  { source: 'x = {', scope: 'country' },
  { source: 'é'.repeat(40_000), scope: 'country' },
  {
    source: 'a = 1',
    scope: 'country',
    bindings: [
      { name: 'FROM', scope: 'state' },
      { name: 'FROM', scope: 'state' },
    ],
  },
  { source: 'a = 1', scope: 'country', bindings: [{ name: 'ROOT', scope: 'state' }] },
  { path: 'events/rules.txt', limit: 32 },
  { path: 'common/on_actions/rules.txt', limit: 32 },
  {
    source: 'set_country_flag = hse_no_such_flag\nset_global_flag = { flag = hse_fog }',
    scope: 'country',
  },
  { source: 'hse_present = yes\nhse_feature_nava = yes', kind: 'trigger', scope: 'country' },
  { source: 'create_unit = { owner = ROOT }', scope: 'country' },
  { closure: true },
];

const guard: Array<Record<string, unknown>> = [
  { paths: ['events/parity.txt', 'common/decisions/parity.txt'] },
  { paths: ['common/scripted_effects/parity.txt'] },
  {},
  { paths: ['events/rules.txt', 'common/on_actions/rules.txt'] },
  { paths: ['events/none.txt'] },
  { paths: ['../outside.txt'] },
];

const errorLog: Array<Record<string, unknown>> = [
  {},
  { scope: 'all' },
  { scope: 'all', limit: 1, offset: 1 },
  { scope: 'all', category: 'syntax' },
  { scope: 'all', query: 'token' },
];

const explain: Array<Record<string, unknown>> = [
  { line: 'Unknown effect: add_stabilty' },
  {
    line: '[effect.cpp:123]: Failed to find the scripted effect "my_missing_effect" in country scope',
  },
  { line: '[script_manager.cpp:55]: Duplicate focus id: GER_start' },
  { line: 'events/parity.txt:12 Unexpected token }' },
  {
    lines: [
      'Unknown effect-type: grant_powr',
      'Unknown trigger-type: is_aii',
      'something else entirely',
    ],
  },
];

const health: Array<Record<string, unknown>> = [
  {},
  { limit: 2 },
  { checks: ['error_log'] },
  { checks: ['engine_check', 'script'] },
  { checks: ['localisation', 'assets'] },
];

describe('hoi4-health answers as the TypeScript handlers do', () => {
  it.each([
    ['hoi4.script_validate', validate],
    ['hoi4.script_guard', guard],
    ['hoi4.error_log', errorLog],
    ['hoi4.explain_error', explain],
    ['hoi4.mod_health', health],
  ])('%s', async (tool, cases) => {
    const differences: unknown[] = [];
    for (const args of cases) {
      HEALTH_ENGINE_TOOLS.clear();
      const node = await call(tool, args);
      for (const name of tools) HEALTH_ENGINE_TOOLS.add(name);
      const rust = await call(tool, args);
      try {
        expect(rust).toEqual(node);
      } catch {
        differences.push({ args: JSON.stringify(args).slice(0, 200), node, rust });
      }
    }
    for (const found of differences.slice(0, 4))
      console.log(JSON.stringify(found, null, 1).slice(0, 6000));
    console.log(`${tool}: ${cases.length} calls, ${differences.length} differences`);
    expect(differences.length).toBe(0);
  });

  // Last: it ages the mod's files and removes the log.
  it('refuses alike without a changed file and without a log', async () => {
    const before = new Date(Date.now() - 86_400_000);
    for (const entry of await readdir(folders.mod, { recursive: true, withFileTypes: true }))
      if (entry.isFile()) await utimes(path.join(entry.parentPath, entry.name), before, before);
    await rm(path.join(folders.user, 'logs'), { recursive: true });
    for (const [tool, args] of [
      ['hoi4.script_guard', {}],
      ['hoi4.error_log', {}],
      ['hoi4.mod_health', { checks: ['error_log'] }],
    ] as const) {
      HEALTH_ENGINE_TOOLS.clear();
      const node = await call(tool, args);
      for (const name of tools) HEALTH_ENGINE_TOOLS.add(name);
      expect(await call(tool, args)).toEqual(node);
    }
  });
});
