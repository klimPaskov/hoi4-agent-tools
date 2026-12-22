import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { CreateTaskResultSchema } from '@modelcontextprotocol/sdk/types.js';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import {
  helpfulErrorProblems,
  launchSmokeServer,
  successProblems,
  writeSmokeConfig,
  type SmokeServer,
} from '../helpers/mcp-stdio-smoke.js';
import {
  ALL_TOOLS,
  readOnlyCalls,
  wrongFieldCalls,
  type SmokeSubjects,
} from '../helpers/smoke-calls.js';
import { buildSyntheticSmokeWorkspace } from '../helpers/smoke-fixture.js';
import { SmokeLedger } from '../helpers/smoke-ledger.js';
import { runWorldFlow } from '../helpers/smoke-world.js';
import { syntheticGeography } from '../helpers/geography-fixture.js';

/**
 * End-to-end smoke over the real stdio entry point: every exposed tool is called once with a
 * realistic agent-style argument shape, once with a deliberately wrong field, and the map
 * operations run against a generated world. The same tool list is checked against the local
 * suite (`tests/local/mcp-stdio-smoke.test.ts`) that targets the installed game and a real mod.
 */

const ledger = new SmokeLedger();
let temporary = '';
let server: SmokeServer;
let rewriteGuiMod = '';
let rewriteFocusMod = '';

const subjects: SmokeSubjects = {
  workspaceId: 'smoke',
  documentationQuery: 'add_political_power',
  eventId: 'synthetic_alpha.1',
  eventNamespace: 'synthetic_alpha',
  eventFile: 'events/synthetic_alpha_01.txt',
  focusFile: 'common/national_focus/synthetic_acceptance.txt',
  focusTreeId: 'synthetic_acceptance_tree',
  guiWindow: 'synthetic_gui_window',
  decision: {
    id: 'synthetic_decision_00_choice',
    file: 'common/decisions/synthetic_probability_decisions.txt',
  },
  scriptedEffect: {
    id: 'synthetic_focus_reward_effect',
    file: 'common/scripted_effects/synthetic_acceptance.txt',
  },
  technology: { id: 'synthetic_tech_0001', folder: 'synthetic_folder_00' },
  probability: {
    path: 'common/decisions/synthetic_probability_decisions.txt',
    candidates: ['synthetic_decision_00_choice'],
    state: { has_war: false, 'variable.pressure': 80 },
  },
};

beforeAll(async () => {
  temporary = await mkdtemp(path.join(tmpdir(), 'hoi4-stdio-smoke-'));
  const { mod, game, userRoot } = await buildSyntheticSmokeWorkspace(
    path.join(temporary, 'synthetic'),
  );
  // One copy per rewrite so a rewrite is judged on its own fixture, not on the other's findings.
  rewriteFocusMod = path.join(temporary, 'rewrite-focus-mod');
  rewriteGuiMod = path.join(temporary, 'rewrite-gui-mod');
  await cp(path.resolve('fixtures', 'focus', 'workspace'), rewriteFocusMod, { recursive: true });
  await cp(path.resolve('fixtures', 'gui', 'workspace'), rewriteGuiMod, { recursive: true });
  const worldMod = path.join(temporary, 'world-mod');
  const worldGame = path.join(temporary, 'world-game');
  await cp(path.resolve('fixtures', 'map', 'roots', 'game'), worldGame, { recursive: true });
  await mkdir(worldMod, { recursive: true });
  await writeFile(path.join(worldMod, 'descriptor.mod'), 'name="Smoke world"\n');
  const config = await writeSmokeConfig(
    path.join(temporary, 'config'),
    [
      { id: 'smoke', name: 'Smoke fixture', root: mod, gameRoot: game, includeGameDlc: false },
      { id: 'rewrite_focus', name: 'Smoke focus rewrite copy', root: rewriteFocusMod },
      { id: 'rewrite_gui', name: 'Smoke GUI rewrite copy', root: rewriteGuiMod },
      { id: 'world', name: 'Smoke world', root: worldMod, gameRoot: worldGame },
    ],
    { gameUserRoot: userRoot },
  );
  server = await launchSmokeServer(config);
}, 300_000);

