import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

// TEMPORARY: deleted with the TypeScript writers. Every call below is also answered by the
// TypeScript path (see script-write/tool-operation.ts), and a difference is `PARITY_MISMATCH`.

const lines = (...text: string[]) => `${text.join('\n')}\n`;

const MOD: Record<string, string> = {
  'descriptor.mod': 'name="Writer parity"\n',
  'common/ideas/my_ideas.txt': lines(
    'ideas = {',
    '\tcountry = {',
    '\t\tfirst_spirit = {',
    '\t\t\tpicture = first_spirit',
    '\t\t}',
    '\t}',
    '}',
  ),
  'common/ideas/more_ideas.txt': lines('ideas = {', '\tcountry = {', '\t}', '}'),
  'common/ideas/broken.txt': 'ideas = {\n\tcountry = {\n',
  'common/characters/TST.txt': lines(
    'characters = {',
    '\tTST_first = {',
    '\t\tname = TST_first',
    '\t}',
    '}',
  ),
  'common/decisions/categories/tst.txt': lines('tst_category = {', '}'),
  'common/decisions/tst.txt': lines(
    'tst_category = {',
    '\ttst_first = {',
    '\t\tcost = 50',
    '\t}',
    '}',
  ),
  'common/doctrines/tracks/tst.txt': lines('tst_track_a = {', '\tname = TST_TRACK_A', '}'),
  'common/country_tags/mod_tags.txt': 'TST = "countries/TST.txt"\n',
  'common/countries/TST.txt': 'color = { 1 2 3 }\ngraphical_culture = western_european_gfx\n',
  'history/countries/TST - Test.txt': lines('capital = 1', 'oob = "TST_old"'),
  'history/units/TST_old.txt': lines(
    'division_template = {',
    '\tname = "Infantry Division"',
    '\tregiments = {',
    '\t\tinfantry = { x = 0 y = 0 }',
    '\t}',
    '}',
    '',
    'units = {',
    '\tdivision = {',
    '\t\tlocation = 1',
    '\t\tdivision_template = "Infantry Division"',
    '\t}',
    '}',
  ),
  'common/units/u.txt': lines(
    'sub_units = {',
    '\tinfantry = { combat_width = 2 group = infantry }',
    '\tengineer = { group = support }',
    '}',
  ),
  'common/units/equipment/e.txt': lines(
    'equipments = {',
    '\tfighter_1 = { air_range = 800 }',
    '\tinfantry_equipment_1 = { year = 1936 }',
    '}',
  ),
  'map/definition.csv': lines(
    '0;0;0;0;land;false;unknown;0',
    '1;1;1;1;land;false;plains;1',
    '2;2;2;2;sea;false;ocean;0',
  ),
  'history/states/1-Test.txt': lines('state = {', '\tid = 1', '\tprovinces = { 1 }', '}'),
  'localisation/english/tst_l_english.yml': '﻿l_english:\n first_spirit: "First"\n',
  'localisation/english/bad_l_english.yml': 'l_english:\n some_key: “quoted”\n',
};

const GAME: Record<string, string> = {
  'common/ideas/GER.txt': lines('ideas = {', '\tcountry = {', '\t\tgame_spirit = { }', '\t}', '}'),
  'common/characters/GER.txt': lines('characters = {', '\tGER_one = { name = GER_one }', '}'),
  'common/decisions/GER.txt': lines('ger_category = {', '\tger_decision = { cost = 1 }', '}'),
  'common/doctrines/tracks/game.txt': lines('game_track = { }'),
};

const template = (name: string, extra: Record<string, unknown> = {}) => ({
  name,
  regiments: [{ unit: 'infantry', x: 0, y: 0 }],
  ...extra,
});

const CASES: Array<[string, Record<string, unknown>]> = [];
const add = (tool: string, ...calls: Array<Record<string, unknown>>) => {
  for (const call of calls) CASES.push([tool, call]);
};

