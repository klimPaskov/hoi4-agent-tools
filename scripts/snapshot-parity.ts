import { execFile, spawn } from 'node:child_process';
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { promisify } from 'node:util';
import { parseArgs } from 'node:util';
import { canonicalJson } from '../src/hoi4_agent_tools/core/canonical.js';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine, type ScanSnapshot } from '../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import { locateCorpus } from './bench/corpus.js';
import { corpusFileSchema } from './bench/schema.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'snapshot-parity' });

/**
 * Parity check for the workspace scan snapshot on the Rust engine (packet at5-snapshot, ADR 0091).
 * On each workspace it runs `CoreEngine.scan` (the TypeScript scanner, with the engine's per-file
 * index records and the TypeScript bookkeeping across files) and `hoi4_engine::snapshot::scan`,
 * then compares, in order and as canonical JSON: every file (paths, root, load order, size,
 * SHA-256, shadowing), the revision, every symbol (kind, id, path, root, load order, location,
 * metadata, overridden, source-shadowed), every reference, every diagnostic, the skipped sources,
 * their count, completeness and the documented effects. It reports the full number of differences
 * of each part, and the time and peak memory of both sides, cold and warm.
 *
 *   npx tsx scripts/snapshot-parity.ts --dump BINARY [--config FILE] [--corpus synthetic,vanilla]
 *     [--out FILE]
 *
 * `--dump` is the release test binary of `hoi4-engine` (its `snapshot::tests::parity_dump` test),
 * copied out of the target folder. The TypeScript index uses `HOI4_ENGINE` or the bundled engine.
 * The game and the mods come from the server configuration and `bench/corpus.json`, as for
 * `mod-index-parity.ts`; the synthetic corpus is every project fixture workspace and
 * `bench/fixtures/synthetic`, each scanned as a mod without a game. Exit status 1 when anything
 * differs.
 */

const run = promisify(execFile);

const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    dump: { type: 'string' },
    out: { type: 'string' },
    'max-samples': { type: 'string', default: '5' },
  },
});
if (values.dump === undefined || !path.isAbsolute(values.dump)) {
  process.stderr.write('--dump must name the absolute path of the parity test binary\n');
  process.exit(2);
}
const dumpBinary = values.dump;
const maxSamples = Number(values['max-samples']);

function defaultConfigPath(): string {
  const appData = process.env.APPDATA ?? path.join(os.homedir(), 'AppData', 'Roaming');
  return process.platform === 'win32'
    ? path.join(appData, 'hoi4-agent-tools', 'config.json')
    : path.join(os.homedir(), '.config', 'hoi4-agent-tools', 'config.json');
}

const serverConfig = JSON.parse(
  await readFile(values.config ?? defaultConfigPath(), 'utf8').catch(() => '{}'),
) as { gameRoot?: string; modRoots?: string[] };
if (serverConfig.modRoots?.[0] !== undefined && process.env.HOI4_MOD_ROOT === undefined)
  process.env.HOI4_MOD_ROOT = serverConfig.modRoots[0];
if (serverConfig.gameRoot !== undefined && process.env.HOI4_GAME_ROOT === undefined)
  process.env.HOI4_GAME_ROOT = serverConfig.gameRoot;

// ------------------------------------------------------------------------------------------
// Peak memory of this process and its descendants, sampled about twice a second.

interface PeakTracker {
  stop: () => Promise<Map<number, { name: string; peak: number }>>;
}

async function processTable(): Promise<
  Array<{ pid: number; ppid: number; name: string; peak: number }>
> {
  if (process.platform === 'win32') {
    const { stdout } = await run(
      'powershell.exe',
      [
        '-NoProfile',
        '-Command',
        'Get-CimInstance Win32_Process | ForEach-Object { "$($_.ProcessId) $($_.ParentProcessId) $($_.PeakWorkingSetSize) $($_.Name)" }',
      ],
      { maxBuffer: 16 * 1024 * 1024, windowsHide: true },
    );
    return stdout
      .split(/\r?\n/u)
      .filter((line) => line.trim() !== '')
      .map((line) => {
        const [pid, ppid, peakKb, ...name] = line.trim().split(' ');
        return {
          pid: Number(pid),
          ppid: Number(ppid),
          peak: Number(peakKb) * 1024,
          name: name.join(' '),
        };
      });
  }
  const { stdout } = await run('ps', ['-A', '-o', 'pid=,ppid=,rss=,comm=']);
  return stdout
    .split('\n')
    .filter((line) => line.trim() !== '')
    .map((line) => {
      const [pid, ppid, rssKb, ...name] = line.trim().split(/\s+/u);
      return {
        pid: Number(pid),
        ppid: Number(ppid),
        peak: Number(rssKb) * 1024,
        name: name.join(' '),
      };
    });
}

