import { createHash } from 'node:crypto';
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import sharp from 'sharp';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { errorResult } from '../../src/hoi4_agent_tools/core/operation-result.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { probabilityAdapters } from '../../src/hoi4_agent_tools/probability/adapters.js';
import {
  analyzeProbabilities,
  inspectProbabilities,
  normalizeProbabilityAnalyzeRequest,
  normalizeProbabilityInspectRequest,
} from '../../src/hoi4_agent_tools/probability/operations.js';
import { callProbabilityTool } from '../../src/hoi4_agent_tools/probability/tool-operation.js';
import { comparable, differences, engineNotBuilt, ParityReport, timed } from '../helpers/parity.js';
import { ProbabilityAnalyzer } from '../helpers/typescript-probability-service.js';

/**
 * The probability tools of the engine against the TypeScript service they replace: the same
 * arguments on the synthetic fixture, the whole operation result and every published artifact.
 * Pictures are compared by their decoded pixels. Every case runs, and the test fails at the end.
 */

type Arguments = Record<string, unknown>;
type Kind = 'inspect' | 'analyze';
type SideName = 'typescript' | 'engine';

interface Case {
  name: string;
  kind: Kind;
  /** A function gets the earlier answers of the same side, for calls that name an analysis. */
  args: Arguments | ((earlier: ReadonlyMap<string, Answer>) => Arguments);
  before?: () => Promise<void>;
}

interface Answer {
  result: Record<string, unknown>;
  artifacts: unknown[];
}

const WORKSPACE = 'probability-parity';
const FILES = {
  focus: 'common/national_focus/synthetic_probability_focuses.txt',
  decision: 'common/decisions/synthetic_probability_decisions.txt',
  technology: 'common/technologies/synthetic_probability_technologies.txt',
  doctrine: 'common/doctrines/subdoctrines/synthetic_probability_doctrines.txt',
  events: 'events/synthetic_probability_events.txt',
  strategy: 'common/ai_strategy/synthetic_probability_strategy.txt',
  mtth: 'common/mtth/synthetic_probability_mtth.txt',
} as const;
const FROZEN = 'docs/evidence/decisions-before.txt';

let temporary = '';
let engine: CoreEngine;
let analyzer: ProbabilityAnalyzer;
let modRoot = '';

beforeAll(async () => {
  temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-probability-parity-'));
  modRoot = path.join(temporary, 'mod');
  const runtime = path.join(temporary, 'runtime');
  await cp(path.resolve('fixtures/probability/workspace'), modRoot, { recursive: true });
  await mkdir(runtime, { recursive: true });
  await mkdir(path.join(modRoot, path.dirname(FROZEN)), { recursive: true });
  await writeFile(path.join(modRoot, FROZEN), await readFile(path.join(modRoot, FILES.decision)));
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(temporary, 'state'),
      storageRoots: [runtime],
      workspaces: [
        {
          id: WORKSPACE,
          name: 'Probability parity fixture',
          root: modRoot,
          artifactRoot: path.join(runtime, 'artifacts'),
          cacheRoot: path.join(runtime, 'cache'),
        },
      ],
    }),
  );
  engine = new CoreEngine(resolver);
  analyzer = new ProbabilityAnalyzer(engine);
});

