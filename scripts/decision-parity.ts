import { mkdtemp, readFile, rm, writeFile, mkdir } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { canonicalJson } from '../src/hoi4_agent_tools/core/canonical.js';
import type { ConditionScenario } from '../src/hoi4_agent_tools/core/condition-model.js';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { locateEngineBinary } from '../src/hoi4_agent_tools/core/engine-client.js';
import { sharedResidentEngine } from '../src/hoi4_agent_tools/core/resident-engine.js';
import { buildProposedSourceOverlay } from '../src/hoi4_agent_tools/core/source-overlay.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import {
  compareDecisionScenarios,
  inspectDecisionScenario,
} from '../src/hoi4_agent_tools/decision/comparison.js';
import { inspectDecisionOnEngine } from '../src/hoi4_agent_tools/decision/engine-inspect.js';
import {
  decisionSourceInventory,
  decisionTargetCatalog,
} from '../src/hoi4_agent_tools/decision/source-inventory.js';
import { locateCorpus } from './bench/corpus.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';
import { corpusFileSchema } from './bench/schema.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'decision-parity' });

/**
 * Parity check for the decision analyzer on the Rust engine (packet P7, ADR 0089). On each
 * corpus it compares, by canonical JSON, the TypeScript analysis and the engine's `decision.inspect`
 * answer for the whole inventory, for sampled decisions under two scenarios, and for a comparison
 * of sampled decisions against a proposed overlay that appends a comment to the decision's file.
 * It reports the full number of differing records.
 *
 *   HOI4_ENGINE=<own build> npx tsx scripts/decision-parity.ts [--config FILE] [--corpus vanilla,zin]
 *     [--out FILE] [--samples N]
 *
 * Exit status 1 when anything differs, 2 when the engine lacks `decision.inspect`.
 */

const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    out: { type: 'string' },
    samples: { type: 'string', default: '40' },
  },
});

function defaultConfigPath(): string {
  const appData = process.env.APPDATA ?? path.join(os.homedir(), 'AppData', 'Roaming');
  return process.platform === 'win32'
    ? path.join(appData, 'hoi4-agent-tools', 'config.json')
    : path.join(os.homedir(), '.config', 'hoi4-agent-tools', 'config.json');
}

const serverConfig = JSON.parse(await readFile(values.config ?? defaultConfigPath(), 'utf8')) as {
  gameRoot?: string;
  modRoots?: string[];
};
if (serverConfig.modRoots?.[0] !== undefined && process.env.HOI4_MOD_ROOT === undefined)
  process.env.HOI4_MOD_ROOT = serverConfig.modRoots[0];
if (serverConfig.gameRoot !== undefined && process.env.HOI4_GAME_ROOT === undefined)
  process.env.HOI4_GAME_ROOT = serverConfig.gameRoot;
const located = locateEngineBinary();
if (!('path' in located)) {
  process.stderr.write(`${located.message}\n`);
  process.exit(2);
}
const hello = await sharedResidentEngine().request('hello', {}, undefined, {});
const ops =
  hello.ok && Array.isArray((hello.response.result as { ops?: unknown }).ops)
    ? (hello.response.result as { ops: string[] }).ops
    : [];
if (!ops.includes('decision.inspect')) {
  process.stderr.write(
    `The engine at ${located.path} does not list decision.inspect; build this branch's own engine.\n`,
  );
  process.exit(2);
}

const sampleCount = Number(values.samples);
const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile(path.join('bench', 'corpus.json'), 'utf8')))
  .corpora.filter(({ kind }) => kind !== 'synthetic')
  .filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

interface Tally {
  compared: number;
  differing: number;
  examples: unknown[];
}

const newTally = (): Tally => ({ compared: 0, differing: 0, examples: [] });

function record(tally: Tally, label: string, expected: unknown, actual: unknown): void {
  tally.compared += 1;
  // A JSON round trip drops `undefined` fields, which the wire cannot carry.
  const plain = (value: unknown): unknown => JSON.parse(JSON.stringify(value ?? null));
  if (canonicalJson(plain(expected)) === canonicalJson(plain(actual))) return;
  tally.differing += 1;
  if (tally.examples.length < 3)
    tally.examples.push({ label, typescript: expected, engine: actual });
}

/** The inventory analysis of the old service. */
function inventoryAnalysis(inventory: ReturnType<typeof decisionSourceInventory>) {
  return {
    decisions: inventory.decisions.map((source) => ({
      id: source.id,
      category: source.category,
      kind: source.kind,
      path: source.path,
      rootKind: source.rootKind,
      loadOrder: source.loadOrder,
      ...(source.location === undefined ? {} : { location: source.location }),
      targeting: decisionTargetCatalog(source),
      fields: Object.fromEntries(
        Object.entries(source.fields)
          .filter(([, occurrences]) => occurrences.length > 0)
          .map(([field, occurrences]) => [field, occurrences.length]),
      ),
    })),
    categories: inventory.categories.map(
      ({ id, path: categoryPath, rootKind, loadOrder, location }) => ({
        id,
        path: categoryPath,
        rootKind,
        loadOrder,
        ...(location === undefined ? {} : { location }),
      }),
    ),
    overrides: inventory.overrides,
    unresolvedDefinitions: inventory.unresolvedDefinitions,
  };
}