function trackPeaks(): PeakTracker {
  const peaks = new Map<number, { name: string; peak: number }>();
  const control = { stopped: false };
  const sample = async (): Promise<void> => {
    const rows = await processTable().catch(() => []);
    const children = new Map<number, number[]>();
    for (const row of rows) children.set(row.ppid, [...(children.get(row.ppid) ?? []), row.pid]);
    const byPid = new Map(rows.map((row) => [row.pid, row]));
    const queue = [process.pid];
    const seen = new Set<number>();
    while (queue.length > 0) {
      const pid = queue.shift()!;
      if (seen.has(pid)) continue;
      seen.add(pid);
      const row = byPid.get(pid);
      if (row !== undefined && pid !== process.pid) {
        const known = peaks.get(pid);
        if (known === undefined || row.peak > known.peak)
          peaks.set(pid, { name: row.name, peak: row.peak });
      }
      queue.push(...(children.get(pid) ?? []));
    }
  };
  const loop = (async () => {
    while (!control.stopped) {
      await sample();
      await new Promise((resolve) => setTimeout(resolve, 400));
    }
  })();
  return {
    stop: async () => {
      control.stopped = true;
      await loop;
      return peaks;
    },
  };
}

// ------------------------------------------------------------------------------------------
// The two sides

interface Side {
  revision: string;
  files: unknown[];
  symbols: unknown[];
  references: unknown[];
  diagnostics: unknown[];
  skippedSources: unknown[];
  skippedSourceCount: number;
  complete: boolean;
  documentedEffects: string[] | null;
  documentedEffectsSha256: string | null;
}

function fileRecord(file: Record<string, unknown>): unknown {
  return {
    absolutePath: file.absolutePath,
    displayPath: file.displayPath,
    relativePath: file.relativePath,
    rootKind: file.rootKind,
    loadOrder: file.loadOrder,
    size: file.size,
    sha256: file.sha256,
    shadowedBy: file.shadowedBy ?? null,
  };
}

function typescriptSide(snapshot: ScanSnapshot): Side {
  return {
    revision: snapshot.revision,
    files: snapshot.files.map((file) => fileRecord(file as unknown as Record<string, unknown>)),
    symbols: snapshot.index.symbols,
    references: snapshot.index.references,
    diagnostics: snapshot.diagnostics,
    skippedSources: [...snapshot.skippedSources],
    skippedSourceCount: snapshot.skippedSourceCount,
    complete: snapshot.complete,
    documentedEffects:
      snapshot.documentedEffects === undefined
        ? null
        : [...snapshot.documentedEffects.names].sort(),
    documentedEffectsSha256: snapshot.documentedEffects?.sha256 ?? null,
  };
}

function rustSide(answer: Record<string, unknown>): Side {
  return {
    revision: answer.revision as string,
    files: (answer.files as Array<Record<string, unknown>>).map(fileRecord),
    symbols: answer.symbols as unknown[],
    references: answer.references as unknown[],
    diagnostics: answer.diagnostics as unknown[],
    skippedSources: answer.skippedSources as unknown[],
    skippedSourceCount: answer.skippedSourceCount as number,
    complete: answer.complete as boolean,
    documentedEffects: (answer.documentedEffects as string[] | null) ?? null,
    documentedEffectsSha256: (answer.documentedEffectsSha256 as string | null) ?? null,
  };
}

interface PartDifference {
  typescript: number;
  rust: number;
  differences: number;
  samples: Array<{ index: number; typescript: string; rust: string }>;
}

