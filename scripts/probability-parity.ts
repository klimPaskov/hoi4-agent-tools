import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { canonicalJson } from '../src/hoi4_agent_tools/core/canonical.js';
import { ClausewitzEvaluationDefinitions } from '../src/hoi4_agent_tools/core/clausewitz-evaluation.js';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { probabilityDomainScanPatterns } from '../src/hoi4_agent_tools/core/domain-scan-patterns.js';
import { CoreEngine, type ScanSnapshot } from '../src/hoi4_agent_tools/core/engine.js';
import { locateEngineBinary } from '../src/hoi4_agent_tools/core/engine-client.js';
import { sharedResidentEngine } from '../src/hoi4_agent_tools/core/resident-engine.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import { probabilityAdapters } from '../src/hoi4_agent_tools/probability/adapters.js';
import {
  evaluateExactCandidates,
  evaluateSurfaceScenarios,
} from '../src/hoi4_agent_tools/probability/evaluation.js';
import {
  evaluateOnEngine,
  inventoryOnEngine,
  simulateOnEngine,
  surfaceOnEngine,
  sweepOnEngine,
} from '../src/hoi4_agent_tools/probability/engine-analysis.js';
import type {
  ProbabilityAdapterId,
  ProbabilityScenario,
  ProbabilityUnresolved,
  ScenarioAnalysis,
} from '../src/hoi4_agent_tools/probability/model.js';
import { simulateSurface } from '../src/hoi4_agent_tools/probability/simulation.js';
import {
  discoverWeightedSurface,
  inventoryWeightedSurfaces,
} from '../src/hoi4_agent_tools/probability/source-analysis.js';
import { sweepSurface } from '../src/hoi4_agent_tools/probability/sweep.js';
import { locateCorpus } from './bench/corpus.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';
import { corpusFileSchema } from './bench/schema.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'probability-parity' });

/**
 * Parity check for the probability analyzer on the Rust engine (packet P7, ADR 0089). On each
 * corpus it runs the TypeScript analyzer and the engine on the same scan and compares, record by
 * record (canonical JSON): the adapter inventory, the weighted surface of each adapter over the
 * whole domain scan, the evaluation of two scenarios over every candidate, and, for a few
 * sampled sources per adapter, a seeded simulation and a sweep. It reports the full number of
 * differing records, never the length of a capped sample.
 *
 *   HOI4_ENGINE=<own build> npx tsx scripts/probability-parity.ts [--config FILE] [--corpus vanilla,zin]
 *     [--out FILE] [--rows FILE] [--allow-resolved] [--samples N]
 *
 * A difference is "resolved" when the engine's candidate has fewer unresolved items than the
 * TypeScript one and every unresolved item the engine keeps is also one the TypeScript had (a row
 * that used to be unresolved and now is not). `--allow-resolved` accepts those and reports each
 * one in `resolvedRows` (written to `--rows` as one canonical JSON line per row); any other
 * difference fails the run. Without the flag every difference fails it, as the parity port
 * itself requires.
 *
 * Exit status 1 when anything differs beyond what is allowed, 2 when the engine lacks an operation.
 */

const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    out: { type: 'string' },
    rows: { type: 'string' },
    samples: { type: 'string', default: '2' },
    'allow-resolved': { type: 'boolean', default: false },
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
for (const op of [
  'probability.inventory',
  'probability.surface',
  'probability.evaluate',
  'probability.sweep',
  'probability.simulate',
  'probability.adapters',
])
  if (!ops.includes(op)) {
    process.stderr.write(
      `The engine at ${located.path} does not list ${op}; build this branch's own engine.\n`,
    );
    process.exit(2);
  }

const sampleCount = Number(values.samples);
const allowResolved = values['allow-resolved'];
const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile(path.join('bench', 'corpus.json'), 'utf8')))
  .corpora.filter(({ kind }) => kind !== 'synthetic')
  .filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

type Json = Record<string, unknown>;

interface Tally {
  compared: number;
  differing: number;
  resolved: number;
  other: number;
  examples: unknown[];
}