for (const [tool, id, other, body] of [
  ['idea_write', 'first_spirit', 'game_spirit', 'picture = x'],
  ['character_write', 'TST_first', 'GER_one', 'name = y'],
  ['decision_write', 'tst_first', 'ger_decision', 'cost = 60'],
  ['doctrine_write', 'tst_track_a', 'game_track', 'name = Z'],
] as const) {
  const fresh = `${id}_new`;
  const extra = tool === 'idea_write' ? { category: 'country' } : {};
  const category = tool === 'decision_write' ? { category: 'tst_category' } : extra;
  add(
    tool,
    { operation: 'add', id: fresh, body, ...category },
    { operation: 'add', id: fresh, body, ...category, apply: true },
    { operation: 'add', id: fresh, body, ...category, apply: true },
    { operation: 'replace', id, body },
    { operation: 'replace', id, body, apply: true },
    { operation: 'replace', id, body, apply: true },
    { operation: 'remove', id: fresh },
    { operation: 'remove', id: fresh, apply: true },
    { operation: 'replace', id: 'nothing_here', body },
    { operation: 'remove', id: other },
    { operation: 'add', id: `${id}_b` },
    { operation: 'remove', id, body },
    { operation: 'add', id: `${id}_b`, body: 'a = {', ...category },
    { operation: 'add', id: `${id}_b`, body, file: 'common/nowhere.txt', ...category },
    { operation: 'add', id: `${id}_b`, body, file: '../x.txt', createFile: true, ...category },
  );
}
add(
  'idea_write',
  { operation: 'add', id: 'i1', body: 'a = b' },
  { operation: 'add', id: 'i1', body: 'a = b', category: 'no_such' },
  { operation: 'add', id: 'i1', body: 'a = b', category: 'no_such', createCategory: true },
  { operation: 'add', id: 'i1', body: 'a = b', category: 'country', file: 'common/ideas/broken.txt' },
  { operation: 'replace', id: 'first_spirit', body: 'a = b', category: 'other' },
  {
    operation: 'add',
    id: 'i2',
    body: 'a = b',
    category: 'country',
    file: 'common/ideas/new.txt',
    createFile: true,
    apply: true,
  },
);
add(
  'common_write',
  { kind: 'no_such_kind', operation: 'add', id: 'x', body: 'a = b' },
  { kind: 'on_action', operation: 'add', id: 'on_startup', body: 'effect = { }' },
  {
    kind: 'on_action',
    operation: 'add',
    id: 'on_startup',
    body: 'effect = { }',
    file: 'common/on_actions/tst.txt',
    createFile: true,
    apply: true,
  },
  { kind: 'on_action', operation: 'replace', id: 'on_startup', body: 'effect = { a = b }' },
  { kind: 'on_action', operation: 'replace', id: 'on_startup', body: 'x = y', blockIndex: 7 },
  { kind: 'on_action', operation: 'replace', id: 'on_startup' },
  { kind: 'on_action', operation: 'remove', id: 'on_startup', body: 'a = b' },
  { kind: 'on_action', operation: 'remove', id: 'on_startup', apply: true },
  { kind: 'on_action', operation: 'add', id: 'on_new', body: 'a = b', file: 'common/x.txt' },
  { kind: 'bop', operation: 'add', id: 'tst_bop', body: 'initial_value = 0' },
  { kind: 'ai_strategy', operation: 'remove', id: 'nothing' },
  { kind: 'ai_strategy_plan', operation: 'add', id: 'tst_plan', body: 'name = "x"' },
);
add(
  'localisation_write',
  { mode: 'add', entries: [{ key: 'new_key', text: 'New text' }] },
  { mode: 'add', entries: [{ key: 'new_key', text: 'New text' }], apply: true },
  { mode: 'add', entries: [{ key: 'new_key', text: 'New text' }], apply: true },
  { mode: 'add', entries: [{ key: 'first_spirit', text: 'Other "quoted"' }] },
  { mode: 'add', entries: [{ key: 'first_spirit', text: 'Other' }], replace: true, apply: true },
  { mode: 'add', entries: [{ key: 'k2', text: 'Zwei' }], language: 'german', apply: true },
  { mode: 'add', entries: [{ key: 'k3', text: 'x' }], file: 'common/x.yml' },
  { mode: 'fix' },
  { mode: 'fix', fixes: ['bom', 'quotes'], apply: true },
  { mode: 'fix', fixes: ['missing_languages'] },
);
add(
  'country_write',
  { operation: 'add', tag: 'TST', name: 'Test', color: [1, 2, 3] },
  { operation: 'add', tag: 'NEW', name: 'New Land', color: [10, 20, 30] },
  {
    operation: 'add',
    tag: 'NEW',
    name: 'New Land',
    color: [10, 20, 30],
    history: { capital: 1 },
    apply: true,
  },
  { operation: 'update', tag: 'NEW', color: [9, 9, 9], apply: true },
  { operation: 'update', tag: 'NEW', history: { stability: 0.5, warSupport: 0.4 } },
  { operation: 'update', tag: 'ZZZ', history: { capital: 1 } },
  { operation: 'remove', tag: 'NEW' },
  { operation: 'remove', tag: 'NEW', apply: true },
);
add(
  'oob_write',
  { operation: 'add', kind: 'division_template', template: template('Second') },
  { operation: 'add', kind: 'division_template', template: template('Second'), apply: true },
  { operation: 'add', kind: 'division_template', template: template('Second') },
  {
    operation: 'add',
    kind: 'division',
    division: { template: 'Second', location: 1 },
    apply: true,
  },
  { operation: 'add', kind: 'division', division: { template: 'None', location: 2 } },
  { operation: 'add', kind: 'division', division: { template: 'Second', location: 99 } },
  { operation: 'remove', kind: 'division_template', target: 'Second' },
  { operation: 'remove', kind: 'division', select: { template: 'Second', location: 1 } },
  {
    operation: 'replace',
    kind: 'division_template',
    template: template('Infantry Division', { divisionNamesGroup: 'NOPE' }),
  },
  { operation: 'add', kind: 'division_template', template: template('T3', { regiments: [] }) },
  {
    operation: 'add',
    kind: 'division_template',
    template: template('T4', { support: [{ unit: 'infantry', x: 0, y: 0 }] }),
  },
  {
    operation: 'add',
    kind: 'air_wings',
    airWings: { location: '1', equipment: [{ equipment: 'fighter_1', owner: 'TST', amount: 10 }] },
    apply: true,
  },
  {
    operation: 'add',
    kind: 'division_template',
    template: template('Wired'),
    file: 'history/units/TST_new.txt',
    createFile: true,
    country: 'TST',
    wireOob: true,
    apply: true,
  },
  { operation: 'add', kind: 'division_template', template: template('T5'), country: 'ZZZ' },
  { operation: 'remove', kind: 'division_template', target: 'Wired', wireOob: true },
  { operation: 'add', kind: 'division_template', template: template('T6'), file: 'a/b.txt' },
);