const scenarios: ConditionScenario[] = [
  { id: 'empty', state: {} },
  {
    id: 'flags',
    state: { 'variable:parity': 1, treasury: 100 },
    flags: ['parity_flag'],
    closedFlags: false,
  },
];

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-decision-parity-'));
const report: Record<string, unknown> = {};
let differs = false;
try {
  for (const corpus of corpora) {
    const found = await locateCorpus(corpus);
    if (found.root === undefined) {
      process.stderr.write(`${corpus.id}: ${found.unavailable ?? 'not found'}\n`);
      report[corpus.id] = { unavailable: found.unavailable };
      continue;
    }
    let root = found.root;
    const gameRoot = corpus.kind === 'game' ? found.root : serverConfig.gameRoot;
    if (corpus.kind === 'game') {
      root = path.join(temporary, 'vanilla-mod');
      await mkdir(root, { recursive: true });
      await writeFile(path.join(root, 'descriptor.mod'), 'name="Parity vanilla"\n');
    }
    const resolver = await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(temporary, 'state', corpus.id),
        workspaces: [
          {
            id: 'parity',
            name: corpus.name,
            root,
            ...(gameRoot === undefined ? {} : { gameRoot }),
          },
        ],
      }),
    );
    const engine = new CoreEngine(resolver);
    const workspace = resolver.get('parity');
    const before = await engine.scan('parity', {});
    const tallies = { inventory: newTally(), inspect: newTally(), compare: newTally() };
    // Time per step and side (milliseconds), so a slow step shows where the time goes.
    const phases: Record<string, { typescriptMs: number; engineMs: number }> = {
      inventory: { typescriptMs: 0, engineMs: 0 },
      inspect: { typescriptMs: 0, engineMs: 0 },
      compare: { typescriptMs: 0, engineMs: 0 },
    };
    const started = performance.now();
    const inventory = decisionSourceInventory(before);
    const typescriptInventoryMs = Math.round(performance.now() - started);
    phases.inventory!.typescriptMs = typescriptInventoryMs;
    const engineStarted = performance.now();
    const inventoryAnswer = await inspectDecisionOnEngine({
      mode: 'inventory',
      id: undefined,
      scenarios: [],
      baseline: before,
      overlay: undefined,
      expectedRevision: undefined,
      signal: undefined,
    });
    const engineInventoryMs = Math.round(performance.now() - engineStarted);
    phases.inventory!.engineMs = engineInventoryMs;
    record(tallies.inventory, 'inventory', inventoryAnalysis(inventory), inventoryAnswer.analysis);
    record(
      tallies.inventory,
      'counts',
      {
        decisions: inventory.decisions.length,
        categories: inventory.categories.length,
        overrides: inventory.overrides.length,
        unresolvedDefinitions: inventory.unresolvedDefinitions.length,
        complete: inventory.complete,
      },
      {
        decisions: inventoryAnswer.decisions,
        categories: inventoryAnswer.categories,
        overrides: inventoryAnswer.overrides,
        unresolvedDefinitions: inventoryAnswer.unresolvedDefinitions,
        complete: inventoryAnswer.sourceComplete,
      },
    );
    const ids = inventory.decisions.map(({ id }) => id);
    const step = Math.max(1, Math.floor(ids.length / Math.max(1, sampleCount)));
    const sampled = ids.filter((_, index) => index % step === 0).slice(0, sampleCount);
    for (const id of sampled) {
      const tsInspectStarted = performance.now();
      const expected = scenarios.map((scenario) => ({
        scenarioId: scenario.id,
        inspection: inspectDecisionScenario(before, id, scenario),
      }));
      phases.inspect!.typescriptMs += Math.round(performance.now() - tsInspectStarted);
      const engineInspectStarted = performance.now();
      const actual = await inspectDecisionOnEngine({
        mode: 'inspect',
        id,
        scenarios,
        baseline: before,
        overlay: undefined,
        expectedRevision: undefined,
        signal: undefined,
      });
      phases.inspect!.engineMs += Math.round(performance.now() - engineInspectStarted);
      record(tallies.inspect, id, expected, actual.analysis);
    }
    for (const id of sampled.slice(0, 6)) {
      const source = inventory.decisions.find((entry) => entry.id === id)!;
      const file = before.files.find(({ displayPath }) => displayPath === source.path);
      if (file?.rootKind !== 'mod') continue;
      const original = (await readFile(file.absolutePath)).toString('utf8');
      const overlay = buildProposedSourceOverlay(before, workspace, [
        { relativePath: file.relativePath, content: `${original}\n# parity\n` },
      ]);
      const tsCompareStarted = performance.now();
      const expected = compareDecisionScenarios(before, overlay.snapshot, id, scenarios);
      phases.compare!.typescriptMs += Math.round(performance.now() - tsCompareStarted);
      const engineCompareStarted = performance.now();
      const actual = await inspectDecisionOnEngine({
        mode: 'compare',
        id,
        scenarios,
        baseline: before,
        overlay,
        expectedRevision: undefined,
        signal: undefined,
      });
      phases.compare!.engineMs += Math.round(performance.now() - engineCompareStarted);
      record(tallies.compare, id, expected, actual.analysis);
    }
    const corpusDiffers = Object.values(tallies).some(({ differing }) => differing > 0);
    differs ||= corpusDiffers;
    report[corpus.id] = {
      decisions: inventory.decisions.length,
      typescriptInventoryMs,
      engineInventoryMs,
      typescriptMs: Object.values(phases).reduce((sum, { typescriptMs }) => sum + typescriptMs, 0),
      engineMs: Object.values(phases).reduce((sum, { engineMs }) => sum + engineMs, 0),
      phases,
      sections: tallies,
      differs: corpusDiffers,
    };
    process.stderr.write(`${corpus.id}: ${corpusDiffers ? 'DIFFERS' : 'identical'}\n`);
  }
} finally {
  await rm(temporary, { recursive: true, force: true });
}
const text = `${JSON.stringify(report, null, 2)}\n`;
if (values.out === undefined) process.stdout.write(text);
else await writeFile(values.out, text);
process.exit(differs ? 1 : 0);
