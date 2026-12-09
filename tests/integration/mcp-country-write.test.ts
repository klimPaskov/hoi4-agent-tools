import { access, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { prepareCountryWrite } from '../../src/hoi4_agent_tools/country/write-operations.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';
import { countryWriteRequestSchema } from '../../src/hoi4_agent_tools/schemas/country-write.js';

const close: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of close.splice(0).reverse()) await action();
});

interface Envelope {
  status: string;
  code: string;
  proposedFiles: string[];
  changedFiles: string[];
  diagnostics: Array<{ code: string; severity: string; details?: Record<string, unknown> }>;
  data: {
    operation: string;
    tag: string;
    applied: boolean;
    files: Array<{ path: string; action: string; diff: string; diffTruncated: boolean }>;
    missing: { flags: string[]; localisation: string[]; characters: string[]; oob: string[] };
    localisationKept: string[];
  };
}

interface Health {
  data: { problems: Array<{ severity: string; code: string }> };
}

const GAME_COLORS =
  '#reload countrycolors\n\nGER = {\n\tcolor = HSV { 0.1 0.15 0.4 }\n\tcolor_ui = rgb { 138 155 116 }\n}\n';
const GAME_BOOKMARK = [
  'bookmarks = {',
  '\tbookmark = {',
  '\t\tname = "START_NAME"',
  '\t\tdesc = "START_DESC"',
  '\t\tdate = 1936.1.1.12',
  '\t\tpicture = "GFX_select_date_1936"',
  '\t\tdefault_country = "GER"',
  '\t\tdefault = yes',
  '\t\t"GER"={',
  '\t\t\thistory = "GER_START_DESC"',
  '\t\t\tideology = fascism',
  '\t\t}',
  '\t\t"---"={',
  '\t\t\thistory = "OTHER_START_DESC"',
  '\t\t}',
  '\t\teffect = {',
  '\t\t\trandomize_weather = 22345',
  '\t\t}',
  '\t}',
  '}',
  '',
].join('\n');
const MOD_TAGS = '# Tags of the test mod\nTST = "countries/Test.txt"\n';

interface FixtureOptions {
  /** Leave out the game documentation, so the documented script names are unknown. */
  documentation?: boolean;
  /** Extra synthetic tags the game declares, for the tag count warning. */
  extraGameTags?: number;
}

/** `count` synthetic tags of the form X00..X99, Y00..Y99, Z00.., none a real country. */
function syntheticTags(count: number): string[] {
  const tags: string[] = [];
  for (const letter of ['X', 'Y', 'Z', 'Q', 'J'])
    for (let n = 0; n < 100 && tags.length < count; n += 1)
      tags.push(`${letter}${String(n).padStart(2, '0')}`);
  return tags;
}