function compareLists(left: readonly unknown[], right: readonly unknown[]): PartDifference {
  const length = Math.max(left.length, right.length);
  let differences = 0;
  const samples: PartDifference['samples'] = [];
  for (let index = 0; index < length; index++) {
    const a = index < left.length ? canonicalJson(left[index]) : '<missing>';
    const b = index < right.length ? canonicalJson(right[index]) : '<missing>';
    if (a === b) continue;
    differences++;
    if (samples.length < maxSamples)
      samples.push({ index, typescript: a.slice(0, 600), rust: b.slice(0, 600) });
  }
  return { typescript: left.length, rust: right.length, differences, samples };
}

function compare(ts: Side, rust: Side): { total: number; parts: Record<string, unknown> } {
  const parts: Record<string, PartDifference> = {
    files: compareLists(ts.files, rust.files),
    symbols: compareLists(ts.symbols, rust.symbols),
    references: compareLists(ts.references, rust.references),
    diagnostics: compareLists(ts.diagnostics, rust.diagnostics),
    skippedSources: compareLists(ts.skippedSources, rust.skippedSources),
    scalars: compareLists(
      [
        ts.revision,
        ts.skippedSourceCount,
        ts.complete,
        ts.documentedEffects,
        ts.documentedEffectsSha256,
      ],
      [
        rust.revision,
        rust.skippedSourceCount,
        rust.complete,
        rust.documentedEffects,
        rust.documentedEffectsSha256,
      ],
    ),
  };
  const total = Object.values(parts).reduce((sum, part) => sum + part.differences, 0);
  return { total, parts };
}

async function runDump(request: string): Promise<{ elapsedMs: number; peakBytes: number }> {
  const tracker = trackPeaks();
  const started = performance.now();
  const child = spawn(
    dumpBinary,
    ['--ignored', '--exact', 'snapshot::tests::parity_dump', '--nocapture', '--test-threads=1'],
    {
      env: { ...process.env, HOI4_SNAPSHOT_DUMP: request },
      stdio: ['ignore', 'ignore', 'inherit'],
      windowsHide: true,
    },
  );
  const pid = child.pid;
  const code = await new Promise<number | null>((resolve) => child.on('exit', resolve));
  const elapsedMs = performance.now() - started;
  const peaks = await tracker.stop();
  if (code !== 0) throw new Error(`the parity dump exited with ${code}`);
  return { elapsedMs, peakBytes: pid === undefined ? 0 : (peaks.get(pid)?.peak ?? 0) };
}

interface Workspace {
  label: string;
  root: string;
  gameRoot?: string;
}

const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile(path.join('bench', 'corpus.json'), 'utf8')))
  .corpora.filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-snapshot-parity-'));
