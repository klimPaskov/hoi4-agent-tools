import { execFile } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile, mkdir } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { canonicalJson } from '../src/hoi4_agent_tools/core/canonical.js';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { locateEngineBinary } from '../src/hoi4_agent_tools/core/engine-client.js';
import { sharedResidentEngine } from '../src/hoi4_agent_tools/core/resident-engine.js';
import type { SymbolKind } from '../src/hoi4_agent_tools/core/index.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import { ImpactAnalyzer } from '../src/hoi4_agent_tools/impact/service.js';
import { MechanicAnalyzer } from '../src/hoi4_agent_tools/mechanic/service.js';
import { PackageAnalyzer } from '../src/hoi4_agent_tools/package-check/service.js';
import { locateCorpus } from './bench/corpus.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';
import { corpusFileSchema } from './bench/schema.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'impact-parity' });

/**
 * Parity check for impact_inspect, package_check and mechanic_test on the Rust engine (packet
 * at5-impact, ADR 0091). On each corpus it runs the TypeScript reference implementation
 * (`inspectOnNode`, `checkOnNode`, `testOnNode`) and the engine operation on the same sampled
 * inputs and compares, by canonical JSON, the whole `ServiceResult` except the artifact link (the
 * report hash in `data.reportHash` binds the linked report's bytes). It reports the number of
 * compared and differing records, the time of both sides and the engine's peak private memory.
 *
 *   HOI4_ENGINE=<own build> npx tsx scripts/impact-parity.ts [--config FILE] [--corpus vanilla,zin]
 *     [--out FILE] [--samples N]
 *
 * Exit status 1 when anything differs, 2 when the engine lacks the operations.
 */

const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    out: { type: 'string' },
    samples: { type: 'string', default: '24' },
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
for (const op of ['tool.impact_inspect', 'tool.package_check', 'tool.mechanic_test'])
  if (!ops.includes(op)) {
    process.stderr.write(
      `The engine at ${located.path} does not list ${op}; build this branch's own engine.\n`,
    );
    process.exit(2);
  }

const sampleCount = Number(values.samples);
const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile('bench/corpus.json', 'utf8')))
  .corpora.filter(({ kind }) => kind !== 'synthetic')
  .filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

interface Tally {
  compared: number;
  differing: number;
  examples: unknown[];
  nodeMs: number;
  engineMs: number;
}
const newTally = (): Tally => ({
  compared: 0,
  differing: 0,
  examples: [],
  nodeMs: 0,
  engineMs: 0,
});

/** The result without the artifact link, whose uri embeds the store path. */
function comparable(result: unknown): unknown {
  const plain = JSON.parse(JSON.stringify(result ?? null)) as Record<string, unknown>;
  if (Array.isArray(plain.artifacts))
    plain.artifacts = plain.artifacts.map((artifact: Record<string, unknown>) => ({
      name: artifact.name,
      mimeType: artifact.mimeType,
    }));
  return plain;
}

function record(tally: Tally, label: string, expected: unknown, actual: unknown): void {
  tally.compared += 1;
  if (canonicalJson(comparable(expected)) === canonicalJson(comparable(actual))) return;
  tally.differing += 1;
  if (tally.examples.length < 3)
    tally.examples.push({ label, typescript: expected, engine: actual });
}

async function settle<T>(call: () => Promise<T>): Promise<{ ok: T } | { error: unknown }> {
  try {
    return { ok: await call() };
  } catch (error) {
    const known = error as { code?: string; message?: string; details?: unknown };
    return { error: { code: known.code, message: known.message, details: known.details } };
  }
}

