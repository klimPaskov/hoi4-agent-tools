import { rm, symlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { z } from 'zod/v4';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { callEngineOperation } from '../../src/hoi4_agent_tools/core/engine-operation.js';
import { documentationWorkspace } from '../../src/hoi4_agent_tools/reference/engine-tool.js';
import {
  documentationTarget,
  typescriptReferenceResult,
  type TypescriptReferenceTool,
} from '../../src/hoi4_agent_tools/reference/typescript-tool.js';
import {
  engineOperations,
  Parity,
  parityFixture,
  writeFiles,
  type Files,
  type ParityFixture,
} from '../helpers/parity.js';

/**
 * The tools of `hoi4-reference` on both sides: the TypeScript services and the engine operation
 * `tool.<name>`, with the same checked arguments and workspace.
 *
 * Refusals no fixture can provoke, so they have no case: REFERENCE_SOURCE_CHANGED (a file that
 * changes during the read), REFERENCE_RESPONSE_TOO_LARGE, REFERENCE_SECTION_AMBIGUOUS (two ids
 * with one 16 digit prefix), SCAN_BYTE_LIMIT and ENGINE_UNAVAILABLE.
 */

const BOM = '\uFEFF';

function dds(): Buffer {
  const bytes = Buffer.alloc(148);
  bytes.write('DDS ', 0, 'latin1');
  bytes.writeUInt32LE(124, 4);
  bytes.writeUInt32LE(64, 12);
  bytes.writeUInt32LE(64, 16);
  bytes.writeUInt32LE(4, 80);
  bytes.write('DXT5', 84, 'latin1');
  return bytes;
}

const MOD: Files = {
  'common/scripted_effects/parity_effects.txt': [
    'parity_gain = { add_political_power = 10 parity_nested = yes }',
    'parity_nested = { if = { limit = { has_war = no } set_country_flag = parity_flag set_country_flag = parity_second } }',
    'parity_twice = { add_stability = 0.01 }',
    'parity_long = {',
    ...Array.from({ length: 60 }, (_, index) => `\tset_country_flag = parity_long_${index}`),
    '}',
    '',
  ].join('\n'),
  'common/ideas/parity.txt':
    'ideas = { country = { parity_spirit = { modifier = { political_power_gain = 0.1 not_a_modifier = 1 } } parity_twice = { } } }\n',
  'common/characters/parity.txt':
    'characters = { PAR_leader = { name = PAR_leader portraits = { civilian = { large = GFX_PAR_missing } } country_leader = { ideology = parity_missing_ideology } } }\n',
  'common/decisions/parity.txt':
    'parity_category = { parity_decision = { cost = 10 available = { has_idea = parity_spirit } complete_effect = { parity_gain = yes } } }\n',
  'common/on_actions/parity.txt':
    'on_actions = { on_startup = { effect = { parity_gain = yes } } on_parity_unknown = { effect = { } } }\n',
  'common/raids/categories/parity.txt':
    'categories = { parity_category = { intel_source = air } }\n',
  'common/raids/parity.txt':
    'types = { parity_strike = { category = parity_category } parity_lost = { category = parity_nothing } }\n',
  'common/units/equipment/parity.txt': 'equipments = { parity_hull = { is_archetype = yes } }\n',
  'common/units/parity.txt': 'sub_units = { parity_infantry = { need = { parity_hull = 10 } } }\n',
  'history/units/PAR_1936.txt':
    'division_template = { name = "Parity" regiments = { parity_infantry = { x = 0 y = 0 } parity_nothing = { x = 0 y = 1 } } }\n',
  'history/countries/PAR - Parity.txt':
    'create_equipment_variant = { name = "First" type = parity_hull }\ncreate_equipment_variant = { name = "Lost" type = parity_nothing }\n',
  'interface/parity.gfx':
    'spriteTypes = {\n spriteType = { name = "GFX_parity_ok" texturefile = "gfx/interface/parity_ok.dds" }\n spriteType = { name = "GFX_parity_lost" texturefile = "gfx/interface/parity_lost.dds" }\n}\n',
  'gfx/interface/parity_ok.dds': dds(),
  'sound/parity.asset':
    'sound = { name = parity_sound file = "parity_missing.wav" }\nsoundeffect = { name = parity_effect sounds = { sound = parity_sound } }\n',
  'localisation/english/parity_l_english.yml': `${BOM}l_english:\n parity_spirit:0 "Spirit"\n parity_dup:0 "One"\n parity_dup:0 "Two"\n parity_broken:0 "Value [?missing] $parity_nothing$"\n PAR_leader:0 "Leader"\n parity_hull:0 "Hull"\n raid_type_parity_strike:0 "Strike"\n`,
  'localisation/german/parity_l_german.yml': `${BOM}l_german:\n parity_spirit:0 "Geist"\n`,
  'events/parity_events.txt':
    'add_namespace = parity\ncountry_event = { id = parity.1 title = parity.1.t is_triggered_only = yes option = { name = parity.1.a parity_gain = yes } }\ncountry_event = { id = parity.7 is_triggered_only = yes }\n',
};

const LONG_SKILL = `---\nname: parity-long\ndescription: "A long parity skill"\n---\n${'a line of the parity skill with text\n'.repeat(900)}`;

const SKILLS: Files = {
  '.agents/skills/parity-events/SKILL.md':
    "---\nname: parity-events\ndescription: 'Writes parity events'\n---\nbody\n",
  '.agents/skills/parity-events/references/notes.md': 'notes\n',
  '.agents/skills/parity-long/SKILL.md': LONG_SKILL,
  '.claude/skills/parity-second/SKILL.md': '# no frontmatter\n',
};

function lock(files: ReadonlyArray<{ path: string; installed_sha256: string }>): string {
  return JSON.stringify({
    source: {
      repository: 'parity/kit',
      revision: 'a'.repeat(40),
      release: '1.0.0',
      manifest_sha256: '0'.repeat(64),
    },
    files,
  });
}

const LOCKED: Files = {
  '.agents/skills/pinned/SKILL.md': 'pinned text\n',
  '.agents/skills/edited/SKILL.md': 'edited text\n',
  '.hoi4-mod-setup/install.lock.json': lock([
    {
      path: '.agents/skills/pinned/SKILL.md',
      installed_sha256: sha256Bytes(Buffer.from('pinned text\n')),
    },
    { path: '.agents/skills/edited/SKILL.md', installed_sha256: '1'.repeat(64) },
    { path: '.agents/skills/gone/SKILL.md', installed_sha256: '2'.repeat(64) },
  ]),
};

const WIKI = 'hoi4_wiki/Parity modding - Hearts of Iron 4 Wiki.md';

let fixture: ParityFixture;
let operations: ReadonlySet<string>;

beforeAll(async () => {
  fixture = await parityFixture([
    {
      id: 'parity',
      files: {
        ...MOD,
        ...SKILLS,
        [WIKI]:
          '# Parity\n\nintro <!-- a comment -->\n\n## Effects\n\n| name | a | b | c | text |\n| --- | --- | --- | --- | --- |\n| `add_parity` | x | add_parity = 5 | y | Gives **parity** points |\n\n```\n<!-- kept in code -->\n```\n\n## Events\n\nUse country_event to fire an event.\n',
      },
    },
    {
      id: 'extender',
      files: {
        'common/scripted_triggers/hse_present.txt':
          'hse_present = { hidden_trigger = { always = no } }\n',
      },
    },
    { id: 'locked', files: LOCKED },
    { id: 'badlock', files: { '.hoi4-mod-setup/install.lock.json': 'not json' } },
    { id: 'emptylock', files: { '.hoi4-mod-setup/install.lock.json': '{}' } },
    { id: 'badtext', files: { [WIKI]: Buffer.from([0x23, 0x20, 0xff, 0xfe, 0x0a]) } },
  ]);
  operations = await engineOperations();
}, 120_000);

afterAll(async () => {
  await fixture.dispose();
});

async function onEngine(
  tool: string,
  args: unknown,
  workspaceId: string,
): Promise<Record<string, unknown>> {
  const docsRoot = fixture.engine.resolver.config().docsRoot;
  let workspace: object;
  if (workspaceId === 'docs') {
    const target = await documentationTarget(fixture.engine);
    workspace = documentationWorkspace('docs', target!);
  } else workspace = fixture.engine.resolver.get(workspaceId);
  const { result } = await callEngineOperation({
    op: `tool.${tool}`,
    body: {
      arguments: args as Record<string, unknown>,
      workspace: docsRoot === undefined ? workspace : { ...workspace, docsRoot },
    },
    result: z.record(z.string(), z.unknown()),
  });
  return result;
}

interface Case {
  name: string;
  args: Record<string, unknown>;
  workspaceId?: string;
  refusal?: string;
}

function runner(tool: string, parity: Parity) {
  return async (item: Case): Promise<Record<string, unknown> | undefined> => {
    const workspaceId = item.workspaceId ?? 'parity';
    const args = { workspaceId, ...item.args };
    const answer = await parity.compare(
      tool,
      item.name,
      () =>
        typescriptReferenceResult(
          fixture.engine,
          `hoi4.${tool}` as TypescriptReferenceTool,
          args,
          {},
        ),
      () => onEngine(tool, args, workspaceId),
      item.refusal,
    );
    return (answer as { data?: Record<string, unknown> } | undefined)?.data;
  };
}

/** The engine takes the arguments as the server checks them, so the defaults are spelled out. */
const search = (query: string, extra: Record<string, unknown> = {}) => ({
  query,
  limit: 10,
  ...extra,
});

type Hit = { id: string; revision: string; source: string };

describe('reference tools, TypeScript against the engine', () => {
  it('reference_search', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('reference_search', parity);
    for (const query of [
      'add_political_power',
      'country_event',
      'add_parity',
      'how do I fire an event',
      'has_war trigger',
      'set_country_flag',
      'nothing matches this zzzzqqqq',
      'hse on_actions',
      'what can the extender do',
      'hse_on_province_captured',
    ])
      await run({ name: query, args: search(query) });
    for (const source of ['game_doc', 'wiki', 'script_doc'])
      await run({ name: `only ${source}`, args: search('event', { sources: [source] }) });
    await run({ name: 'limit 1', args: search('event', { limit: 1 }) });
    await run({ name: 'limit 12', args: search('event', { limit: 12 }) });
    await run({ name: 'mod with the extender', workspaceId: 'extender', args: search('event') });
    await run({ name: 'no mod', workspaceId: 'docs', args: search('add_political_power') });
    await run({
      name: 'invalid text',
      workspaceId: 'badtext',
      args: search('event'),
      refusal: 'REFERENCE_ENCODING_INVALID',
    });
    // A link out of the wiki folder; not every system lets a test make one.
    const outside = path.join(fixture.directory, 'outside.md');
    await writeFile(outside, '# Outside\n');
    const link = path.join(fixture.root('parity'), 'hoi4_wiki', 'zz_link.md');
    try {
      await symlink(outside, link);
      await run({ name: 'link out of the wiki', args: search('outside') });
      await rm(link);
    } catch {
      process.stdout.write('PARITY reference_search link out of the wiki skipped, no symlinks\n');
    }
    expect(parity.failures()).toEqual([]);
  });

  it('reference_read', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('reference_read', parity);
    const hits: Array<Hit & { workspaceId: string }> = [];
    for (const [workspaceId, query] of [
      ['parity', 'country_event'],
      ['parity', 'add_parity'],
      ['parity', 'what can the extender do'],
      ['docs', 'add_political_power'],
    ] as const) {
      const answer = await typescriptReferenceResult(
        fixture.engine,
        'hoi4.reference_search',
        { workspaceId, ...search(query, { limit: 4 }) },
        {},
      );
      for (const hit of (answer.data as { results: Hit[] }).results)
        hits.push({ ...hit, workspaceId });
    }
    expect(hits.length).toBeGreaterThan(0);
    for (const hit of hits) {
      const args = { id: hit.id, revision: hit.revision, maxLines: 40 };
      await run({ name: `hit ${hit.id}`, workspaceId: hit.workspaceId, args });
      await run({
        name: `hit ${hit.id} with source`,
        workspaceId: hit.workspaceId,
        args: { ...args, source: hit.source },
      });
    }
    const first = hits[0]!;
    const base = { id: first.id, revision: first.revision, maxLines: 40 };
    await run({ name: 'one line', args: { ...base, maxLines: 1 } });
    await run({ name: 'from a column', args: { ...base, startColumn: 3 } });
    await run({
      name: 'unknown id',
      args: { ...base, id: 'a'.repeat(16) },
      refusal: 'REFERENCE_SECTION_UNKNOWN',
    });
    await run({
      name: 'stale revision',
      args: { ...base, revision: '0'.repeat(12) },
      refusal: 'REFERENCE_REVISION_STALE',
    });
    await run({
      name: 'line outside the section',
      args: { ...base, startLine: 100_000 },
      refusal: 'REFERENCE_POSITION_OUTSIDE_SECTION',
    });
    await run({
      name: 'invalid text',
      workspaceId: 'badtext',
      args: { ...base, id: 'a'.repeat(16), source: 'wiki' },
      refusal: 'REFERENCE_ENCODING_INVALID',
    });
    expect(parity.failures()).toEqual([]);
  });

  it('reference_context', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('reference_context', parity);
    for (const surface of [
      'general',
      'event',
      'decision',
      'idea',
      'focus',
      'technology',
      'gui',
      'map',
      'localisation',
      'ai',
    ]) {
      await run({ name: surface, args: { surface, limit: 16 } });
      await run({
        name: `${surface} with a question`,
        args: { surface, limit: 16, question: 'fire an event from an option' },
      });
    }
    await run({ name: 'limit 1', args: { surface: 'event', limit: 1 } });
    await run({ name: 'no mod', workspaceId: 'docs', args: { surface: 'event', limit: 3 } });
    await run({
      name: 'invalid text',
      workspaceId: 'badtext',
      args: { surface: 'event', limit: 3 },
      refusal: 'REFERENCE_ENCODING_INVALID',
    });
    // Without a game folder and a docs pack there is no documentation without a mod.
    const bare = await parityFixture([{ id: 'bare', files: {} }], { game: false });
    try {
      await parity.compare(
        'reference_context',
        'no documentation',
        () =>
          typescriptReferenceResult(
            bare.engine,
            'hoi4.reference_context',
            { workspaceId: 'docs', surface: 'event', limit: 3 },
            {},
          ),
        async () => {
          const { result } = await callEngineOperation({
            op: 'tool.reference_context',
            body: {
              arguments: { workspaceId: 'docs', surface: 'event', limit: 3 },
              workspace: documentationWorkspace('docs', { modRoot: bare.root('bare') }),
            },
            result: z.record(z.string(), z.unknown()),
          });
          return result;
        },
        'REFERENCE_DOCUMENTATION_UNAVAILABLE',
      );
    } finally {
      await rm(bare.directory, { recursive: true, force: true });
    }
    expect(parity.failures()).toEqual([]);
  });

  it('source_lookup', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('source_lookup', parity);
    const defaults = {
      includeReferences: true,
      maxDefinitions: 3,
      maxReferences: 10,
      maxLines: 30,
      view: 'source',
      maxChildren: 20,
      childOffset: 0,
    };
    const effect = { ...defaults, symbol: 'parity_gain', kind: 'scripted_effect' };
    const long = { ...defaults, symbol: 'parity_long', kind: 'scripted_effect' };
    const nested = { ...defaults, symbol: 'parity_nested', kind: 'scripted_effect' };
    const file = 'common/scripted_effects/parity_effects.txt';
    const cases: Case[] = [
      { name: 'effect', args: effect },
      { name: 'any kind', args: { ...defaults, symbol: 'parity_gain' } },
      { name: 'two kinds', args: { ...defaults, symbol: 'parity_twice' } },
      { name: 'event', args: { ...defaults, symbol: 'parity.1', kind: 'event' } },
      { name: 'decision', args: { ...defaults, symbol: 'parity_decision' } },
      { name: 'idea', args: { ...defaults, symbol: 'parity_spirit', kind: 'idea' } },
      { name: 'localisation', args: { ...defaults, symbol: 'parity_spirit' } },
      { name: 'without references', args: { ...effect, includeReferences: false } },
      {
        name: 'small limits',
        args: { ...effect, maxReferences: 0, maxLines: 1, maxDefinitions: 1 },
      },
      { name: 'structure', args: { ...nested, view: 'structure' } },
      { name: 'key path', args: { ...nested, keyPath: [{ key: 'if' }, { key: 'limit' }] } },
      { name: 'key path by index', args: { ...nested, keyPath: [{ index: 0 }] } },
      {
        name: 'occurrence',
        args: { ...nested, keyPath: [{ key: 'if' }, { key: 'set_country_flag', occurrence: 1 }] },
      },
      { name: 'children from 50', args: { ...long, view: 'structure', childOffset: 50 } },
      { name: 'from a line', args: { ...long, fromLine: 20 } },
      { name: 'from a column', args: { ...long, fromLine: 20, fromColumn: 3 } },
      { name: 'locate', args: { ...defaults, path: file, line: 2 } },
      { name: 'locate a column', args: { ...defaults, path: `mod:${file}`, line: 2, column: 30 } },
      {
        name: 'unknown symbol',
        args: { ...defaults, symbol: 'parity_gian' },
      },
      {
        name: 'unknown symbol with a kind',
        args: { ...defaults, symbol: 'zz_nothing_at_all', kind: 'scripted_effect' },
      },
      {
        name: 'ambiguous kind',
        args: { ...defaults, symbol: 'parity_twice', view: 'structure' },
        refusal: 'SOURCE_KIND_AMBIGUOUS',
      },
      {
        name: 'stale revision',
        args: { ...effect, expectedRevision: '0'.repeat(64) },
        refusal: 'SOURCE_REVISION_STALE',
      },
      {
        name: 'line outside the definition',
        args: { ...effect, fromLine: 60 },
        refusal: 'SOURCE_LINE_OUTSIDE_DEFINITION',
      },
      {
        name: 'file not indexed',
        args: { ...defaults, path: 'common/nothing.txt', line: 1 },
        refusal: 'SOURCE_FILE_NOT_INDEXED',
      },
      {
        name: 'line outside the file',
        args: { ...defaults, path: file, line: 10_000 },
        refusal: 'SOURCE_LINE_OUTSIDE_FILE',
      },
      {
        name: 'column outside the line',
        args: { ...defaults, path: file, line: 1, column: 10_000 },
        refusal: 'SOURCE_COLUMN_OUTSIDE_LINE',
      },
      {
        name: 'unknown key',
        args: { ...nested, keyPath: [{ key: 'else' }] },
        refusal: 'SOURCE_PATH_UNKNOWN',
      },
      {
        name: 'unknown index',
        args: { ...nested, keyPath: [{ index: 99 }] },
        refusal: 'SOURCE_INDEX_UNKNOWN',
      },
      {
        name: 'ambiguous key',
        args: { ...nested, keyPath: [{ key: 'if' }, { key: 'set_country_flag' }] },
        refusal: 'SOURCE_PATH_AMBIGUOUS',
      },
      {
        name: 'key of a scalar',
        args: { ...effect, keyPath: [{ key: 'add_political_power' }, { key: 'x' }] },
        refusal: 'SOURCE_PATH_NOT_BLOCK',
      },
      {
        name: 'child offset outside',
        args: { ...nested, view: 'structure', childOffset: 99 },
        refusal: 'SOURCE_CHILD_OFFSET_OUTSIDE_SELECTION',
      },
      {
        name: 'position outside the selection',
        args: { ...nested, keyPath: [{ key: 'if' }], fromLine: 1 },
        refusal: 'SOURCE_POSITION_OUTSIDE_SELECTION',
      },
      {
        name: 'no structure in localisation',
        args: { ...defaults, symbol: 'l_english:parity_spirit', view: 'structure' },
        refusal: 'SOURCE_STRUCTURE_UNAVAILABLE',
      },
    ];
    for (const item of cases) await run(item);
    expect(parity.failures()).toEqual([]);
  });

  it('mod_index', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('mod_index', parity);
    const base = { mode: 'overview', layer: 'mod', kind: 'event' };
    await run({ name: 'overview', args: base });
    await run({ name: 'overview of every layer', args: { ...base, layer: 'all' } });
    for (const kind of ['event', 'focus', 'decision', 'idea', 'leader', 'technology'])
      await run({
        name: `next ${kind} id`,
        args: {
          ...base,
          mode: 'next_id',
          kind,
          ...(kind === 'event' ? { namespace: 'parity' } : { prefix: 'parity_' }),
        },
      });
    await run({
      name: 'next id without a prefix',
      args: { ...base, mode: 'next_id', kind: 'focus' },
      refusal: 'MOD_INDEX_PREFIX_REQUIRED',
    });
    expect(parity.failures()).toEqual([]);
  });

  it('skill', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('skill', parity);
    const load = (name: string, extra: Record<string, unknown> = {}) => ({
      name,
      file: 'SKILL.md',
      offset: 0,
      acceptLocalEdits: false,
      ...extra,
    });
    const list = { file: 'SKILL.md', offset: 0, acceptLocalEdits: false };
    for (const workspaceId of ['parity', 'locked', 'extender'])
      await run({ name: `list ${workspaceId}`, workspaceId, args: list });
    await run({ name: 'load', args: load('parity-events') });
    await run({
      name: 'another file',
      args: load('parity-events', { file: 'references/notes.md' }),
    });
    const long = await run({ name: 'long file', args: load('parity-long') });
    const next = (long?.skill as { nextOffset?: number } | undefined)?.nextOffset ?? 1;
    await run({ name: 'second page', args: load('parity-long', { offset: next }) });
    await run({ name: 'shipped', args: load('script-extender') });
    await run({ name: 'shipped, second page', args: load('script-extender', { offset: 400 }) });
    await run({ name: 'pinned', workspaceId: 'locked', args: load('pinned') });
    await run({
      name: 'edited, accepted',
      workspaceId: 'locked',
      args: load('edited', { acceptLocalEdits: true }),
    });
    await run({
      name: 'edited',
      workspaceId: 'locked',
      args: load('edited'),
      refusal: 'SKILL_TEXT_DRIFTED',
    });
    await run({
      name: 'missing file of the lock',
      workspaceId: 'locked',
      args: load('gone'),
      refusal: 'SKILL_FILE_MISSING',
    });
    await run({ name: 'unknown skill', args: load('nothing'), refusal: 'SKILL_NOT_FOUND' });
    await run({
      name: 'unknown file',
      args: load('parity-events', { file: 'nothing.md' }),
      refusal: 'SKILL_FILE_NOT_FOUND',
    });
    await run({
      name: 'offset past the end',
      args: load('parity-events', { offset: 100_000 }),
      refusal: 'SKILL_OFFSET_INVALID',
    });
    await run({
      name: 'shipped, offset past the end',
      args: load('script-extender', { offset: 1_000_000 }),
      refusal: 'SKILL_OFFSET_INVALID',
    });
    for (const workspaceId of ['badlock', 'emptylock'])
      await run({
        name: `list with ${workspaceId}`,
        workspaceId,
        args: list,
        refusal: 'SKILL_LOCK_INVALID',
      });
    // A skill file that leads out of the mod; not every system lets a test make such a link.
    const outside = path.join(fixture.directory, 'outside-skill.md');
    await writeFile(outside, 'outside\n');
    await writeFiles(fixture.root('parity'), { '.agents/skills/parity-link/a.md': 'a\n' });
    try {
      await symlink(
        outside,
        path.join(fixture.root('parity'), '.agents', 'skills', 'parity-link', 'SKILL.md'),
      );
      await run({ name: 'link out of the mod', args: load('parity-link') });
    } catch {
      process.stdout.write('PARITY skill link out of the mod skipped, no symlinks\n');
    }
    expect(parity.failures()).toEqual([]);
  });

  it('localisation_inspect', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('localisation_inspect', parity);
    await run({ name: 'audit', args: { mode: 'audit', limit: 5 } });
    await run({ name: 'audit, one example', args: { mode: 'audit', limit: 1 } });
    await run({ name: 'audit of german', args: { mode: 'audit', language: 'german', limit: 5 } });
    await run({ name: 'coverage', args: { mode: 'coverage', limit: 5 } });
    await run({
      name: 'coverage of german',
      args: { mode: 'coverage', language: 'german', limit: 5 },
    });
    await run({ name: 'key', args: { mode: 'key', key: 'parity_spirit', limit: 5 } });
    await run({ name: 'duplicate key', args: { mode: 'key', key: 'parity_dup', limit: 1 } });
    await run({
      name: 'unknown key',
      args: { mode: 'key', key: 'parity_nothing_at_all', limit: 5 },
      refusal: 'LOCALISATION_KEY_NOT_FOUND',
    });
    expect(parity.failures()).toEqual([]);
  });

  it('idea_inspect', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('idea_inspect', parity);
    for (const [kind, id] of [
      ['idea', 'parity_spirit'],
      ['character', 'PAR_leader'],
    ] as const) {
      await run({ name: `audit ${kind}`, args: { kind, audit: true, limit: 5 } });
      await run({ name: `audit ${kind}, one example`, args: { kind, audit: true, limit: 1 } });
      await run({ name: kind, args: { kind, id, audit: false, limit: 5 } });
      await run({ name: `unknown ${kind}`, args: { kind, id: 'nothing', audit: false, limit: 5 } });
    }
    expect(parity.failures()).toEqual([]);
  });

  it('system_inspect', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('system_inspect', parity);
    for (const kind of [
      'on_actions',
      'mio',
      'balance_of_power',
      'special_project',
      'operation',
      'raid',
    ])
      await run({ name: `audit ${kind}`, args: { kind, audit: true, limit: 5 } });
    await run({
      name: 'hook',
      args: { kind: 'on_actions', id: 'on_startup', audit: false, limit: 5 },
    });
    await run({ name: 'raid', args: { kind: 'raid', id: 'parity_lost', audit: false, limit: 5 } });
    await run({
      name: 'unknown raid',
      args: { kind: 'raid', id: 'nothing', audit: false, limit: 5 },
      refusal: 'SYSTEM_DEFINITION_NOT_FOUND',
    });
    expect(parity.failures()).toEqual([]);
  });

  it('unit_inspect', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('unit_inspect', parity);
    for (const [kind, id] of [
      ['oob', 'PAR_1936'],
      ['sub_unit', 'parity_infantry'],
      ['equipment', 'parity_hull'],
      ['variant', 'Lost'],
    ] as const) {
      await run({ name: `audit ${kind}`, args: { kind, audit: true, limit: 5 } });
      await run({ name: kind, args: { kind, id, audit: false, limit: 5 } });
      await run({
        name: `unknown ${kind}`,
        args: { kind, id: 'nothing', audit: false, limit: 5 },
        refusal: 'UNIT_DEFINITION_NOT_FOUND',
      });
    }
    expect(parity.failures()).toEqual([]);
  });

  it('asset_inspect', async () => {
    const parity = new Parity(operations, fixture);
    const run = runner('asset_inspect', parity);
    for (const [kind, id] of [
      ['sprite', 'GFX_parity_lost'],
      ['sound', 'parity_effect'],
      ['flag', 'PAR'],
    ] as const) {
      await run({ name: `audit ${kind}`, args: { kind, audit: true, limit: 5 } });
      await run({ name: kind, args: { kind, id, audit: false, limit: 5 } });
      await run({
        name: `unknown ${kind}`,
        args: { kind, id: 'nothing', audit: false, limit: 5 },
        refusal: 'ASSET_NOT_FOUND',
      });
    }
    expect(parity.failures()).toEqual([]);
  });
});
