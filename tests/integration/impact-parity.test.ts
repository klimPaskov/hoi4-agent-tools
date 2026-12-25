import { symlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { z } from 'zod/v4';
import { callEngineOperation } from '../../src/hoi4_agent_tools/core/engine-operation.js';
import { ImpactAnalyzer } from '../../src/hoi4_agent_tools/impact/service.js';
import { MechanicAnalyzer } from '../../src/hoi4_agent_tools/mechanic/service.js';
import { PackageAnalyzer } from '../../src/hoi4_agent_tools/package-check/service.js';
import { ScenarioAnalyzer } from '../../src/hoi4_agent_tools/scenario-suite/service.js';
import { impactInspectRequestSchema } from '../../src/hoi4_agent_tools/schemas/analysis.js';
import {
  mechanicTestRequestSchema,
  packageCheckRequestSchema,
  scenarioTestRequestSchema,
} from '../../src/hoi4_agent_tools/schemas/scenarios.js';
import { PACKAGE_VERSION } from '../../src/hoi4_agent_tools/version.js';
import {
  engineOperations,
  Parity,
  parityFixture,
  type Files,
  type ParityFixture,
} from '../helpers/parity.js';

/**
 * `impact_inspect`, `package_check`, `mechanic_test` and `scenario_test` on both sides.
 *
 * Refusals no fixture can provoke, so they have no case: SCENARIO_CONTINUATION_UNAVAILABLE (a mod
 * workspace always has server state), SCENARIO_TOOL_MUTATION (the schema allows read-only tools
 * only), SCENARIO_CHECKPOINT_UNAVAILABLE and ENGINE_UNAVAILABLE.
 */

const EFFECT = 'parity_gain';
const STALE = '0'.repeat(64);
const scenario = { schemaVersion: '1.0', id: 'parity', state: { treasury: 10, savings: 2 } };
const conservation = {
  id: 'conserved',
  kind: 'conservation',
  paths: [{ key: 'treasury' }, { key: 'savings' }],
};

function effectStep(kind: string, id: string, extra: Record<string, unknown> = {}) {
  return { kind: 'effect', source: { kind, id, ...extra } };
}

function mechanicCase(steps: unknown[], assertions: unknown[] = [conservation]) {
  return { id: 'parity', scenario, steps, assertions };
}

const manifest = (extra: Record<string, unknown> = {}) => ({
  schemaVersion: '1.0',
  id: 'parity_package',
  definitions: [{ kind: 'scripted_effect', id: EFFECT }],
  ...extra,
});

const mechanicSuiteCase = (id: string, expected: string) => ({
  id,
  domain: 'mechanic',
  test: mechanicCase([effectStep('scripted_effect', EFFECT)]),
  assertions: [{ id: 'status', path: ['status'], expected }],
  views: ['summary', 'artifacts', 'diagnostics'],
});

const SUITE = {
  schemaVersion: '1.0',
  id: 'parity_suite',
  cases: [
    mechanicSuiteCase('treasury', 'passed'),
    { id: 'package', domain: 'package', manifest: manifest() },
    {
      id: 'impact',
      domain: 'tool',
      tool: 'hoi4.impact_inspect',
      arguments: { symbols: [{ kind: 'scripted_effect', id: EFFECT }] },
      views: ['summary', 'artifacts', 'diagnostics'],
    },
    {
      id: 'missing_selector',
      domain: 'package',
      manifest: manifest(),
      sourceSelectors: [{ kind: 'scripted_effect', id: 'parity_nothing' }],
    },
    {
      id: 'events',
      domain: 'tool',
      tool: 'hoi4.event_inspect',
      arguments: { mode: 'lint', selector: 'parity' },
    },
  ],
};

const MOD: Files = {
  'common/scripted_effects/parity_effects.txt': [
    'parity_gain = { add_to_variable = { var = treasury value = -5 } add_to_variable = { var = savings value = 5 } }',
    'parity_outer = { parity_gain = yes if = { limit = { check_variable = { savings > 1 } } set_country_flag = parity_paid } }',
    'parity_loop = { parity_loop = yes }',
    'parity_dynamic = { meta_effect = { text = { parity_[?stage] = yes } } }',
    '',
  ].join('\n'),
  'common/ideas/parity.txt': 'ideas = { country = { parity_idea = { } } }\n',
  'common/decisions/parity.txt':
    'parity_category = { parity_decision = { cost = 10 available = { has_idea = parity_idea } complete_effect = { parity_gain = yes } } }\n',
  'common/national_focus/parity.txt':
    'focus_tree = { id = parity_tree focus = { id = parity_focus x = 0 y = 0 completion_reward = { parity_outer = yes } } }\n',
  'events/parity_events.txt':
    'add_namespace = parity\ncountry_event = { id = parity.1 is_triggered_only = yes option = { name = parity.1.a parity_gain = yes } }\n',
  'localisation/english/parity_l_english.yml': '\uFEFFl_english:\n parity_key:0 "Key"\n',
  'tests/parity-suite.json': JSON.stringify(SUITE),
  'tests/not-json.json': '{ "schemaVersion": ',
  'tests/bad-suite.json': JSON.stringify({ schemaVersion: '1.0', id: 'bad', cases: [] }),
};

let fixture: ParityFixture;
let operations: ReadonlySet<string>;

beforeAll(async () => {
  fixture = await parityFixture([{ id: 'parity', files: MOD }]);
  operations = await engineOperations();
}, 120_000);

afterAll(async () => {
  await fixture.dispose();
});

describe('impact and test tools, TypeScript against the engine', () => {
  it('impact_inspect', async () => {
    const parity = new Parity(operations, fixture);
    const analyzer = new ImpactAnalyzer(fixture.engine);
    const run = (name: string, input: Record<string, unknown>, refusal?: string) => {
      const request = impactInspectRequestSchema.parse({ workspaceId: 'parity', ...input });
      return parity.compare(
        'impact_inspect',
        name,
        () => analyzer.inspectOnNode(request),
        () => analyzer.inspect(request),
        refusal,
      );
    };
    const symbols = [{ kind: 'scripted_effect', id: EFFECT }];
    await run('one symbol', { symbols });
    await run('several kinds', {
      symbols: [
        { kind: 'idea', id: 'parity_idea' },
        { kind: 'focus', id: 'parity_focus' },
        { kind: 'event', id: 'parity.1' },
        { kind: 'decision', id: 'parity_decision' },
      ],
    });
    await run('a changed file', {
      changedFiles: ['mod:common/scripted_effects/parity_effects.txt'],
    });
    await run('one node', { symbols, maxNodes: 1 });
    await run('one edge', { symbols, maxEdges: 1 });
    await run('depth one', { symbols, maxDepth: 1 });
    await run('refreshed', { symbols, refresh: true });
    await run('a proposed source', {
      symbols: [{ kind: 'idea', id: 'parity_idea' }],
      proposedSources: [
        {
          relativePath: 'common/decisions/parity.txt',
          content: 'parity_category = { parity_decision = { available = { always = yes } } }',
        },
      ],
    });
    await run('a proposed new file', {
      proposedSources: [
        {
          relativePath: 'common/scripted_effects/parity_new.txt',
          content: 'parity_new = { parity_gain = yes }',
        },
      ],
    });
    await run('with a suite', { symbols, scenarioSuites: ['tests/parity-suite.json'] });
    await run('with a broken suite', { symbols, scenarioSuites: ['tests/not-json.json'] });
    await run('with a missing suite', { symbols, scenarioSuites: ['tests/nothing.json'] });
    await run('stale', { symbols, expectedRevision: STALE }, 'IMPACT_SOURCE_STALE');
    await run(
      'unknown file',
      { changedFiles: ['mod:common/nothing.txt'] },
      'IMPACT_SOURCE_UNKNOWN',
    );
    await run(
      'unknown symbol',
      { symbols: [{ kind: 'scripted_effect', id: 'parity_gian' }] },
      'IMPACT_SYMBOL_NOT_FOUND',
    );
    const outside = path.join(fixture.directory, 'outside-suite.json');
    await writeFile(outside, JSON.stringify(SUITE));
    try {
      await symlink(outside, path.join(fixture.root('parity'), 'tests', 'linked.json'));
      await run(
        'suite outside the mod',
        { symbols, scenarioSuites: ['tests/linked.json'] },
        'IMPACT_SUITE_OUTSIDE_WORKSPACE',
      );
    } catch {
      process.stdout.write('PARITY impact_inspect suite outside the mod skipped, no symlinks\n');
    }
    expect(parity.failures()).toEqual([]);
  });

  it('package_check', async () => {
    const parity = new Parity(operations, fixture);
    const analyzer = new PackageAnalyzer(fixture.engine);
    const run = (name: string, input: Record<string, unknown>, refusal?: string) => {
      const request = packageCheckRequestSchema.parse({ workspaceId: 'parity', ...input });
      return parity.compare(
        'package_check',
        name,
        () => analyzer.checkOnNode(request),
        () => analyzer.check(request),
        refusal,
      );
    };
    await run('definitions', { manifest: manifest() });
    await run('every part', {
      manifest: manifest({
        definitions: [
          { kind: 'scripted_effect', id: EFFECT },
          { kind: 'idea', id: 'parity_nothing' },
        ],
        calls: [
          {
            from: { kind: 'scripted_effect', id: 'parity_outer' },
            to: { kind: 'scripted_effect', id: EFFECT },
          },
          {
            from: { kind: 'scripted_effect', id: EFFECT },
            to: { kind: 'idea', id: 'parity_idea' },
          },
        ],
        registrations: [
          { path: 'common/scripted_effects/parity_effects.txt', token: EFFECT },
          { path: 'common/scripted_effects/parity_effects.txt', token: 'parity_nothing' },
          { path: 'common/nothing.txt', token: EFFECT },
          { path: 'tests/parity-suite.json', token: EFFECT },
        ],
        localisation: ['parity_key', 'parity_nothing'],
        assets: ['localisation/english/parity_l_english.yml', 'gfx/nothing.dds'],
        requiredCases: [
          { suite: 'tests/parity-suite.json', caseId: 'treasury' },
          { suite: 'tests/parity-suite.json', caseId: 'nothing' },
          { suite: 'tests/not-json.json', caseId: 'treasury' },
          { suite: 'tests/nothing.json', caseId: 'treasury' },
        ],
      }),
    });
    await run('refreshed', { manifest: manifest(), refresh: true });
    await run('stale', { manifest: manifest(), expectedRevision: STALE }, 'PACKAGE_SOURCE_STALE');
    expect(parity.failures()).toEqual([]);
  });

  it('mechanic_test', async () => {
    const parity = new Parity(operations, fixture);
    const analyzer = new MechanicAnalyzer(fixture.engine);
    const run = (
      name: string,
      test: unknown,
      refusal?: string,
      extra: Record<string, unknown> = {},
    ) => {
      const request = mechanicTestRequestSchema.parse({ workspaceId: 'parity', test, ...extra });
      return parity.compare(
        'mechanic_test',
        name,
        () => analyzer.testOnNode(request),
        () => analyzer.test(request),
        refusal,
      );
    };
    const effect = effectStep('scripted_effect', EFFECT);
    await run('scripted effect', mechanicCase([effect]));
    await run('decision', mechanicCase([effectStep('decision', 'parity_decision')]));
    await run('focus reward', mechanicCase([effectStep('focus_reward', 'parity_focus')]));
    await run(
      'event option',
      mechanicCase([effectStep('event_option', 'parity.1', { option: 'parity.1.a' })]),
    );
    await run(
      'repeat and days',
      mechanicCase([
        { ...effect, repeat: 3 },
        { kind: 'advance_days', days: 30 },
      ]),
    );
    await run('recursion', mechanicCase([effectStep('scripted_effect', 'parity_loop')]));
    await run('dynamic', mechanicCase([effectStep('scripted_effect', 'parity_dynamic')]));
    await run(
      'every assertion',
      mechanicCase(
        [effect, effect],
        [
          { id: 'equals', kind: 'equals', path: { key: 'treasury' }, expected: 0 },
          { id: 'wrong', kind: 'equals', path: { key: 'treasury' }, expected: 7 },
          { id: 'unknown', kind: 'equals', path: { key: 'nothing' }, expected: 1 },
          conservation,
          {
            id: 'aligned',
            kind: 'array_alignment',
            paths: [{ key: 'treasury' }, { key: 'savings' }],
          },
          { id: 'afford', kind: 'affordability', balance: { key: 'treasury' }, cost: 5 },
          { id: 'paid_once', kind: 'single_payment', balance: { key: 'treasury' }, cost: 5 },
          { id: 'setup', kind: 'repeated_setup', firstStep: 0, secondStep: 1 },
        ],
      ),
    );
    await run('stale', mechanicCase([effect]), 'MECHANIC_SOURCE_STALE', {
      expectedRevision: STALE,
    });
    await run(
      'missing source',
      mechanicCase([effectStep('scripted_effect', 'parity_nothing')]),
      'MECHANIC_SOURCE_MISSING',
    );
    await run(
      'option not named',
      mechanicCase([effectStep('event_option', 'parity.1')]),
      'MECHANIC_OPTION_REQUIRED',
    );
    await run(
      'option missing',
      mechanicCase([effectStep('event_option', 'parity.1', { option: 'parity.1.z' })]),
      'MECHANIC_OPTION_MISSING',
    );
    expect(parity.failures()).toEqual([]);
  });

  it('scenario_test', async () => {
    const parity = new Parity(operations, fixture);
    const analyzer = new ScenarioAnalyzer(fixture.engine);
    // No adapter calls `tool.scenario_test` yet, so the request is built here as it will be.
    const onEngine = async (request: z.infer<typeof scenarioTestRequestSchema>) => {
      const config = fixture.engine.resolver.config();
      const { workspaceId, refresh, ...rest } = request;
      void refresh;
      const { result } = await callEngineOperation({
        op: 'tool.scenario_test',
        body: {
          arguments: rest,
          workspace: {
            ...fixture.engine.resolver.get(workspaceId),
            toolVersion: PACKAGE_VERSION,
            scanLimits: {
              maxFiles: config.scanMaxFiles,
              maxBytes: config.scanMaxBytes,
              maxFileBytes: config.scanMaxFileBytes,
            },
          },
          serverStateRoot: fixture.serverStateRoot,
        },
        result: z.record(z.string(), z.unknown()),
      });
      return result;
    };
    const run = async (name: string, input: Record<string, unknown>, refusal?: string) => {
      const request = scenarioTestRequestSchema.parse({ workspaceId: 'parity', ...input });
      const answer = await parity.compare(
        'scenario_test',
        name,
        () => analyzer.testOnNode(request),
        () => onEngine(request),
        refusal,
      );
      return (answer as { data?: { continuation?: string } } | undefined)?.data?.continuation;
    };
    await run('inline suite', { suite: SUITE });
    await run('suite file', { suitePath: 'tests/parity-suite.json' });
    const token = await run('first page', { suite: SUITE, maxCases: 2 });
    expect(token).toBeDefined();
    await run('second page', { suite: SUITE, maxCases: 8, continuation: token });
    await run(
      'tampered continuation',
      { suite: SUITE, continuation: `${token!.slice(0, -1)}${token!.endsWith('0') ? '1' : '0'}` },
      'SCENARIO_CONTINUATION_INVALID',
    );
    await run(
      'malformed continuation',
      { suite: SUITE, continuation: 'nothing' },
      'SCENARIO_CONTINUATION_INVALID',
    );
    await run(
      'continuation of another suite',
      { suite: { ...SUITE, id: 'other' }, continuation: token },
      'SCENARIO_CONTINUATION_STALE',
    );
    await run('stale', { suite: SUITE, expectedRevision: STALE }, 'SCENARIO_SOURCE_STALE');
    await run('file that is not JSON', { suitePath: 'tests/not-json.json' }, 'INVALID_ARGUMENTS');
    await run('file without cases', { suitePath: 'tests/bad-suite.json' }, 'INVALID_ARGUMENTS');
    await writeFile(
      path.join(fixture.root('parity'), 'tests', 'large.json'),
      Buffer.alloc(8 * 1024 * 1024 + 1, 0x20),
    );
    await run('suite file too large', { suitePath: 'tests/large.json' }, 'SCENARIO_SUITE_LIMIT');
    expect(parity.failures()).toEqual([]);
  });
});
