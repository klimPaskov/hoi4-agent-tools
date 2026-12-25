import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { canonicalJson } from '../../src/hoi4_agent_tools/core/canonical.js';
import { compareRun, markdownReport, mergeRerun, toBaseline } from './compare.js';
import { findGameRoot } from './corpus.js';
import { gameUpdateMarkdown, watchGame, type GameUpdate } from './game-watch.js';
import { BENCH_ROOT, loadCorpora, runSuite } from './runner.js';
import { baselineSchema, type Baseline } from './schema.js';
import { capEngineMemory } from './engine-memory-cap.js';
import { compareMarkdown, type ServerRuns } from './compare-servers.js';
import { packageServerSpec, parseServerSpec, specUnavailable, type ServerSpec } from './server.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'bench/cli' });

/**
 * Project benchmark, not a packaged command.
 *
 *   npm run bench                       # synthetic suite, compared with bench/baselines/synthetic.json
 *   npm run bench -- --suite real       # installed game and mods; results stay on this machine
 *   npm run bench -- --suite real --corpus chaos_redux --case event.
 *   npm run bench -- --update-baseline  # accept this run as the new baseline
 *   npm run bench -- --suite real --from-results <results.json>   # accept a finished run
 *   npm run bench -- --suite real --watch-game --accept-if-clean   # what nightly.sh runs
 *
 * The real suite keeps its results, report and baseline in the benchmark data folder
 * (HOI4_BENCH_DIR, else %LOCALAPPDATA%\hoi4-agent-tools\bench, ~/Library/Application
 * Support/hoi4-agent-tools/bench or ~/.local/share/hoi4-agent-tools/bench). Exit status is 1
 * when a case regressed on an unchanged corpus.
 *
 * Other servers (D-342, Agent Tools 5.0.0): the same suite against any stdio MCP server.
 *
 *   npm run bench -- --server "C:/path/hoi4-agent-tools.exe"          # one server, same report
 *   npm run bench -- --compare --candidate "C:/path/hoi4-agent-tools.exe" --out <folder>
 *
 * `--compare` runs the suite `--runs` times (3) on the reference (`--reference`, default the compiled build of this checkout when `npm run build` made one, else the
 * TypeScript server) and on the candidate, alternating, with every case called
 * `--repeat` times (5) after one unmeasured call, and writes `compare.txt` and the raw runs.
 * `--server`, `--reference` and `--candidate` take a command line, or `source` (this checkout through tsx) or `package` (its compiled build).
 * `--tool a,b` runs only the cases of these tools. `--filler 40000` adds that many generated files
 * to the synthetic mod and changes one of them before every repeated call, so the figures are those
 * of a large mod: the first call, and the call after one edit.
 * HOI4_BENCH_SERVER, HOI4_BENCH_REFERENCE and HOI4_BENCH_CANDIDATE set them from the environment.
 * A candidate whose program does not exist is reported as not run, never as a failure.
 *
 * The real suite reads the corpus files once before timing (--no-warm-up skips that), and a case
 * slower than its baseline is rerun once on a fresh server before it counts (--no-rerun skips
 * that), so a disk that other work left cold does not fail the run.
 */

function benchDataRoot(): string {
  if (process.env.HOI4_BENCH_DIR !== undefined) return path.resolve(process.env.HOI4_BENCH_DIR);
  const home = os.homedir();
  if (process.platform === 'win32')
    return path.join(
      process.env.LOCALAPPDATA ?? path.join(home, 'AppData', 'Local'),
      'hoi4-agent-tools',
      'bench',
    );
  if (process.platform === 'darwin')
    return path.join(home, 'Library', 'Application Support', 'hoi4-agent-tools', 'bench');
  return path.join(
    process.env.XDG_DATA_HOME ?? path.join(home, '.local', 'share'),
    'hoi4-agent-tools',
    'bench',
  );
}

async function readBaseline(file: string): Promise<Baseline | undefined> {
  try {
    return baselineSchema.parse(JSON.parse(await readFile(file, 'utf8')));
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return undefined;
    throw error;
  }
}