const newTally = (): Tally => ({ compared: 0, differing: 0, resolved: 0, other: 0, examples: [] });
const resolvedRows: string[] = [];

function unresolvedKeys(items: readonly ProbabilityUnresolved[]): string[] {
  return items.map(({ code, path: itemPath, candidateId }) =>
    canonicalJson({ code, path: itemPath ?? null, candidateId: candidateId ?? null }),
  );
}

/** Whether the engine's candidate has strictly fewer unresolved items, all of which TypeScript had. */
function isResolvedRow(before: ScenarioAnalysis['candidates'][number], after: unknown): boolean {
  const next = after as ScenarioAnalysis['candidates'][number];
  const was = unresolvedKeys(before.unresolved);
  const now = unresolvedKeys(next.unresolved);
  if (before.eligibility !== 'unresolved' && was.length === 0) return false;
  if (now.length > was.length) return false;
  if (now.length === was.length && before.eligibility === next.eligibility) return false;
  const pool = [...was];
  for (const key of now) {
    const at = pool.indexOf(key);
    if (at < 0) return false;
    pool.splice(at, 1);
  }
  return true;
}

function record(
  tally: Tally,
  label: string,
  expected: unknown,
  actual: unknown,
  resolved?: () => boolean,
): void {
  tally.compared += 1;
  // A JSON round trip drops `undefined` fields, which the wire cannot carry.
  const plain = (value: unknown): unknown => JSON.parse(JSON.stringify(value ?? null));
  if (canonicalJson(plain(expected)) === canonicalJson(plain(actual))) return;
  tally.differing += 1;
  if (resolved?.() === true) {
    tally.resolved += 1;
    resolvedRows.push(canonicalJson({ row: label, before: expected, after: actual }));
    return;
  }
  tally.other += 1;
  if (tally.examples.length < sampleCount)
    tally.examples.push({ label, typescript: expected, engine: actual });
}

/** Compares two lists element by element, so no single canonical string holds a whole corpus. */
function recordList(
  tally: Tally,
  label: string,
  expected: readonly unknown[],
  actual: readonly unknown[],
): void {
  record(tally, `${label}:length`, expected.length, actual.length);
  for (const [index, item] of expected.entries()) record(tally, `${label}[${index}]`, item, actual.at(index));
}

function recordInventory(tally: Tally, expected: Json, actual: Json): void {
  const { adapters: expectedAdapters, ...expectedRest } = expected as {
    adapters: Array<Json & { candidateCatalog: unknown[] }>;
  } & Json;
  const { adapters: actualAdapters, ...actualRest } = actual as {
    adapters: Array<Json & { candidateCatalog: unknown[] }>;
  } & Json;
  record(tally, 'inventory:rest', expectedRest, actualRest);
  record(tally, 'inventory:adapters', expectedAdapters.length, actualAdapters.length);
  for (const [index, entry] of expectedAdapters.entries()) {
    const { candidateCatalog: expectedCatalog, ...expectedEntry } = entry;
    const other = actualAdapters.at(index);
    const { candidateCatalog: actualCatalog = [], ...actualEntry } = other ?? { candidateCatalog: [] };
    record(tally, `inventory:${String(entry.adapterId)}`, expectedEntry, actualEntry);
    recordList(tally, `inventory:${String(entry.adapterId)}:catalog`, expectedCatalog, actualCatalog);
  }
}

function recordSurface(tally: Tally, label: string, expected: Json, actual: Json): void {
  const { candidates: expectedCandidates, ...expectedRest } = expected as {
    candidates: unknown[];
  } & Json;
  const { candidates: actualCandidates = [], ...actualRest } = actual as {
    candidates?: unknown[];
  } & Json;
  record(tally, `${label}:rest`, expectedRest, actualRest);
  recordList(tally, `${label}:candidates`, expectedCandidates, actualCandidates);
}