let root = '';
let client: Client;
let close: () => Promise<void> = () => Promise.resolve();

beforeAll(async () => {
  root = await mkdtemp(path.join(tmpdir(), 'hoi4-writer-parity-'));
  for (const [base, files] of [
    ['my_mod', MOD],
    ['game', GAME],
  ] as const)
    for (const [relative, content] of Object.entries(files)) {
      const file = path.join(root, base, ...relative.split('/'));
      await mkdir(path.dirname(file), { recursive: true });
      await writeFile(file, content);
    }
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [
        {
          id: 'fixture',
          name: 'Fixture',
          root: path.join(root, 'my_mod'),
          gameRoot: path.join(root, 'game'),
          includeGameDlc: false,
        },
      ],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  client = new Client({ name: 'writer-parity', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  close = async () => {
    await client.close();
    await server.close();
  };
});

afterAll(async () => {
  await close();
  await rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
});

describe('script writers: the engine answers as the TypeScript path did', () => {
  it.each(CASES.map(([tool, args], index) => [index, tool, args] as const))(
    'case %i %s',
    async (_index, tool, args) => {
      const result = await client.callTool({
        name: `hoi4.${tool}`,
        arguments: { workspaceId: 'fixture', ...args },
      });
      const text = JSON.stringify(result);
      expect(text).not.toContain('PARITY_MISMATCH');
    },
    60_000,
  );
});