afterAll(async () => {
  await rm(temporary, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
});

async function artifactContent(uri: string, mimeType: string): Promise<unknown> {
  const { bytes } = await engine.artifacts.readLogical(
    engine.resolver.get(WORKSPACE),
    uri,
    { mimeType, maxBytes: 134_217_728, maxChunks: 2_048 },
    undefined,
  );
  if (mimeType === 'image/png') {
    const { data, info } = await sharp(bytes).raw().toBuffer({ resolveWithObject: true });
    return {
      width: info.width,
      height: info.height,
      channels: info.channels,
      pixels: createHash('sha256').update(data).digest('hex'),
    };
  }
  const text = bytes.toString('utf8');
  if (mimeType === 'application/json') return JSON.parse(text) as unknown;
  return text.split('\n');
}

async function answer(result: Record<string, unknown>): Promise<Answer> {
  const links = (result.artifacts ?? []) as Array<{ uri: string; name: string; mimeType: string }>;
  const artifacts: unknown[] = [];
  for (const { uri, name, mimeType } of links) {
    let content: unknown;
    try {
      content = await artifactContent(uri, mimeType);
    } catch (error) {
      content = { unreadable: error instanceof Error ? error.message : String(error) };
    }
    artifacts.push({ name, mimeType, content });
  }
  // The address of an artifact follows from its bytes, which are compared below; an encoded
  // picture may differ in size while its pixels do not.
  const listed = links.map((link) => {
    const { uri: _uri, ...rest } = link as Record<string, unknown>;
    if (rest.mimeType === 'image/png') delete rest.size;
    return rest;
  });
  return { result: { ...result, artifacts: listed }, artifacts };
}

async function call(side: SideName, kind: Kind, args: Arguments): Promise<Record<string, unknown>> {
  try {
    if (side === 'engine')
      return (await callProbabilityTool(
        `hoi4.probability_${kind}`,
        args,
        engine.resolver.get(WORKSPACE),
      )) as unknown as Record<string, unknown>;
    const context = { workspaceId: WORKSPACE };
    const service = analyzer as unknown as Parameters<typeof inspectProbabilities>[0];
    const result =
      kind === 'inspect'
        ? await inspectProbabilities(service, normalizeProbabilityInspectRequest(args), context)
        : await analyzeProbabilities(service, normalizeProbabilityAnalyzeRequest(args), context);
    return result as unknown as Record<string, unknown>;
  } catch (error) {
    return errorResult(error, WORKSPACE).structuredContent as unknown as Record<string, unknown>;
  }
}

const scenarioSet = (id: string, scenarios: unknown[]) => ({ schemaVersion: '1.0', id, scenarios });
const state = (pressure: number, war: boolean) => ({
  has_war: war,
  is_major: !war,
  'variable.pressure': pressure,
  'focus.external_factors_complete': true,
  'technology.external_factors_complete': true,
  'research_weight_factor.all': 25,
});
const BASE = scenarioSet('two-states', [
  { id: 'peace', actor: 'S00', prevalence: 0.25, state: state(10, false) },
  {
    id: 'war',
    actor: 'S00',
    prevalence: 0.75,
    state: state(90, true),
    flags: ['synthetic_active', 'mission_enabled', 'disabled_option'],
  },
]);
const UNCERTAIN = scenarioSet('uncertain', [
  {
    id: 'uncertain',
    actor: 'S00',
    state: state(50, false),
    flags: ['synthetic_active'],
    uncertainInputs: [
      {
        path: 'variable.pressure',
        distribution: { kind: 'triangular', min: 10, mode: 50, max: 95 },
      },
      {
        path: 'has_war',
        distribution: { kind: 'categorical', values: [true, false], probabilities: [0.35, 0.65] },
      },
    ],
    schedule: [
      { atDay: 60, set: { 'variable.pressure': 60 } },
      { atDay: 120, set: { has_war: true }, addFlags: ['mission_enabled'] },
    ],
  },
]);
const RANGED = scenarioSet('ranged', [
  {
    id: 'ranged',
    actor: 'S00',
    state: state(50, false),
    uncertainInputs: [
      { path: 'variable.pressure', range: { min: 0, max: 100 } },
      { path: 'has_war', alternatives: [true, false] },
    ],
  },
]);

const SOURCES: Array<{ adapter: string; source: Arguments; candidatePool?: string[] }> = [
  {
    adapter: 'event_mean_time_to_happen',
    source: { path: FILES.events, identifier: 'synthetic_mtth.1' },
  },
  {
    adapter: 'event_option_ai_chance',
    source: { path: FILES.events, identifier: 'synthetic_options.1' },
  },
  {
    adapter: 'decision_ai_will_do',
    source: { path: FILES.decision },
    candidatePool: ['synthetic_decision_00_choice', 'synthetic_decision_01_choice'],
  },
  {
    adapter: 'mission_ai_will_do',
    source: { path: FILES.decision },
    candidatePool: ['synthetic_decision_00_mission', 'synthetic_decision_01_mission'],
  },
  {
    adapter: 'national_focus_ai_will_do',
    source: { path: FILES.focus },
    candidatePool: ['synthetic_focus_00_a', 'synthetic_focus_00_b', 'synthetic_focus_00_c'],
  },
  {
    adapter: 'technology_ai_will_do',
    source: { path: FILES.technology },
    candidatePool: ['synthetic_tech_00_0', 'synthetic_tech_00_1'],
  },
  {
    adapter: 'doctrine_ai_will_do',
    source: { path: FILES.doctrine },
    candidatePool: ['synthetic_doctrine_0', 'synthetic_doctrine_1'],
  },
  { adapter: 'direct_random', source: { path: FILES.events } },
  { adapter: 'random_list', source: { path: FILES.events } },
  { adapter: 'ai_strategy_factor', source: { path: FILES.strategy } },
];

async function cases(): Promise<Case[]> {
  const manifest = JSON.parse(
    await readFile(path.resolve('fixtures/probability/custom-pool.json'), 'utf8'),
  ) as Arguments;
  const fixtureScenarios = (
    JSON.parse(await readFile(path.resolve('fixtures/probability/scenarios.json'), 'utf8')) as {
      scenarios: unknown[];
    }
  ).scenarios;
  const frozen = await readFile(path.join(modRoot, FROZEN));
  const list: Case[] = [];
  const add = (name: string, kind: Kind, args: Case['args'], before?: Case['before']) => {
    list.push({ name, kind, args, ...(before === undefined ? {} : { before }) });
  };
  const inspect = (name: string, args: Arguments) =>
    add(name, 'inspect', { workspaceId: WORKSPACE, ...args });
  const analyze = (name: string, args: Arguments) =>
    add(name, 'analyze', { workspaceId: WORKSPACE, ...args });

  inspect('adapters', {});
  for (const { adapter, source, candidatePool } of SOURCES) {
    const pool = candidatePool === undefined ? {} : { candidatePool };
    inspect(`${adapter}-inventory`, { adapter, source, ...pool, evaluate: false });
    inspect(`${adapter}-default`, { adapter, source, ...pool });
    inspect(`${adapter}-scenarios`, { adapter, source, ...pool, scenarioSet: BASE });
  }
  for (const adapter of probabilityAdapters())
    inspect(`${adapter.id}-wrong-file`, { adapter: adapter.id, source: { path: FILES.mtth } });
  inspect('identifier-only', { source: { identifier: 'synthetic_options.1' } });
  inspect('identifier-unknown', { source: { identifier: 'no_such_thing' } });
  inspect('pool-only', { candidatePool: ['synthetic_decision_00_choice'] });
  inspect('pool-unknown', {
    source: { path: FILES.decision },
    adapter: 'decision_ai_will_do',
    candidatePool: ['synthetic_decision_00_choice', 'no_such_thing'],
  });
  inspect('path-without-adapter', { source: { path: FILES.decision } });
  inspect('source-line', {
    adapter: 'event_option_ai_chance',
    source: { path: FILES.events, line: 8 },
  });
  inspect('inline-random', { source: { inlineClausewitz: 'random = { chance = 50 }' } });
  inspect('inline-non-finite', {
    adapter: 'direct_random',
    source: { inlineClausewitz: 'random = { chance = 1e309 }' },
  });
  inspect('virtual-patch', {
    adapter: 'decision_ai_will_do',
    source: {
      path: FILES.decision,
      virtualPatch: 'policy = { patched = { ai_will_do = { base = 7 } } }',
    },
  });
  inspect('manifest-inventory', { customPoolManifest: manifest, evaluate: false });
  inspect('manifest-evaluate', { customPoolManifest: manifest, scenarioSet: BASE });
  inspect('refresh', {
    source: { path: FILES.focus, identifier: 'synthetic_focus_00_a' },
    refresh: true,
  });
  inspect('all-options', {
    adapter: 'national_focus_ai_will_do',
    source: { path: FILES.focus },
    candidatePool: ['synthetic_focus_00_a', 'synthetic_focus_00_b'],
    scenarioSet: BASE,
    horizonDays: 180,
    metrics: ['conditional_probability', 'raw_value', 'cumulative_chance', 'effective_mtth_days'],
    acceptanceBands: [
      { id: 'met', candidateId: 'synthetic_focus_00_a', metric: 'raw_value', min: 0 },
      {
        id: 'missed',
        candidateId: 'synthetic_focus_00_b',
        scenarioId: 'peace',
        metric: 'conditional_probability',
        min: 0.999,
      },
      { id: 'open', candidateId: 'no_such_thing', metric: 'raw_value', max: 1 },
    ],
    diagnosticThresholds: {
      dominantProbability: 0.5,
      dominantScenarioPrevalence: 0.5,
      starvedProbability: 0.4,
      negligibleCumulativeChance: 0.5,
      extremeGrowthRatio: 1.5,
      thresholdCliffDelta: 0.1,
      rareOutcomeMinimumObservations: 3,
    },
    outputs: ['json', 'ranking', 'matrix', 'waterfall', 'unresolved'],
  });
  inspect('many-fixture-scenarios', {
    adapter: 'national_focus_ai_will_do',
    source: { path: FILES.focus },
    candidatePool: ['synthetic_focus_00_a', 'synthetic_focus_00_b', 'synthetic_focus_00_c'],
    scenarioSet: scenarioSet('fixture', fixtureScenarios),
  });
  inspect('scope-pools', {
    adapter: 'direct_random',
    source: { inlineClausewitz: 'random = { chance = FROM.chance }' },
    scenarioSet: scenarioSet('pools', [
      {
        id: 'bound',
        state: {},
        scopePools: [
          {
            id: 'uniform',
            bindAs: 'FROM',
            selection: 'uniform',
            complete: true,
            filter: { inlineClausewitz: 'FROM = { is_ai = yes }' },
            candidates: [
              { id: 'AAA', actor: 'AAA', state: { is_ai: true, 'variable.chance': 20 } },
              { id: 'BBB', actor: 'BBB', state: { is_ai: false, 'variable.chance': 40 } },
            ],
          },
          {
            id: 'weighted',
            bindAs: 'FROM',
            selection: 'proportional_categorical',
            candidates: [
              { id: 'AAA', state: { 'variable.chance': 20 }, weight: 'FROM.chance' },
              { id: 'CCC', state: { 'variable.chance': 60 }, weight: 'FROM.chance' },
            ],
          },
          {
            id: 'scripted',
            filter: { scriptedTrigger: 'has_synthetic_helper' },
            candidates: [{ id: 'AAA', state: { has_war: true } }],
          },
        ],
      },
    ]),
  });

  const focus = {
    adapter: 'national_focus_ai_will_do',
    source: { path: FILES.focus },
    candidatePool: ['synthetic_focus_00_a', 'synthetic_focus_00_b'],
  };
  analyze('sweep-default', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: RANGED,
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('sweep-pairwise', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: RANGED,
    sweep: {
      paths: ['variable.pressure', 'has_war'],
      steps: 5,
      pairwise: true,
      findRankReversals: false,
    },
    outputs: ['json', 'sensitivity', 'threshold', 'matrix'],
  });
  analyze('sweep-undeclared-input', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: BASE,
    sweep: { paths: ['variable.pressure'], steps: 3 },
  });
  for (const samplingMethod of ['latin_hypercube', 'pseudo_random'])
    analyze(`simulate-${samplingMethod}`, {
      analysis: 'simulate',
      ...focus,
      scenarioSet: UNCERTAIN,
      samples: 500,
      seed: -7,
      confidenceLevel: 0.9,
      samplingMethod,
      outputs: ['json', 'ranking', 'timing', 'sensitivity'],
    });
  analyze('simulate-mtth', {
    analysis: 'simulate',
    adapter: 'event_mean_time_to_happen',
    source: { path: FILES.events, identifier: 'synthetic_mtth.1' },
    scenarioSet: UNCERTAIN,
    samples: 200,
    horizonDays: 90,
    metrics: ['effective_mtth_days', 'cumulative_chance'],
    outputs: ['json', 'timing'],
  });
  analyze('sequence', {
    analysis: 'sequence',
    customPoolManifest: manifest,
    scenarioSet: BASE,
    horizonDays: 730,
    outputs: ['json', 'sequence', 'matrix'],
  });
  analyze('sequence-bounded', {
    analysis: 'sequence',
    customPoolManifest: manifest,
    scenarioSet: BASE,
    horizonDays: 3_650,
    maxSteps: 12,
    samples: 300,
    seed: 11,
    confidenceLevel: 0.99,
    acceptanceBands: [
      { id: 'major', candidateId: 'major_crisis', metric: 'conditional_probability', min: 0.1 },
    ],
    diagnosticThresholds: { starvedProbability: 0.5 },
  });
  analyze('compare-sources', {
    analysis: 'compare',
    adapter: 'decision_ai_will_do',
    before: { inlineClausewitz: 'policy = { action = { ai_will_do = { base = 4 } } }' },
    after: { inlineClausewitz: 'policy = { action = { ai_will_do = { base = 9 } } }' },
    candidatePool: ['action'],
    scenarioSet: BASE,
    outputs: ['json', 'comparison'],
  });
  analyze('compare-snapshot', {
    analysis: 'compare',
    adapter: 'decision_ai_will_do',
    before: { path: FILES.decision, snapshotPath: FROZEN, expectedSourceHash: sha256Bytes(frozen) },
    after: { path: FILES.decision },
    candidatePool: ['synthetic_decision_00_choice'],
    scenarioSet: BASE,
  });
  analyze('compare-manifests', {
    analysis: 'compare',
    beforeManifest: manifest,
    afterManifest: {
      ...manifest,
      state: { minor_events_since_major: 0, major_gain: 900, timer_compression: 0 },
    },
    scenarioSet: BASE,
    horizonDays: 365,
    outputs: ['comparison'],
  });

  const retained = (earlier: ReadonlyMap<string, Answer>): string =>
    (earlier.get('sweep-default')?.result.data as { analysisId?: string } | undefined)
      ?.analysisId ?? 'missing';
  add('render', 'analyze', (earlier) => ({
    workspaceId: WORKSPACE,
    analysis: 'render',
    analysisId: retained(earlier),
    outputs: ['json', 'ranking', 'matrix', 'sensitivity', 'threshold', 'unresolved'],
    includeHtml: true,
  }));
  add('render-filtered', 'analyze', (earlier) => ({
    workspaceId: WORKSPACE,
    analysis: 'render',
    analysisId: retained(earlier),
    outputs: ['ranking', 'waterfall'],
    filter: {
      scenarioIds: ['ranged'],
      candidateIds: ['synthetic_focus_00_a'],
      diagnosticSeverities: ['warning', 'error'],
      metrics: ['raw_value'],
      offset: 0,
      limit: 1,
    },
  }));

  // One refused call for each refusal code a caller can reach.
  add('refused-scenario-stale', 'analyze', (earlier) => ({
    workspaceId: WORKSPACE,
    analysis: 'render',
    analysisId: retained(earlier),
    expectedScenarioHash: '0'.repeat(64),
    outputs: ['ranking'],
  }));
  analyze('refused-not-cached', {
    analysis: 'render',
    analysisId: 'probability-000000000000000000000000',
    outputs: ['ranking'],
  });
  analyze('refused-surface-empty', {
    analysis: 'sweep',
    adapter: 'national_focus_ai_will_do',
    source: { path: FILES.mtth },
    scenarioSet: BASE,
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('refused-identifier', {
    analysis: 'sweep',
    ...focus,
    candidatePool: [],
    source: { identifier: 'no_such_thing' },
    scenarioSet: BASE,
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('refused-adapter-ambiguous', {
    analysis: 'simulate',
    source: { path: FILES.events },
    scenarioSet: BASE,
    samples: 100,
  });
  analyze('refused-scenario-workspace', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: { ...RANGED, workspaceId: 'another' },
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('refused-source-not-found', {
    analysis: 'sweep',
    ...focus,
    source: { path: 'common/national_focus/no_such_file.txt' },
    scenarioSet: RANGED,
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('refused-source-stale', {
    analysis: 'sweep',
    ...focus,
    source: { path: FILES.focus, expectedSourceHash: '0'.repeat(64) },
    scenarioSet: RANGED,
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('refused-snapshot-missing', {
    analysis: 'compare',
    before: {
      path: FILES.decision,
      snapshotPath: 'docs/evidence/none.txt',
      expectedSourceHash: '0'.repeat(64),
    },
    after: { path: FILES.decision },
    scenarioSet: BASE,
  });
  analyze('refused-snapshot-stale', {
    analysis: 'compare',
    before: { path: FILES.decision, snapshotPath: FROZEN, expectedSourceHash: '0'.repeat(64) },
    after: { path: FILES.decision },
    scenarioSet: BASE,
  });
  analyze('refused-snapshot-contract', {
    analysis: 'compare',
    before: { snapshotPath: FROZEN },
    after: { path: FILES.decision },
    scenarioSet: BASE,
  });
  analyze('refused-sweep-range', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: scenarioSet('none', [{ id: 'none', state: {} }]),
    sweep: { paths: ['variable.undeclared'] },
  });
  analyze('refused-sweep-limit', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: RANGED,
    sweep: { paths: ['variable.pressure', 'variable.other'], steps: 10_000, pairwise: true },
  });
  analyze('refused-candidate-duplicate', {
    analysis: 'sequence',
    customPoolManifest: {
      ...manifest,
      candidates: [
        { id: 'twice', weight: 1 },
        { id: 'twice', weight: 2 },
      ],
    },
    scenarioSet: BASE,
    horizonDays: 30,
  });
  analyze('refused-initial-value', {
    analysis: 'sequence',
    customPoolManifest: { ...manifest, candidates: [{ id: 'bad', weight: 'state.missing' }] },
    scenarioSet: BASE,
    horizonDays: 30,
  });
  inspect('refused-both-inputs', {
    source: { path: FILES.focus },
    customPoolManifest: manifest,
  });
  inspect('refused-manifest-adapter', {
    adapter: 'direct_random',
    customPoolManifest: manifest,
  });
  inspect('refused-adapter-alone', { adapter: 'direct_random' });
  inspect('refused-unknown-field', { sourcePath: FILES.focus });
  inspect('refused-source-path', { source: { path: '../outside.txt' } });
  inspect('refused-band', {
    source: { path: FILES.focus },
    acceptanceBands: [{ id: 'x', candidateId: 'y', metric: 'raw_value' }],
  });
  analyze('refused-compare-mixed', {
    analysis: 'compare',
    before: { path: FILES.decision },
    afterManifest: manifest,
    scenarioSet: BASE,
  });
  analyze('refused-sweep-without-scenarios', {
    analysis: 'sweep',
    source: { path: FILES.focus },
    sweep: { paths: ['variable.pressure'] },
  });
  analyze('refused-analysis-field', {
    analysis: 'sweep',
    ...focus,
    scenarioSet: RANGED,
    sweep: { paths: ['variable.pressure'] },
    samples: 100,
  });

  // Last, because it changes the source the retained analysis read.
  add(
    'render-after-source-change',
    'analyze',
    (earlier) => ({
      workspaceId: WORKSPACE,
      analysis: 'render',
      analysisId: retained(earlier),
      outputs: ['ranking'],
    }),
    async () => {
      const file = path.join(modRoot, FILES.focus);
      await writeFile(file, `${await readFile(file, 'utf8')}\n# changed\n`);
      engine.invalidate(WORKSPACE);
    },
  );
  return list;
}

describe('probability tools against the TypeScript service', () => {
  it('answers every case the same', async () => {
    const notBuilt = await engineNotBuilt(['tool.probability_inspect', 'tool.probability_analyze']);
    if (notBuilt !== undefined) process.stdout.write(`PARITY probability ${notBuilt}\n`);
    expect(notBuilt).toBeUndefined();

    const report = new ParityReport();
    const earlier = {
      typescript: new Map<string, Answer>(),
      engine: new Map<string, Answer>(),
    };
    for (const item of await cases()) {
      // Before the first side, so that both sides see the change.
      await item.before?.();
      const answers: Partial<Record<SideName, Answer>> = {};
      const times = { typescriptMs: 0, engineMs: 0 };
      for (const side of ['typescript', 'engine'] as const) {
        const args = typeof item.args === 'function' ? item.args(earlier[side]) : item.args;
        const { value, ms } = await timed(() => call(side, item.kind, args));
        times[`${side}Ms`] = ms;
        const full = await answer(value);
        answers[side] = full;
        earlier[side].set(item.name, full);
      }
      const tool = `hoi4.probability_${item.kind}`;
      report.record(
        tool,
        item.name,
        differences(
          comparable(answers.typescript, [temporary]),
          comparable(answers.engine, [temporary]),
        ),
        times,
      );
      process.stdout.write(
        `CODE ${tool} ${item.name} ${String(answers.typescript?.result.code)}\n`,
      );
    }
    expect(report.failed).toEqual([]);
  }, 3_600_000);
});