const { values } = parseArgs({
  options: {
    suite: { type: 'string', default: 'synthetic' },
    corpus: { type: 'string' },
    case: { type: 'string' },
    tool: { type: 'string' },
    filler: { type: 'string' },
    out: { type: 'string' },
    baseline: { type: 'string' },
    'update-baseline': { type: 'boolean', default: false },
    'accept-if-clean': { type: 'boolean', default: false },
    'watch-game': { type: 'boolean', default: false },
    'from-results': { type: 'string' },
    'no-hash': { type: 'boolean', default: false },
    'no-warm-up': { type: 'boolean', default: false },
    'no-rerun': { type: 'boolean', default: false },
    dump: { type: 'boolean', default: false },
    server: { type: 'string' },
    label: { type: 'string' },
    compare: { type: 'boolean', default: false },
    reference: { type: 'string' },
    candidate: { type: 'string' },
    'reference-label': { type: 'string' },
    'candidate-label': { type: 'string' },
    runs: { type: 'string', default: '3' },
    repeat: { type: 'string' },
    'call-timeout': { type: 'string', default: '120' },
  },
});
if (values.suite !== 'synthetic' && values.suite !== 'real') {
  process.stderr.write('--suite is synthetic or real\n');
  process.exit(2);
}
const suite = values.suite;
const dataRoot = benchDataRoot();
const stamp = new Date()
  .toISOString()
  .replaceAll(':', '-')
  .replace(/\.[0-9]+Z$/u, 'Z');
const out =
  values.out ??
  (suite === 'real'
    ? path.join(dataRoot, 'runs', stamp)
    : path.resolve(BENCH_ROOT, '..', '.tmp', 'bench', stamp));
const baselinePath =
  values.baseline ??
  (suite === 'real'
    ? path.join(dataRoot, 'baseline.json')
    : path.join(BENCH_ROOT, 'baselines', 'synthetic.json'));