async function fixture(options: FixtureOptions = {}) {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-country-mcp-'));
  close.push(() => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }));
  const mod = path.join(root, 'my_mod');
  const game = path.join(root, 'game');
  const put = async (base: string, relative: string, content: string) => {
    const file = path.join(base, ...relative.split('/'));
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, content);
  };
  await put(game, 'common/country_tags/00_countries.txt', 'GER = "countries/Germany.txt"\n');
  await put(
    game,
    'common/country_tags/zz_dynamic_countries.txt',
    'dynamic_tags = yes\nD01 = "countries/D01.txt"\n',
  );
  await put(
    game,
    'common/countries/Germany.txt',
    'graphical_culture = western_european_gfx\ngraphical_culture_2d = western_european_2d\ncolor = { 1 2 3 }\n',
  );
  await put(game, 'common/countries/colors.txt', GAME_COLORS);
  await put(
    game,
    'common/graphicalculturetype.txt',
    'western_european_gfx\neastern_european_gfx\nwestern_european_2d\neastern_european_2d\n',
  );
  await put(
    game,
    'common/ideologies/00_ideologies.txt',
    'ideologies = {\n\tdemocratic = { color = { 0 0 255 } }\n\tfascism = { color = { 100 50 0 } }\n\tneutrality = { color = { 90 90 90 } }\n}\n',
  );
  for (const id of [1, 2])
    await put(
      game,
      `history/states/${id}-State.txt`,
      `state = {\n\tid = ${id}\n\tname = "STATE_${id}"\n\tmanpower = 1000\n\tstate_category = town\n\thistory = {\n\t\towner = GER\n\t}\n\tprovinces = { ${id} }\n}\n`,
    );
  await put(
    game,
    'history/countries/GER - Germany.txt',
    'capital = 1\nset_politics = { ruling_party = fascism }\nset_popularities = { fascism = 100 }\n',
  );
  await put(game, 'common/bookmarks/the_start.txt', GAME_BOOKMARK);
  if (options.documentation !== false) {
    await put(
      game,
      'documentation/triggers_documentation.md',
      '# Triggers\n\n## tag\n\nCompares the tag.\n\n## and\n\nAll inside.\n',
    );
    await put(
      game,
      'documentation/effects_documentation.md',
      '# Effects\n\n## log\n\nWrites a line.\n',
    );
  }
  if (options.extraGameTags !== undefined)
    await put(
      game,
      'common/country_tags/01_many.txt',
      syntheticTags(options.extraGameTags)
        .map((tag) => `${tag} = "countries/Germany.txt"\n`)
        .join(''),
    );
  await put(mod, 'descriptor.mod', 'name="Country write test"\n');
  await put(mod, 'common/country_tags/mod_countries.txt', MOD_TAGS);
  await put(
    mod,
    'common/countries/Test.txt',
    'graphical_culture = eastern_european_gfx\ngraphical_culture_2d = eastern_european_2d\ncolor = { 5 6 7 }\n',
  );
  await put(
    mod,
    'history/countries/TST - Test.txt',
    'capital = 2\nset_politics = { ruling_party = neutrality }\nset_popularities = { neutrality = 100 }\n',
  );
  await put(mod, 'localisation/english/test_l_english.yml', '﻿l_english:\n TST: "Test"\n');
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [
        { id: 'fixture', name: 'Fixture', root: mod, gameRoot: game, includeGameDlc: false },
      ],
    }),
  );
  const engine = new CoreEngine(resolver);
  const server = createMcpServer(engine);
  const client = new Client({ name: 'country-write-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  close.push(async () => {
    await client.close();
    await server.close();
  });
  const tool = async (name: string, args: Record<string, unknown>) =>
    (await client.callTool({ name, arguments: { workspaceId: 'fixture', ...args } }))
      .structuredContent as unknown;
  const call = async (args: Record<string, unknown>) =>
    (await tool('hoi4.country_write', args)) as Envelope;
  const errors = async (): Promise<string[]> =>
    ((await tool('hoi4.mod_health', {})) as Health).data.problems
      .filter(({ severity }) => severity === 'error')
      .map(({ code }) => code)
      .sort();
  const read = (relative: string) => readFile(path.join(mod, ...relative.split('/')), 'utf8');
  const exists = (relative: string) =>
    access(path.join(mod, ...relative.split('/'))).then(
      () => true,
      () => false,
    );
  return {
    engine,
    call,
    errors,
    read,
    exists,
    put: (relative: string, content: string) => put(mod, relative, content),
  };
}

const ADD = {
  operation: 'add',
  tag: 'NEW',
  name: 'New Land',
  adjective: 'Newish',
  graphicalCulture: { gfx: 'western_european_gfx', twoD: 'western_european_2d' },
  color: { r: 40, g: 90, b: 160 },
  history: {
    capital: 2,
    researchSlots: 3,
    politics: { rulingParty: 'democratic' },
    popularities: [
      { ideology: 'democratic', value: 60 },
      { ideology: 'neutrality', value: 40 },
    ],
  },
};

const codeOf = (result: unknown): string => JSON.stringify(result);