afterAll(async () => {
  // eslint-disable-next-line @typescript-eslint/no-unnecessary-condition -- beforeAll may have failed before the server started
  await server?.close();
  await ledger.write(process.env.HOI4_SMOKE_REPORT, 'Synthetic fixture', ALL_TOOLS);
  if (temporary !== '') await rm(temporary, { recursive: true, force: true, maxRetries: 10 });
});

describe('stdio smoke: synthetic fixture', () => {
  it('exposes exactly the documented tool list', () => {
    expect([...server.toolNames].sort()).toEqual([...ALL_TOOLS].sort());
  });

  it('answers a realistic call to every read-only tool within bounds', async () => {
    const failures: string[] = [];
    let searchHit: { id: string; revision: string } | undefined;
    for (const call of readOnlyCalls(subjects)) {
      const result = await server.call(call.tool, call.label, call.args);
      const problems = successProblems(result, call.tolerate);
      ledger.record(result, 'success', problems);
      if (problems.length > 0)
        failures.push(`${call.tool} (${call.label}): ${problems.join('; ')}`);
      if (call.tool === 'hoi4.reference_search' && problems.length === 0) {
        const first = (
          result.structured.data as { results?: Array<{ id: string; revision: string }> }
        ).results?.[0];
        if (first !== undefined) searchHit = first;
      }
    }
    expect(searchHit, 'reference_search found nothing to read').toBeDefined();
    const read = await server.call('hoi4.reference_read', 'read the first search hit', {
      workspaceId: 'smoke',
      id: searchHit!.id,
      revision: searchHit!.revision,
      maxLines: 10,
    });
    const readProblems = successProblems(read);
    ledger.record(read, 'success', readProblems);
    if (readProblems.length > 0) failures.push(`hoi4.reference_read: ${readProblems.join('; ')}`);
    expect(failures).toEqual([]);
  }, 900_000);

  it('rewrites a temporary copy: compact a focus tree and create a GUI window', async () => {
    const compact = await server.call('hoi4.focus_rewrite', 'compact an existing tree', {
      workspaceId: 'rewrite_focus',
      relativePath: subjects.focusFile,
      treeId: subjects.focusTreeId,
      layoutMode: 'compact',
    });
    const compactProblems = successProblems(compact);
    ledger.record(compact, 'rewrite', compactProblems);
    expect(compactProblems).toEqual([]);

    const helper = {
      version: 1,
      root: {
        id: 'smoke_window',
        kind: 'column',
        name: 'smoke_window',
        width: 320,
        height: 200,
        children: [],
      },
    };
    const created = await server.call('hoi4.gui_rewrite', 'create a window from helpers', {
      workspaceId: 'rewrite_gui',
      mode: 'helpers',
      relativePath: 'interface/smoke_window.gui',
      windowName: 'smoke_window',
      scenario: { id: 'smoke', resolution: { width: 640, height: 360 } },
      helper,
    });
    const createdProblems = successProblems(created);
    ledger.record(created, 'rewrite', createdProblems);
    expect(createdProblems).toEqual([]);
    expect(
      await readFile(path.join(rewriteGuiMod, 'interface', 'smoke_window.gui'), 'utf8'),
    ).toContain('smoke_window');
  }, 900_000);

  it('adds a localisation key to a temporary copy', async () => {
    const added = await server.call('hoi4.localisation_write', 'add a key and write it', {
      workspaceId: 'rewrite_gui',
      mode: 'add',
      apply: true,
      entries: [{ key: 'smoke_localisation_key', text: 'Smoke' }],
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('LOCALISATION_CHANGES_APPLIED');
    expect(
      (added.structured.data.files as Array<{ path: string }>).map(({ path }) => path),
    ).toEqual(['localisation/english/synthetic_acceptance_l_english.yml']);
    expect(
      await readFile(
        path.join(rewriteGuiMod, 'localisation', 'english', 'synthetic_acceptance_l_english.yml'),
        'utf8',
      ),
    ).toContain('smoke_localisation_key: "Smoke"');
  }, 300_000);

  it('adds an idea to a temporary copy', async () => {
    const ideasFile = path.join(rewriteGuiMod, 'common', 'ideas', 'smoke_ideas.txt');
    await mkdir(path.dirname(ideasFile), { recursive: true });
    await writeFile(ideasFile, 'ideas = {\n\tcountry = {\n\t}\n}\n');
    const added = await server.call('hoi4.idea_write', 'add an idea and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      id: 'smoke_spirit',
      category: 'country',
      body: 'picture = smoke_spirit',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('IDEA_WRITE_APPLIED');
    expect(await readFile(ideasFile, 'utf8')).toBe(
      'ideas = {\n\tcountry = {\n\t\tsmoke_spirit = {\n\t\t\tpicture = smoke_spirit\n\t\t}\n\t}\n}\n',
    );
  }, 300_000);

  it('adds a division template to a new oob file of a temporary copy', async () => {
    const unitsFile = path.join(rewriteGuiMod, 'common', 'units', 'smoke_units.txt');
    await mkdir(path.dirname(unitsFile), { recursive: true });
    await writeFile(
      unitsFile,
      ['sub_units = {', '\tsmoke_infantry = { combat_width = 2 group = infantry }', '}', ''].join(
        '\n',
      ),
    );
    const oobFile = path.join(rewriteGuiMod, 'history', 'units', 'smoke_oob.txt');
    const added = await server.call('hoi4.oob_write', 'add a division template and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      kind: 'division_template',
      file: 'history/units/smoke_oob.txt',
      createFile: true,
      template: { name: 'Smoke Division', regiments: [{ unit: 'smoke_infantry', x: 0, y: 0 }] },
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('OOB_WRITE_APPLIED');
    expect(await readFile(oobFile, 'utf8')).toBe(
      [
        'division_template = {',
        '	name = "Smoke Division"',
        '	regiments = {',
        '		smoke_infantry = {',
        '			x = 0',
        '			y = 0',
        '		}',
        '	}',
        '}',
        '',
      ].join('\n'),
    );
  }, 300_000);

  it('adds a character to a temporary copy', async () => {
    const charactersFile = path.join(rewriteGuiMod, 'common', 'characters', 'smoke_characters.txt');
    await mkdir(path.dirname(charactersFile), { recursive: true });
    await writeFile(charactersFile, 'characters = {\n}\n');
    const added = await server.call('hoi4.character_write', 'add a character and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      id: 'SMK_smoke_person',
      body: 'name = SMK_smoke_person',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('CHARACTER_WRITE_APPLIED');
    expect(await readFile(charactersFile, 'utf8')).toBe(
      'characters = {\n\tSMK_smoke_person = {\n\t\tname = SMK_smoke_person\n\t}\n}\n',
    );
  }, 300_000);

  it('adds a country to a temporary copy', async () => {
    const tagsFile = path.join(rewriteGuiMod, 'common', 'country_tags', 'smoke_tags.txt');
    await mkdir(path.dirname(tagsFile), { recursive: true });
    await writeFile(tagsFile, 'SMA = "countries/Smoke A.txt"\n');
    const added = await server.call('hoi4.country_write', 'add a country and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      tag: 'SMK',
      name: 'Smoke Land',
      graphicalCulture: { gfx: 'western_european_gfx', twoD: 'western_european_2d' },
      color: { r: 10, g: 20, b: 30 },
      history: {
        capital: 1,
        politics: { rulingParty: 'neutrality' },
        popularities: [{ ideology: 'neutrality', value: 100 }],
      },
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('COUNTRY_WRITE_APPLIED');
    expect(await readFile(tagsFile, 'utf8')).toBe(
      'SMA = "countries/Smoke A.txt"\nSMK = "countries/SMK - Smoke Land.txt"\n',
    );
    expect(
      await readFile(
        path.join(rewriteGuiMod, 'history', 'countries', 'SMK - Smoke Land.txt'),
        'utf8',
      ),
    ).toContain('capital = 1');
  }, 300_000);

  it('adds an event to a temporary copy', async () => {
    const eventsFile = path.join(rewriteGuiMod, 'events', 'smoke_events.txt');
    await mkdir(path.dirname(eventsFile), { recursive: true });
    await writeFile(eventsFile, 'add_namespace = smoke_events\n');
    const added = await server.call('hoi4.event_write', 'add an event and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      id: 'smoke_events.1',
      body: 'is_triggered_only = yes',
      file: 'events/smoke_events.txt',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('EVENT_WRITE_APPLIED');
    expect(await readFile(eventsFile, 'utf8')).toBe(
      'add_namespace = smoke_events\n\ncountry_event = {\n\tid = smoke_events.1\n\tis_triggered_only = yes\n}\n',
    );
  }, 300_000);

  it('adds a decision to a temporary copy', async () => {
    const decisionsFile = path.join(rewriteGuiMod, 'common', 'decisions', 'smoke_decisions.txt');
    await mkdir(path.dirname(decisionsFile), { recursive: true });
    await writeFile(decisionsFile, 'smoke_category = {\n}\n');
    const added = await server.call('hoi4.decision_write', 'add a decision and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      id: 'smoke_decision',
      category: 'smoke_category',
      body: 'cost = 1',
      file: 'common/decisions/smoke_decisions.txt',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('DECISION_WRITE_APPLIED');
    expect(await readFile(decisionsFile, 'utf8')).toBe(
      'smoke_category = {\n\tsmoke_decision = {\n\t\tcost = 1\n\t}\n}\n',
    );
  }, 300_000);

  it('adds a technology to a temporary copy', async () => {
    const techsFile = path.join(rewriteGuiMod, 'common', 'technologies', 'smoke_technologies.txt');
    await mkdir(path.dirname(techsFile), { recursive: true });
    await writeFile(techsFile, 'technologies = {\n}\n');
    const added = await server.call('hoi4.tech_write', 'add a technology and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      id: 'smoke_technology',
      body: 'research_cost = 1\nstart_year = 1936',
      file: 'common/technologies/smoke_technologies.txt',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('TECH_WRITE_APPLIED');
    expect(await readFile(techsFile, 'utf8')).toBe(
      'technologies = {\n\tsmoke_technology = {\n\t\tresearch_cost = 1\n\t\tstart_year = 1936\n\t}\n}\n',
    );
  }, 300_000);

  it('adds a doctrine to a temporary copy', async () => {
    const doctrinesFile = path.join(
      rewriteGuiMod,
      'common',
      'doctrines',
      'tracks',
      'smoke_tracks.txt',
    );
    await mkdir(path.dirname(doctrinesFile), { recursive: true });
    await writeFile(doctrinesFile, 'smoke_track_a = {\n\tname = SMOKE_TRACK_A\n}\n');
    const added = await server.call('hoi4.doctrine_write', 'add a doctrine and write it', {
      workspaceId: 'rewrite_gui',
      operation: 'add',
      kind: 'track',
      id: 'smoke_track_b',
      body: 'name = SMOKE_TRACK_B',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('DOCTRINE_WRITE_APPLIED');
    expect(await readFile(doctrinesFile, 'utf8')).toBe(
      'smoke_track_a = {\n\tname = SMOKE_TRACK_A\n}\n\nsmoke_track_b = {\n\tname = SMOKE_TRACK_B\n}\n',
    );
  }, 300_000);

  it('adds an AI strategy to a temporary copy', async () => {
    const strategyFile = path.join(rewriteGuiMod, 'common', 'ai_strategy', 'smoke_strategies.txt');
    await mkdir(path.dirname(strategyFile), { recursive: true });
    await writeFile(strategyFile, 'smoke_strategy_a = {\n\tabort_when_not_enabled = yes\n}\n');
    const added = await server.call('hoi4.common_write', 'add an AI strategy and write it', {
      workspaceId: 'rewrite_gui',
      kind: 'ai_strategy',
      operation: 'add',
      id: 'smoke_strategy_b',
      body: 'abort_when_not_enabled = yes\nai_strategy = { type = conquer id = "AAA" value = 10 }',
      apply: true,
    });
    const problems = successProblems(added);
    ledger.record(added, 'rewrite', problems);
    expect(problems).toEqual([]);
    expect(added.structured.code).toBe('COMMON_WRITE_APPLIED');
    expect(await readFile(strategyFile, 'utf8')).toBe(
      'smoke_strategy_a = {\n\tabort_when_not_enabled = yes\n}\n\nsmoke_strategy_b = {\n\tabort_when_not_enabled = yes\n\tai_strategy = { type = conquer id = "AAA" value = 10 }\n}\n',
    );
  }, 300_000);

  it('creates, reshapes and repairs a generated world', async () => {
    const rows = await runWorldFlow(server, path.join(temporary, 'world-mod'), 'world');
    for (const { result, kind, problems } of rows) ledger.record(result, kind, problems);
    expect(rows.flatMap(({ problems }) => problems)).toEqual([]);
  }, 1_800_000);

  it('previews a geography model, inline and from a workspace file, without changing the mod', async () => {
    const worldMod = path.join(temporary, 'world-mod');
    await mkdir(path.join(worldMod, 'geography'), { recursive: true });
    const model = syntheticGeography();
    await writeFile(path.join(worldMod, 'geography', 'smoke.json'), JSON.stringify(model));
    for (const [label, source] of [
      ['inline geography', { geography: model }],
      ['geographyPath file', { geographyPath: 'geography/smoke.json' }],
    ] as const) {
      const previewed = await server.call('hoi4.map_rewrite', `preview a model: ${label}`, {
        workspaceId: 'world',
        preview: true,
        operations: [{ id: 'world', kind: 'create_world', width: 4096, height: 2048, ...source }],
      });
      const problems = successProblems(previewed);
      ledger.record(previewed, 'rewrite', problems);
      expect(problems).toEqual([]);
      expect(previewed.structured.code).toBe('MAP_GEOGRAPHY_PREVIEW_READY');
      expect(previewed.structured.artifacts?.map(({ name }) => name)).toEqual([
        'map-geography-overlay.png',
        'map-geography-report.json',
      ]);
    }
  }, 300_000);

  it('inspects and cancels a background job created through a native task', async () => {
    const created = await server.client.request(
      {
        method: 'tools/call',
        params: {
          name: 'hoi4.focus_inspect',
          arguments: { workspaceId: 'smoke', treeId: subjects.focusTreeId },
        },
      },
      CreateTaskResultSchema,
      { task: { ttl: 120_000 } },
    );
    const jobId = /job_[a-f0-9]{64}/u.exec(created.task.taskId)?.[0];
    expect(jobId, `task id ${created.task.taskId} carries its job id`).toBeDefined();
    await vi.waitFor(
      async () => {
        expect((await server.client.experimental.tasks.getTask(created.task.taskId)).status).toBe(
          'completed',
        );
      },
      { timeout: 240_000, interval: 250 },
    );
    const inspected = await server.call('hoi4.job_inspect', 'result of a finished job', {
      workspaceId: 'smoke',
      jobId: jobId!,
    });
    const inspectedProblems = successProblems(inspected);
    ledger.record(inspected, 'job', inspectedProblems);
    expect(inspectedProblems).toEqual([]);
    expect(inspected.structured.code).toBe('FOCUS_INSPECTED');
    const cancelled = await server.call('hoi4.job_cancel', 'cancel a job that already completed', {
      workspaceId: 'smoke',
      jobId: jobId!,
    });
    const cancelledProblems = successProblems(cancelled);
    ledger.record(cancelled, 'job', cancelledProblems);
    expect(cancelledProblems).toEqual([]);
  }, 900_000);

  it('explains one wrong field per tool with the field name and a working example', async () => {
    const failures: string[] = [];
    for (const call of wrongFieldCalls('smoke')) {
      const result = await server.call(call.tool, `wrong field ${call.field}`, call.args);
      const problems = helpfulErrorProblems(result, call.field);
      ledger.record(result, 'wrong-field', problems);
      if (problems.length > 0) failures.push(`${call.tool}: ${problems.join('; ')}`);
    }
    expect(failures).toEqual([]);
  }, 900_000);

  it('covers every exposed tool with a success and a wrong-field call', () => {
    const coverage = ledger.coverage(ALL_TOOLS, ['wrong-field']);
    expect([...coverage].filter(([, covered]) => !covered).map(([tool]) => tool)).toEqual([]);
    const succeeded = new Set(
      ledger.rows.filter((row) => row.kind !== 'wrong-field' && row.passed).map((row) => row.tool),
    );
    expect(ALL_TOOLS.filter((tool) => !succeeded.has(tool))).toEqual([]);
  });
});