/** The inspection form of a TypeScript surface, as the old service built it. */
function tsInspectionSurface(
  surface: ReturnType<typeof discoverWeightedSurface>,
  definitions: ClausewitzEvaluationDefinitions,
): Json {
  const inspected = evaluateExactCandidates(surface, { id: 'inspection', state: {} }, definitions);
  const missing = (list: readonly ProbabilityUnresolved[]): string[] => {
    const inputs = new Set<string>();
    for (const { code, path: itemPath, details } of list) {
      if (typeof details?.scenarioInput === 'string') inputs.add(details.scenarioInput);
      else if (
        code === 'VALUE_UNRESOLVED' &&
        itemPath !== undefined &&
        !/^(?:@|constant:)/u.test(itemPath)
      )
        inputs.add(itemPath);
      else if (
        itemPath !== undefined &&
        (code === 'FOCUS_EXTERNAL_FACTORS_UNDECLARED' ||
          code === 'TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED')
      )
        inputs.add(itemPath);
    }
    return [...inputs].sort();
  };
  const blocking = inspected.map((candidate) =>
    candidate.eligibility === 'false'
      ? []
      : candidate.eligibility === 'unresolved'
        ? [...candidate.eligibilityUnresolved, ...candidate.externalUnresolved]
        : [...candidate.valueUnresolved, ...candidate.externalUnresolved],
  );
  return {
    id: surface.id,
    adapter: surface.adapter,
    poolComplete: surface.poolComplete,
    sourceRevision: surface.sourceRevision,
    sourceHash: surface.sourceHash,
    filesScanned: surface.filesScanned,
    candidateCount: surface.candidates.length,
    candidates: surface.candidates.map((candidate, index) => {
      const needed = missing(blocking[index]!);
      return {
        id: candidate.id,
        sourceKind: candidate.sourceKind,
        provenance: candidate.provenance,
        hasEligibility: candidate.eligibilityBlock !== undefined,
        hasWeightBlock:
          candidate.weightBlock !== undefined || candidate.valueExpression !== undefined,
        requiredInputs: needed,
        referencedProvenance: inspected[index]!.provenance.filter(
          ({ path: provenancePath, symbol }) =>
            !candidate.provenance.some(
              (source) => source.path === provenancePath && source.symbol === symbol,
            ),
        ),
        analysisSupport:
          needed.length > 0
            ? 'requires_scenario'
            : blocking[index]!.length > 0
              ? 'unresolved_source'
              : surface.adapter.selectionRule === 'score_only'
                ? 'score_only'
                : surface.adapter.completePoolRequired && !surface.poolComplete
                  ? 'requires_complete_pool'
                  : 'exact',
      };
    }),
    requiredInputs: missing(blocking.flat()),
    unsupported: surface.unsupported,
  };
}

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-probability-parity-'));
const report: Record<string, unknown> = {};
let failed = false;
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
      const { mkdir, writeFile: write } = await import('node:fs/promises');
      await mkdir(root, { recursive: true });
      await write(path.join(root, 'descriptor.mod'), 'name="Parity vanilla"\n');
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
    const snapshot: ScanSnapshot = await engine.scan('parity', {
      patterns: probabilityDomainScanPatterns(workspace),
    });
    const definitions = ClausewitzEvaluationDefinitions.build(snapshot);
    process.stderr.write(`${corpus.id}: ${snapshot.files.length} files\n`);
    const tallies = {
      adapters: newTally(),
      inventory: newTally(),
      surfaces: newTally(),
      scenarios: newTally(),
      simulation: newTally(),
      sweep: newTally(),
    };
    const timing = { typescriptMs: 0, engineMs: 0 };
    // Time per step and side, so a slow step shows where the time goes.
    const phases: Record<string, { typescriptMs: number; engineMs: number }> = {};
    const clock = async <T>(
      kind: 'typescriptMs' | 'engineMs',
      run: () => Promise<T> | T,
      phase = 'other',
    ) => {
      const started = performance.now();
      const result = await run();
      const elapsed = performance.now() - started;
      timing[kind] += Math.round(elapsed);
      const entry = (phases[phase] ??= { typescriptMs: 0, engineMs: 0 });
      entry[kind] += Math.round(elapsed);
      return result;
    };

    // The adapter catalogue of the engine against the TypeScript one.
    const catalogue = await sharedResidentEngine().request(
      'probability.adapters',
      {},
      undefined,
      {},
    );
    if (catalogue.ok) {
      const answer = JSON.parse(catalogue.response.payload.toString('utf8')) as {
        adapters: unknown[];
      };
      record(
        tallies.adapters,
        'catalogue',
        probabilityAdapters(),
        answer.adapters,
      );
    }

    const selector = { source: {}, candidatePool: [] as string[] };
    const expectedInventory = await clock(
      'typescriptMs',
      () => inventoryWeightedSurfaces(snapshot, {}, []),
      'inventory',
    );
    const actualInventory = await clock(
      'engineMs',
      () => inventoryOnEngine(snapshot, selector),
      'inventory',
    );
    recordInventory(
      tallies.inventory,
      expectedInventory as unknown as Json,
      actualInventory as unknown as Json,
    );

    for (const entry of expectedInventory.adapters) {
      if (entry.candidateCount === 0) continue;
      const adapterId: ProbabilityAdapterId = entry.adapterId;
      const surface = await clock(
        'typescriptMs',
        () => discoverWeightedSurface(snapshot, adapterId, {}, []),
        'surface',
      );
      // A whole-domain answer can outgrow what one response may carry, so large adapters are
      // evaluated in chunks of candidates, selected with `candidatePool` on both sides.
      const chunkSize = 250;
      let scenarios: ProbabilityScenario[] = [{ id: 'empty', state: {} }];
      const allIds = surface.candidates.map(({ id }) => id);
      for (let offset = 0; offset === 0 || offset < allIds.length; offset += chunkSize) {
        const chunk = allIds.length <= chunkSize ? [] : allIds.slice(offset, offset + chunkSize);
        const chunkSelector = { ...selector, adapter: adapterId, candidatePool: chunk };
        // The TypeScript side discovers the chunk's surface too, as the engine call does.
        const chunkSurface =
          chunk.length === 0
            ? surface
            : await clock(
                'typescriptMs',
                () => discoverWeightedSurface(snapshot, adapterId, {}, chunk),
                'surface',
              );
        const expectedSurface = await clock(
          'typescriptMs',
          () => tsInspectionSurface(chunkSurface, definitions),
          'surface',
        );
        const actualSurface = await clock(
          'engineMs',
          () => surfaceOnEngine(snapshot, chunkSelector),
          'surface',
        );
        recordSurface(
          tallies.surfaces,
          `${adapterId}#${offset}:surface`,
          expectedSurface,
          actualSurface.surface as unknown as Json,
        );
        const required = expectedSurface.requiredInputs as string[];
        scenarios = [
          { id: 'empty', state: {} },
          {
            id: 'inputs-one',
            state: Object.fromEntries(required.map((input) => [input, 1])),
          },
        ];
        const tsStarted = performance.now();
        const expectedScenarios = await clock(
          'typescriptMs',
          () => evaluateSurfaceScenarios(chunkSurface, scenarios, definitions, 365),
          'evaluate',
        );
        const tsEnd = performance.now();
        const actualScenarios = await clock(
          'engineMs',
          () => evaluateOnEngine(snapshot, chunkSelector, scenarios, 365),
          'evaluate',
        );
        process.stderr.write(
          `${corpus.id}: ${adapterId} ${chunkSurface.candidates.length} candidates, evaluate typescript ${Math.round(tsEnd - tsStarted)} ms, engine ${Math.round(performance.now() - tsEnd)} ms, node heap ${Math.round(process.memoryUsage().heapUsed / 1e6)} MB
`,
        );
        for (const [scenarioIndex, expectedScenario] of expectedScenarios.entries()) {
          const actualScenario = actualScenarios.at(scenarioIndex);
          const scope = `${adapterId}#${offset}:${expectedScenario.id}`;
          const { candidates: expectedCandidates, ...expectedRest } = expectedScenario;
          const { candidates: actualCandidates, ...actualRest } = actualScenario ?? {
            candidates: [],
          };
          record(tallies.scenarios, `${scope}:scenario`, expectedRest, actualRest);
          for (const [candidateIndex, candidate] of expectedCandidates.entries())
            record(
              tallies.scenarios,
              `${scope}:${candidate.id}`,
              candidate,
              actualCandidates.at(candidateIndex),
              () => isResolvedRow(candidate, actualCandidates.at(candidateIndex)),
            );
          if (expectedCandidates.length !== actualCandidates.length)
            record(
              tallies.scenarios,
              `${scope}:candidate count`,
              expectedCandidates.length,
              actualCandidates.length,
            );
        }
      }
      // A seeded simulation and a sweep over the first sampled sources of the adapter.
      const sampled = surface.candidates.slice(0, sampleCount).map(({ id }) => id);
      for (const identifier of sampled) {
        const source = { identifier };
        let narrow: ReturnType<typeof discoverWeightedSurface>;
        try {
          // The engine's simulate call discovers the surface itself, so the TypeScript side is
          // charged for its own discovery too.
          const started = performance.now();
          narrow = discoverWeightedSurface(snapshot, adapterId, source, []);
          const elapsed = Math.round(performance.now() - started);
          timing.typescriptMs += elapsed;
          (phases.simulate ??= { typescriptMs: 0, engineMs: 0 }).typescriptMs += elapsed;
        } catch {
          continue;
        }
        const narrowSelector = { source, candidatePool: [] as string[], adapter: adapterId };
        const simulated = await clock(
          'typescriptMs',
          () => simulateSurface(narrow, scenarios, definitions, 64, 7, 0.95, 'latin_hypercube', 5),
          'simulate',
        );
        const simulatedOnEngine = await clock(
          'engineMs',
          () =>
            simulateOnEngine(snapshot, narrowSelector, scenarios, {
              samples: 64,
              seed: 7,
              confidenceLevel: 0.95,
              samplingMethod: 'latin_hypercube',
              rareOutcomeMinimumObservations: 5,
            }),
          'simulate',
        );
        record(
          tallies.simulation,
          `${adapterId}:${identifier}`,
          { summaries: simulated.summaries, unresolved: simulated.unresolved },
          simulatedOnEngine,
        );
        const numeric = Object.keys(scenarios[1]!.state).slice(0, 2);
        if (numeric.length > 0) {
          const request = { paths: numeric, steps: 3, pairwise: true, findRankReversals: true };
          let expectedSweep: unknown;
          try {
            expectedSweep = await clock(
              'typescriptMs',
              () => {
                const { defaultedRanges, ...rest } = sweepSurface(
                  narrow,
                  [scenarios[1]!],
                  definitions,
                  request,
                );
                return { sweep: rest, defaultedRanges };
              },
              'sweep',
            );
          } catch (error) {
            expectedSweep = { refused: (error as { code?: string }).code ?? 'error' };
          }
          let actualSweep: unknown;
          try {
            actualSweep = await clock(
              'engineMs',
              () => sweepOnEngine(snapshot, narrowSelector, [scenarios[1]!], request),
              'sweep',
            );
          } catch (error) {
            actualSweep = { refused: (error as { code?: string }).code ?? 'error' };
          }
          record(tallies.sweep, `${adapterId}:${identifier}`, expectedSweep, actualSweep);
        }
      }
    }
    const entry: Json = { files: snapshot.files.length, ...timing, phases, sections: tallies };
    const corpusFailed = Object.values(tallies).some(
      (tally) => tally.other > 0 || (!allowResolved && tally.differing > 0),
    );
    entry.differs = corpusFailed;
    failed ||= corpusFailed;
    report[corpus.id] = entry;
    process.stderr.write(`${corpus.id}: ${corpusFailed ? 'DIFFERS' : 'identical'}\n`);
  }
} finally {
  await rm(temporary, { recursive: true, force: true });
}
report.resolvedRows = resolvedRows.length;
const text = `${JSON.stringify(report, null, 2)}\n`;
if (values.out === undefined) process.stdout.write(text);
else await writeFile(values.out, text);
if (values.rows !== undefined) await writeFile(values.rows, `${resolvedRows.join('\n')}\n`);
process.exit(failed ? 1 : 0);