describe('hoi4.country_write through an MCP client', () => {
  it('previews a new country, writes it in one transaction, and the inspect tools see no new errors', async () => {
    const { call, errors, read, exists } = await fixture();
    const before = await errors();
    const preview = await call(ADD);
    expect(preview.code).toBe('COUNTRY_WRITE_PREVIEW');
    expect(preview.data.files.map(({ path, action }) => [path, action])).toEqual([
      ['common/country_tags/mod_countries.txt', 'modify'],
      ['common/countries/NEW - New Land.txt', 'create'],
      ['common/countries/colors.txt', 'create'],
      ['history/countries/NEW - New Land.txt', 'create'],
      ['localisation/english/test_l_english.yml', 'modify'],
    ]);
    expect(await exists('common/countries/NEW - New Land.txt')).toBe(false);
    expect(await read('common/country_tags/mod_countries.txt')).toBe(MOD_TAGS);

    const applied = await call({ ...ADD, apply: true });
    expect(applied).toMatchObject({ status: 'ok', code: 'COUNTRY_WRITE_APPLIED' });
    expect([...applied.changedFiles].sort()).toEqual(
      preview.data.files.map(({ path }) => path).sort(),
    );
    expect(await read('common/country_tags/mod_countries.txt')).toBe(
      `${MOD_TAGS}NEW = "countries/NEW - New Land.txt"\n`,
    );
    expect(await read('common/countries/NEW - New Land.txt')).toBe(
      'graphical_culture = western_european_gfx\ngraphical_culture_2d = western_european_2d\n\ncolor = { 40 90 160 }\n',
    );
    // The mod had no colors.txt: it gets the game's entries with the new one.
    expect(await read('common/countries/colors.txt')).toBe(
      `${GAME_COLORS}NEW = { color = rgb { 40 90 160 } color_ui = rgb { 40 90 160 } }\n`,
    );
    expect(await read('history/countries/NEW - New Land.txt')).toBe(
      'capital = 2\n\nset_research_slots = 3\n\nset_politics = {\n\truling_party = democratic\n}\nset_popularities = {\n\tdemocratic = 60\n\tneutrality = 40\n}\n',
    );
    const text = await read('localisation/english/test_l_english.yml');
    expect(text).toContain('NEW: "New Land"');
    expect(text).toContain('NEW_ADJ: "Newish"');
    expect(text).toContain('NEW_DEF: "New Land"');
    const codes = applied.diagnostics.map(({ code }) => code);
    expect(codes).toContain('COUNTRY_WRITE_COLORS_COPIED');
    expect(codes).toContain('COUNTRY_WRITE_FLAG_MISSING');
    expect(applied.data.missing.flags).toContain('gfx/flags/NEW.tga');
    expect(applied.data.missing.flags).toContain('gfx/flags/small/NEW_democratic.tga');
    expect(await errors()).toEqual(before);

    // Written again, the same country is refused: the tag exists now.
    expect(codeOf(await call({ ...ADD, apply: true }))).toContain('COUNTRY_WRITE_TAG_EXISTS');
  });

  it('rolls every file back, the localisation too, when the write fails part way', async () => {
    const { engine, read, exists } = await fixture();
    const localisation = await read('localisation/english/test_l_english.yml');
    const prepared = await prepareCountryWrite(
      engine,
      countryWriteRequestSchema.parse({ workspaceId: 'fixture', ...ADD, apply: true }),
      { workspaceId: 'fixture' },
    );
    if (!('transaction' in prepared)) throw new Error('expected one transaction');
    const { transaction } = prepared;
    expect(transaction.files.map(({ relativePath }) => relativePath).sort()).toEqual([
      'common/countries/NEW - New Land.txt',
      'common/countries/colors.txt',
      'common/country_tags/mod_countries.txt',
      'history/countries/NEW - New Land.txt',
      'localisation/english/test_l_english.yml',
    ]);
    await expect(
      engine.transactions.apply('fixture', transaction.transactionId, transaction.planHash, {
        postValidate: () => Promise.resolve({ diagnostics: [], checks: [] }),
        hooks: {
          afterReplace: (_relativePath, index) =>
            index === 3 ? Promise.reject(new Error('injected failure')) : Promise.resolve(),
        },
      }),
    ).rejects.toMatchObject({ code: 'TRANSACTION_APPLY_FAILED' });
    expect(await read('common/country_tags/mod_countries.txt')).toBe(MOD_TAGS);
    expect(await read('localisation/english/test_l_english.yml')).toBe(localisation);
    for (const created of [
      'common/countries/NEW - New Land.txt',
      'common/countries/colors.txt',
      'history/countries/NEW - New Land.txt',
    ])
      expect(await exists(created), created).toBe(false);
  });

  it('updates only the values given and keeps everything else', async () => {
    const { call, read, put } = await fixture();
    await put(
      'history/countries/TST - Test.txt',
      '# start\r\ncapital = 2 # home\r\nset_politics = { ruling_party = neutrality }\r\nset_popularities = { neutrality = 100 }\r\nunknown_effect = yes\r\n',
    );
    const request = {
      operation: 'update',
      tag: 'TST',
      color: { r: 9, g: 9, b: 9 },
      history: { capital: 1, stability: 0.5, recruitCharacters: ['TST_nobody'] },
      apply: true,
    };
    const updated = await call(request);
    expect(updated.code).toBe('COUNTRY_WRITE_APPLIED');
    expect(await read('history/countries/TST - Test.txt')).toBe(
      '# start\r\ncapital = 1 # home\r\nset_politics = { ruling_party = neutrality }\r\nset_popularities = { neutrality = 100 }\r\nunknown_effect = yes\r\nset_stability = 0.5\r\nrecruit_character = TST_nobody\r\n',
    );
    expect(await read('common/countries/Test.txt')).toContain('color = { 9 9 9 }');
    expect(updated.data.missing.characters).toEqual(['TST_nobody']);
    const again = await call(request);
    expect(again.code).toBe('COUNTRY_WRITE_UNCHANGED');
  });

  it('lists the country in a bookmark of the game through a copy in the mod', async () => {
    const { call, read } = await fixture();
    const result = await call({
      operation: 'update',
      tag: 'TST',
      bookmark: {
        file: 'common/bookmarks/the_start.txt',
        name: 'START_NAME',
        ideology: 'neutrality',
        history: 'TST_START_DESC',
        role: 'minor',
      },
      apply: true,
    });
    expect(result.code).toBe('COUNTRY_WRITE_APPLIED');
    expect(await read('common/bookmarks/the_start.txt')).toBe(
      GAME_BOOKMARK.replace(
        '\t\teffect = {',
        '\t\t"TST" = {\n\t\t\thistory = "TST_START_DESC"\n\t\t\tideology = neutrality\n\t\t\tminor = yes\n\t\t}\n\t\teffect = {',
      ),
    );
    expect(result.data.missing.localisation).toEqual(['TST_START_DESC']);
  });

  it('refuses to remove a tag other files still name, then removes it cleanly', async () => {
    const { call, read, exists, put } = await fixture();
    expect((await call({ ...ADD, apply: true })).code).toBe('COUNTRY_WRITE_APPLIED');
    await put('events/new.txt', 'country_event = {\n\tid = new.1\n\ttrigger = { tag = NEW }\n}\n');
    const refused = await call({ operation: 'remove', tag: 'NEW', apply: true });
    expect(refused.status).toBe('error');
    const text = codeOf(refused);
    expect(text).toContain('COUNTRY_WRITE_STILL_REFERENCED');
    expect(text).toContain('events/new.txt:3');
    expect(await exists('history/countries/NEW - New Land.txt')).toBe(true);

    await put('events/new.txt', 'country_event = {\n\tid = new.1\n\t# NEW is gone\n}\n');
    const removed = await call({ operation: 'remove', tag: 'NEW', apply: true });
    expect(removed.code).toBe('COUNTRY_WRITE_APPLIED');
    expect(await read('common/country_tags/mod_countries.txt')).toBe(MOD_TAGS);
    expect(await exists('common/countries/NEW - New Land.txt')).toBe(false);
    expect(await exists('history/countries/NEW - New Land.txt')).toBe(false);
    expect(await read('common/countries/colors.txt')).toBe(GAME_COLORS);
    expect(removed.data.localisationKept).toEqual(['NEW', 'NEW_ADJ', 'NEW_DEF']);
  });

  it('warns about what the country names and the mod lacks, and still writes', async () => {
    const { call } = await fixture({ documentation: false, extraGameTags: 440 });
    const result = await call({
      ...ADD,
      history: { ...ADD.history, oob: 'NEW_1936', recruitCharacters: ['NEW_nobody'] },
      bookmark: {
        file: 'common/bookmarks/the_start.txt',
        name: 'START_NAME',
        ideology: 'democratic',
        history: 'NEW_START_DESC',
      },
      apply: true,
    });
    expect(result.code).toBe('COUNTRY_WRITE_APPLIED');
    const codes = result.diagnostics.map(({ code }) => code);
    for (const code of [
      'COUNTRY_WRITE_TAG_COUNT_HIGH',
      'COUNTRY_WRITE_OOB_MISSING',
      'COUNTRY_WRITE_CHARACTER_UNDEFINED',
      'COUNTRY_WRITE_LOCALISATION_MISSING',
      'COUNTRY_WRITE_RESERVED_NAMES_UNAVAILABLE',
      'COUNTRY_WRITE_FLAG_MISSING',
    ])
      expect(codes, code).toContain(code);
    expect(result.data.missing).toMatchObject({
      oob: ['history/units/NEW_1936.txt'],
      characters: ['NEW_nobody'],
      localisation: ['NEW_START_DESC'],
    });
  });

  it('edits an existing tag file under its own spelling and refuses unsafe file names', async () => {
    const { call, read } = await fixture();
    const result = await call({
      ...ADD,
      tagFile: 'common/Country_Tags/mod_countries.txt',
      apply: true,
    });
    expect(result.code).toBe('COUNTRY_WRITE_APPLIED');
    expect(result.changedFiles).toContain('common/country_tags/mod_countries.txt');
    expect(await read('common/country_tags/mod_countries.txt')).toContain('NEW = ');
    expect(result.changedFiles).not.toContain('common/Country_Tags/mod_countries.txt');
    for (const tagFile of [
      'common/country_tags/con.txt',
      'common/country_tags/a:b.txt',
      'common/country_tags/sub/x.txt',
      'common/country_tags/x.txt.',
    ]) {
      const refused = await call({ ...ADD, tag: 'NEX', tagFile });
      expect(refused.status, tagFile).toBe('error');
      expect(JSON.stringify(refused), tagFile).toContain('COUNTRY_WRITE_FILE_INVALID');
    }
    const long = await call({ ...ADD, tag: 'NEX', name: 'N'.repeat(90) });
    expect(JSON.stringify(long)).toContain('COUNTRY_WRITE_FILE_INVALID');
  });

  it('refuses to delete a country file another tag uses, and keeps one outside the mod', async () => {
    const { call, put, read, exists } = await fixture();
    await put('common/country_tags/mod_countries.txt', `${MOD_TAGS}TS2 = "countries/Test.txt"\n`);
    const shared = await call({ operation: 'remove', tag: 'TST', apply: true });
    expect(shared.status).toBe('error');
    expect(JSON.stringify(shared)).toContain('COUNTRY_WRITE_COUNTRY_FILE_SHARED');
    expect(JSON.stringify(shared)).toContain('TS2');
    expect(await exists('common/countries/Test.txt')).toBe(true);

    // A tag of the mod that points at a country file of the game: removal keeps that file.
    await put(
      'common/country_tags/mod_countries.txt',
      `${MOD_TAGS}GE2 = "countries/Germany.txt"\n`,
    );
    const kept = await call({ operation: 'remove', tag: 'GE2', apply: true });
    expect(kept.code).toBe('COUNTRY_WRITE_APPLIED');
    expect(kept.diagnostics.map(({ code }) => code)).toContain('COUNTRY_WRITE_COUNTRY_FILE_KEPT');
    expect(await read('common/country_tags/mod_countries.txt')).toBe(MOD_TAGS);

    const withBookmark = await call({
      operation: 'remove',
      tag: 'TST',
      bookmark: { file: 'common/bookmarks/the_start.txt' },
    });
    expect(withBookmark.status).toBe('error');
    expect(JSON.stringify(withBookmark)).toContain('remove takes no bookmark');
  });

  it('refuses tags, values and files it must not write', async () => {
    const { call, put, read } = await fixture();
    const refusal = async (args: Record<string, unknown>, code: string) => {
      const result = await call(args);
      expect(result.status, code).toBe('error');
      expect(codeOf(result)).toContain(code);
    };
    await refusal({ ...ADD, tag: '1AB' }, 'COUNTRY_WRITE_TAG_INVALID');
    await refusal({ ...ADD, tag: 'D05' }, 'COUNTRY_WRITE_TAG_RESERVED');
    await refusal({ ...ADD, tag: 'CON' }, 'COUNTRY_WRITE_TAG_RESERVED');
    const reserved = await call({ ...ADD, tag: 'TAG' });
    expect(codeOf(reserved)).toContain('COUNTRY_WRITE_TAG_RESERVED');
    expect(codeOf(reserved)).toContain('Reserved: D00-D99, AUX, CON, NUL, PRN, AND, LOG, TAG');
    await refusal({ ...ADD, tag: 'GER' }, 'COUNTRY_WRITE_TAG_EXISTS');
    await refusal({ ...ADD, tag: 'D01' }, 'COUNTRY_WRITE_TAG_RESERVED');
    await refusal(
      { ...ADD, history: { ...ADD.history, capital: 99 } },
      'COUNTRY_WRITE_CAPITAL_UNKNOWN',
    );
    await refusal(
      { ...ADD, graphicalCulture: { gfx: 'lunar_gfx', twoD: 'western_european_2d' } },
      'COUNTRY_WRITE_CULTURE_UNKNOWN',
    );
    await refusal(
      { ...ADD, history: { ...ADD.history, politics: { rulingParty: 'monarchy' } } },
      'COUNTRY_WRITE_IDEOLOGY_UNKNOWN',
    );
    await refusal(
      {
        ...ADD,
        history: { ...ADD.history, popularities: [{ ideology: 'democratic', value: 50 }] },
      },
      'COUNTRY_WRITE_POPULARITIES_INVALID',
    );
    await refusal(
      { operation: 'update', tag: 'GER', color: ADD.color },
      'COUNTRY_WRITE_NOT_IN_MOD',
    );
    await refusal({ operation: 'remove', tag: 'ZZZ' }, 'COUNTRY_WRITE_TAG_NOT_FOUND');
    await refusal(
      { ...ADD, tagFile: 'common/country_tags/00_countries.txt' },
      'COUNTRY_WRITE_TAG_FILE_SHADOWS',
    );
    await refusal({ ...ADD, tagFile: 'common/other/x.txt' }, 'COUNTRY_WRITE_FILE_INVALID');
    await refusal(
      {
        ...ADD,
        bookmark: { file: 'common/bookmarks/none.txt', name: 'X', ideology: 'democratic' },
      },
      'COUNTRY_WRITE_BOOKMARK_NOT_FOUND',
    );
    await refusal(
      {
        ...ADD,
        bookmark: { file: 'common/bookmarks/the_start.txt', name: 'NOPE', ideology: 'democratic' },
      },
      'COUNTRY_WRITE_BOOKMARK_NOT_FOUND',
    );
    await put('history/countries/NEW - Old.txt', 'capital = 1\n');
    await refusal(ADD, 'COUNTRY_WRITE_FILE_EXISTS');
    await put('common/country_tags/more.txt', 'TS2 = "countries/Test.txt"\n');
    await refusal({ ...ADD, tag: 'NEX' }, 'COUNTRY_WRITE_TAG_FILE_REQUIRED');
    await put('common/country_tags/dyn.txt', 'dynamic_tags = yes\n');
    await refusal(
      { ...ADD, tag: 'NEX', tagFile: 'common/country_tags/dyn.txt' },
      'COUNTRY_WRITE_TAG_FILE_DYNAMIC',
    );
    // Nothing above wrote a byte.
    expect(await read('common/country_tags/mod_countries.txt')).toBe(MOD_TAGS);
  });
});