/** Samples the private memory of the engine process, about every 400 ms. */
function watchEngineMemory(): { stop: () => number } {
  let peak = 0;
  const timer = setInterval(() => {
    if (process.platform !== 'win32') return;
    execFile(
      'powershell.exe',
      [
        '-NoProfile',
        '-Command',
        '(Get-Process -Name hoi4-engine -ErrorAction SilentlyContinue | Measure-Object -Property PrivateMemorySize64 -Maximum).Maximum',
      ],
      (error, stdout) => {
        const bytes = Number(stdout.trim());
        if (!error && Number.isFinite(bytes)) peak = Math.max(peak, bytes);
      },
    );
  }, 400);
  return {
    stop: () => {
      clearInterval(timer);
      return Math.round(peak / 1_048_576);
    },
  };
}

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-impact-parity-'));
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
    const snapshot = await engine.scan('parity', {});
    const impact = new ImpactAnalyzer(engine);
    const packages = new PackageAnalyzer(engine);
    const mechanic = new MechanicAnalyzer(engine);
    const tallies = {
      impact: newTally(),
      impactCompare: newTally(),
      impactErrors: newTally(),
      package: newTally(),
      mechanic: newTally(),
    };
    // Sample: a few active symbols of every kind, spread over the index.
    const byKind = new Map<string, string[]>();
    for (const symbol of snapshot.index.symbols) {
      if (symbol.overridden) continue;
      const list = byKind.get(symbol.kind) ?? [];
      list.push(symbol.id);
      byKind.set(symbol.kind, list);
    }
    const perKind = Math.max(1, Math.ceil(sampleCount / Math.max(1, byKind.size)));
    const samples: Array<{ kind: SymbolKind; id: string }> = [];
    for (const [kind, ids] of byKind) {
      const step = Math.max(1, Math.floor(ids.length / perKind));
      for (let index = 0; index < ids.length && samples.length < sampleCount * 4; index += step)
        samples.push({ kind: kind as SymbolKind, id: ids[index]! });
    }
    const memory = watchEngineMemory();
    for (const sample of samples.slice(0, sampleCount)) {
      const input = {
        workspaceId: 'parity',
        symbols: [sample],
        changedFiles: [],
        scenarioSuites: [],
        refresh: false,
      };
      let started = performance.now();
      const expected = await settle(() => impact.inspectOnNode(input));
      tallies.impact.nodeMs += performance.now() - started;
      started = performance.now();
      const actual = await settle(() => impact.inspect(input));
      tallies.impact.engineMs += performance.now() - started;
      record(tallies.impact, `${sample.kind}:${sample.id}`, expected, actual);
    }
    // Errors: unknown symbol, unknown changed file, stale revision.
    const refused: Array<[string, Partial<Parameters<typeof impact.inspectOnNode>[0]>]> = [
      ['unknown symbol', { symbols: [{ kind: 'focus', id: 'parity_missing_focus' }] }],
      ['unknown changed file', { symbols: [], changedFiles: ['mod:common/missing_parity.txt'] }],
      ['stale revision', { symbols: [samples[0]!], expectedRevision: 'f'.repeat(64) }],
    ];
    for (const [label, input] of refused) {
      const request = {
        workspaceId: 'parity',
        symbols: [],
        changedFiles: [],
        scenarioSuites: [],
        refresh: false,
        ...input,
      };
      const expected = await settle(() => impact.inspectOnNode(request));
      const actual = await settle(() => impact.inspect(request));
      record(tallies.impactErrors, label, expected, actual);
    }
    // A comparison against a proposed overlay that appends a comment to a mod file.
    const modFiles = snapshot.files.filter(
      ({ rootKind, shadowedBy, relativePath }) =>
        rootKind === 'mod' && shadowedBy === undefined && relativePath.endsWith('.txt'),
    );
    for (const file of modFiles.slice(0, 4)) {
      const original = (await readFile(file.absolutePath)).toString('utf8');
      const input = {
        workspaceId: 'parity',
        symbols: [],
        changedFiles: [file.displayPath],
        scenarioSuites: [],
        proposedSources: [{ relativePath: file.relativePath, content: `${original}\n# parity\n` }],
        refresh: false,
      };
      let started = performance.now();
      const expected = await settle(() => impact.inspectOnNode(input));
      tallies.impactCompare.nodeMs += performance.now() - started;
      started = performance.now();
      const actual = await settle(() => impact.inspect(input));
      tallies.impactCompare.engineMs += performance.now() - started;
      record(tallies.impactCompare, file.displayPath, expected, actual);
    }
    // Package manifests over the sampled symbols, the localisation keys and the first assets.
    const manifest = {
      schemaVersion: '1.0' as const,
      id: 'parity',
      definitions: samples.slice(0, sampleCount).map(({ kind, id }) => ({ kind, id })),
      calls: [],
      registrations: [],
      localisation: [] as string[],
      assets: modFiles.slice(0, 3).map(({ relativePath }) => relativePath),
      requiredCases: [],
    };
    {
      const input = { workspaceId: 'parity', manifest, refresh: false };
      let started = performance.now();
      const expected = await settle(() => packages.checkOnNode(input));
      tallies.package.nodeMs += performance.now() - started;
      started = performance.now();
      const actual = await settle(() => packages.check(input));
      tallies.package.engineMs += performance.now() - started;
      record(tallies.package, 'manifest', expected, actual);
    }
    // Mechanic cases over scripted effects, with one equality assertion on a declared value.
    const effects = [...(byKind.get('scripted_effect') ?? [])].slice(0, 6);
    for (const id of effects) {
      const input = {
        workspaceId: 'parity',
        refresh: false,
        test: {
          id: `parity-${id}`,
          scenario: {
            schemaVersion: '1.0' as const,
            id: 'parity',
            state: { political_power: 100 },
          },
          steps: [
            {
              kind: 'effect' as const,
              source: { kind: 'scripted_effect' as const, id },
              repeat: 1,
            },
          ],
          assertions: [
            {
              id: 'pp',
              kind: 'equals' as const,
              path: { scope: 'ROOT', key: 'political_power' },
              expected: 100,
            },
          ],
        },
      };
      let started = performance.now();
      const expected = await settle(() => mechanic.testOnNode(input));
      tallies.mechanic.nodeMs += performance.now() - started;
      started = performance.now();
      const actual = await settle(() => mechanic.test(input));
      tallies.mechanic.engineMs += performance.now() - started;
      record(tallies.mechanic, id, expected, actual);
    }
    const peakEngineMb = memory.stop();
    const corpusDiffers = Object.values(tallies).some(({ differing }) => differing > 0);
    differs ||= corpusDiffers;
    report[corpus.id] = {
      files: snapshot.files.length,
      symbols: snapshot.index.symbols.length,
      nodePeakRssMb: Math.round(process.resourceUsage().maxRSS / 1024),
      enginePeakPrivateMb: peakEngineMb,
      sections: Object.fromEntries(
        Object.entries(tallies).map(([name, tally]) => [
          name,
          { ...tally, nodeMs: Math.round(tally.nodeMs), engineMs: Math.round(tally.engineMs) },
        ]),
      ),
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