if (values['from-results'] !== undefined) {
  // Accepts a finished run as the baseline without running it again.
  const result = JSON.parse(await readFile(values['from-results'], 'utf8')) as Parameters<
    typeof toBaseline
  >[0];
  await mkdir(path.dirname(baselinePath), { recursive: true });
  await writeFile(
    baselinePath,
    `${JSON.stringify(JSON.parse(canonicalJson(toBaseline(result, suite === 'real'))), null, 2)}
`,
  );
  process.stderr.write(`Baseline written to ${baselinePath}
`);
  process.exit(0);
}
/** The server a single run drives, or undefined for this checkout's own. */
function singleServer(): ServerSpec | undefined {
  const text = values.server ?? process.env.HOI4_BENCH_SERVER;
  return text === undefined ? undefined : parseServerSpec(values.label ?? 'server', text);
}
const callTimeoutMs = Math.round(Number(values['call-timeout']) * 1000);
if (!Number.isFinite(callTimeoutMs) || callTimeoutMs <= 0) {
  process.stderr.write('--call-timeout is a number of seconds\n');
  process.exit(2);
}
if (values.compare) {
  if (suite !== 'synthetic') {
    process.stderr.write('--compare runs the synthetic suite only\n');
    process.exit(2);
  }
  const reference = parseServerSpec(
    values['reference-label'] ?? 'node',
    // The compiled build starts as an installed release does; tsx adds a start-up cost of its own.
    values.reference ??
      process.env.HOI4_BENCH_REFERENCE ??
      ((await specUnavailable(packageServerSpec())) === undefined ? 'package' : 'source'),
  );
  const candidateText = values.candidate ?? process.env.HOI4_BENCH_CANDIDATE;
  if (candidateText === undefined) {
    process.stderr.write('--compare needs --candidate <command> (or HOI4_BENCH_CANDIDATE)\n');
    process.exit(2);
  }
  const candidate = parseServerSpec(values['candidate-label'] ?? 'rust', candidateText);
  const runs = Number(values.runs);
  const repeat = Number(values.repeat ?? '5');
  if (!Number.isInteger(runs) || runs < 1 || !Number.isInteger(repeat) || repeat < 1) {
    process.stderr.write('--runs and --repeat are whole numbers of at least 1\n');
    process.exit(2);
  }
  const filler = values.filler === undefined ? undefined : Number(values.filler);
  if (filler !== undefined && (!Number.isInteger(filler) || filler < 1)) {
    process.stderr.write('--filler is a whole number of files\n');
    process.exit(2);
  }
  const results: ServerRuns[] = [reference, candidate].map((spec) => ({
    label: spec.label,
    description: spec.description,
    runs: [],
  }));
  const specs = [reference, candidate];
  const unavailable = await Promise.all(specs.map((spec) => specUnavailable(spec)));
  for (const [index, reason] of unavailable.entries())
    if (reason !== undefined) results[index]!.unavailable = reason;
  const compareOut =
    values.out ?? path.resolve(BENCH_ROOT, '..', '.tmp', 'bench', `compare-${stamp}`);
  await mkdir(compareOut, { recursive: true });
  for (let round = 0; round < runs; round++)
    for (const [index, spec] of specs.entries()) {
      if (results[index]!.unavailable !== undefined) continue;
      const folder = await mkdtemp(path.join(os.tmpdir(), `hoi4-bench-${spec.label}-`));
      try {
        process.stderr.write(`run ${round + 1}/${runs}: ${spec.label}\n`);
        const run = await runSuite({
          suite: 'synthetic',
          server: spec,
          repeat,
          forceWarm: true,
          ...(values.case === undefined ? {} : { filter: values.case.split(',') }),
          ...(values.tool === undefined ? {} : { tools: values.tool.split(',') }),
          ...(filler === undefined ? {} : { filler }),
          ...(values.dump
            ? { dumpDirectory: path.join(compareOut, 'calls', String(index), String(round)) }
            : {}),
          callTimeoutMs,
          temporaryRoot: folder,
          hashContent: false,
          log: (line) => process.stderr.write(`  ${line}\n`),
        });
        results[index]!.runs.push(run);
        // Kept after every run, so an interrupted comparison still says what it measured.
        await writeFile(path.join(compareOut, 'runs.json'), `${canonicalJson(results)}\n`);
      } catch (error) {
        // A server that cannot start is a result for that server, so the other one still reports.
        results[index]!.unavailable =
          `it did not start: ${error instanceof Error ? error.message.split('\n')[0] : String(error)}`;
      } finally {
        await rm(folder, { recursive: true, force: true, maxRetries: 10 });
      }
    }
  await writeFile(path.join(compareOut, 'runs.json'), `${canonicalJson(results)}\n`);
  const markdown = compareMarkdown(results[0]!, results[1]!);
  await writeFile(path.join(compareOut, 'compare.txt'), markdown);
  process.stdout.write(markdown);
  process.stderr.write(`Results in ${compareOut}\n`);
  process.exit(0);
}
const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-bench-'));
try {
  // The game-update watcher runs first, so a new build's baseline is kept before the run moves it.
  let gameUpdate: GameUpdate | undefined;
  const gameRoot = values['watch-game'] ? await findGameRoot() : undefined;
  if (gameRoot !== undefined) {
    gameUpdate = await watchGame(gameRoot, dataRoot);
    for (const pin of gameUpdate.stalePins)
      process.stderr.write(
        `game-update watcher: ${pin.data} was checked against ${pin.pinned}, installed ${pin.installed}\n`,
      );
    const previous = gameUpdate.previous?.rawVersion;
    if (gameUpdate.status === 'changed' && previous !== undefined) {
      const kept = await readBaseline(baselinePath);
      if (kept !== undefined)
        await writeFile(
          path.join(path.dirname(baselinePath), `baseline-${previous}.json`),
          `${JSON.stringify(kept, null, 2)}
`,
        );
    }
  }
  const result = await runSuite({
    suite,
    ...(values.corpus === undefined ? {} : { corpora: values.corpus.split(',') }),
    ...(values.case === undefined ? {} : { filter: values.case.split(',') }),
    ...(singleServer() === undefined ? {} : { server: singleServer()! }),
    ...(values.repeat === undefined ? {} : { repeat: Number(values.repeat) }),
    callTimeoutMs,
    temporaryRoot: temporary,
    hashContent: !values['no-hash'],
    warmUp: suite === 'real' && !values['no-warm-up'],
    ...(suite === 'real' ? { hashCacheDirectory: path.join(dataRoot, 'hash-cache') } : {}),
    ...(values.dump ? { dumpDirectory: path.join(out, 'calls') } : {}),
    log: (line) => process.stderr.write(`${line}\n`),
  });
  const baseline = await readBaseline(baselinePath);
  let comparison = compareRun(result, baseline);
  if (comparison.slowCaseIds.length > 0 && !values['no-rerun']) {
    // A slow case is timed again on a fresh server, now that its files are in the file cache.
    // Mods are configured with the game corpus as their game root, so it always comes along.
    const ids = comparison.slowCaseIds;
    const games = (await loadCorpora()).filter(({ kind }) => kind === 'game').map(({ id }) => id);
    const slowCorpora = result.cases
      .filter(({ id }) => ids.includes(id))
      .map(({ corpus }) => corpus);
    process.stderr.write(`rerunning ${ids.length} slow case${ids.length === 1 ? '' : 's'}\n`);
    const rerunRoot = path.join(temporary, 'rerun');
    await mkdir(rerunRoot, { recursive: true });
    const rerun = await runSuite({
      suite,
      corpora: [...new Set([...games, ...slowCorpora])],
      ids,
      temporaryRoot: rerunRoot,
      hashContent: false,
      log: (line) => process.stderr.write(`${line}\n`),
    });
    mergeRerun(result, rerun);
    comparison = compareRun(result, baseline);
  }
  const report = `${markdownReport(result, comparison)}${
    gameUpdate === undefined
      ? ''
      : `
${gameUpdateMarkdown(gameUpdate)}`
  }`;
  await mkdir(out, { recursive: true });
  await writeFile(path.join(out, 'results.json'), `${canonicalJson(result)}\n`);
  await writeFile(path.join(out, 'report.md'), report);
  if (suite === 'real') {
    await mkdir(dataRoot, { recursive: true });
    await writeFile(path.join(dataRoot, 'latest-report.md'), report);
  }
  // The nightly run keeps the last good state: it accepts a run only when nothing regressed and
  // no case moved on a changed corpus, so a failure is never absorbed into the baseline.
  const clean =
    comparison.regressions.length === 0 && comparison.changedCorpusFindings.length === 0;
  if (values['update-baseline'] || (values['accept-if-clean'] && clean)) {
    // A filtered run only replaces the cases it ran.
    const next = toBaseline(result, suite === 'real');
    const merged: Baseline =
      baseline === undefined || (values.case === undefined && values.corpus === undefined)
        ? next
        : {
            ...baseline,
            cases: { ...baseline.cases, ...next.cases },
            corpora: { ...baseline.corpora, ...next.corpora },
            ...(next.latency === undefined
              ? {}
              : { latency: { ...baseline.latency, ...next.latency } }),
            ...(next.machine === undefined ? {} : { machine: next.machine }),
          };
    const text = `${JSON.stringify(JSON.parse(canonicalJson(merged)), null, 2)}\n`;
    await mkdir(path.dirname(baselinePath), { recursive: true });
    await writeFile(baselinePath, text);
    process.stderr.write(`Baseline written to ${baselinePath}\n`);
    // The real suite keeps every accepted baseline, so a later run can be compared with any of them.
    if (suite === 'real' && values.baseline === undefined) {
      const history = path.join(dataRoot, 'baseline-history');
      await mkdir(history, { recursive: true });
      await writeFile(path.join(history, `${stamp}.json`), text);
    }
  }
  process.stdout.write(report);
  process.stderr.write(`Results in ${out}\n`);
  if (comparison.regressions.length > 0 && !values['update-baseline']) process.exitCode = 1;
} finally {
  await rm(temporary, { recursive: true, force: true, maxRetries: 10 });
}