const report: Record<string, unknown> = { dump: dumpBinary };
let differs = false;
try {
  const workspaces: Array<Workspace & { corpus: string; unavailable?: string }> = [];
  for (const corpus of corpora) {
    if (corpus.kind === 'synthetic') {
      const fixtures = path.resolve('fixtures');
      for (const entry of await readdir(fixtures, { withFileTypes: true }))
        if (entry.isDirectory())
          workspaces.push({
            corpus: corpus.id,
            label: `synthetic/${entry.name}`,
            root: path.join(
              fixtures,
              entry.name,
              entry.name === 'map' ? path.join('roots', 'mod') : 'workspace',
            ),
          });
      workspaces.push({
        corpus: corpus.id,
        label: 'synthetic/bench',
        root: path.resolve('bench', 'fixtures', 'synthetic'),
      });
      continue;
    }
    const found = await locateCorpus(corpus);
    if (found.root === undefined) {
      workspaces.push({
        corpus: corpus.id,
        label: corpus.id,
        root: '',
        unavailable: found.unavailable ?? 'not found',
      });
      continue;
    }
    if (corpus.kind === 'game') {
      const root = path.join(temporary, 'vanilla-mod');
      await mkdir(root, { recursive: true });
      await writeFile(path.join(root, 'descriptor.mod'), 'name="Parity vanilla"\n');
      workspaces.push({ corpus: corpus.id, label: corpus.id, root, gameRoot: found.root });
    } else
      workspaces.push({
        corpus: corpus.id,
        label: corpus.id,
        root: found.root,
        ...(serverConfig.gameRoot === undefined ? {} : { gameRoot: serverConfig.gameRoot }),
      });
  }
  for (const target of workspaces) {
    if (target.unavailable !== undefined) {
      process.stderr.write(`${target.label}: not run: ${target.unavailable}\n`);
      report[target.label] = { unavailable: target.unavailable };
      continue;
    }
    const resolver = await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(temporary, 'state', target.label.replaceAll('/', '-')),
        workspaces: [
          {
            id: 'parity',
            name: target.label,
            root: target.root,
            ...(target.gameRoot === undefined ? {} : { gameRoot: target.gameRoot }),
          },
        ],
      }),
    );
    const engine = new CoreEngine(resolver);
    const workspace = resolver.get('parity');
    process.stderr.write(`${target.label}: TypeScript scan\n`);
    const tracker = trackPeaks();
    const rssBefore = process.memoryUsage().rss;
    let started = performance.now();
    const snapshot = await engine.scan('parity');
    const typescriptColdMs = performance.now() - started;
    engine.invalidate('parity');
    started = performance.now();
    await engine.scan('parity');
    const typescriptWarmMs = performance.now() - started;
    const childPeaks = await tracker.stop();
    const typescript = typescriptSide(snapshot);
    const nodePeakBytes = process.resourceUsage().maxRSS * 1024;
    const enginePeakBytes = Math.max(
      0,
      ...[...childPeaks.values()]
        .filter(({ name }) => name.startsWith('hoi4-engine'))
        .map(({ peak }) => peak),
    );

    process.stderr.write(`${target.label}: Rust scan\n`);
    const requestPath = path.join(temporary, 'request.json');
    const answerPath = path.join(temporary, 'answer.json');
    await writeFile(requestPath, JSON.stringify({ workspace, options: {}, out: answerPath }));
    const measured = await runDump(requestPath);
    const answer = JSON.parse(await readFile(answerPath, 'utf8')) as Record<string, unknown>;
    await rm(answerPath, { force: true });
    if (answer.ok !== true) {
      differs = true;
      report[target.label] = { rustRefused: { code: answer.code, message: answer.message } };
      process.stderr.write(
        `${target.label}: Rust refused: ${String(answer.code)} ${String(answer.message)}\n`,
      );
      continue;
    }
    const rust = rustSide(answer);
    const result = compare(typescript, rust);
    const timings = answer.timings as { coldMs: number; warmMs: number; filesOnlyMs: number };
    const stable =
      answer.warmRevision === answer.revision && answer.filesOnlyRevision === answer.revision;
    if (result.total > 0 || !stable) differs = true;
    report[target.label] = {
      differences: result.total,
      revisionStableAcrossRustScans: stable,
      parts: result.parts,
      files: typescript.files.length,
      symbols: typescript.symbols.length,
      typescript: {
        coldMs: Math.round(typescriptColdMs),
        warmMs: Math.round(typescriptWarmMs),
        nodePeakMb: Math.round(nodePeakBytes / 1_048_576),
        nodeRssBeforeMb: Math.round(rssBefore / 1_048_576),
        indexEnginePeakMb: Math.round(enginePeakBytes / 1_048_576),
      },
      rust: {
        coldMs: Math.round(timings.coldMs),
        warmMs: Math.round(timings.warmMs),
        filesOnlyMs: Math.round(timings.filesOnlyMs),
        processMs: Math.round(measured.elapsedMs),
        peakMb: Math.round(measured.peakBytes / 1_048_576),
      },
    };
    process.stderr.write(
      `${target.label}: ${result.total} differences (${typescript.files.length} files, ${typescript.symbols.length} symbols); ` +
        `TypeScript ${Math.round(typescriptColdMs)} ms cold, ${Math.round(typescriptWarmMs)} ms warm; ` +
        `Rust ${Math.round(timings.coldMs)} ms cold, ${Math.round(timings.warmMs)} ms warm, peak ${Math.round(measured.peakBytes / 1_048_576)} MB\n`,
    );
    engine.releaseScanCaches();
  }
} finally {
  await rm(temporary, { recursive: true, force: true });
}
const text = `${JSON.stringify(report, null, 2)}\n`;
if (values.out !== undefined) await writeFile(values.out, text);
else process.stdout.write(text);
process.exit(differs ? 1 : 0);
