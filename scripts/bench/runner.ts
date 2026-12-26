import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import os from 'node:os';
import { cp, mkdir, readdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { promisify } from 'node:util';
import { glob } from 'glob';
import { CreateTaskResultSchema } from '@modelcontextprotocol/sdk/types.js';
import { writeSmokeConfig, type SmokeResult } from '../../tests/helpers/mcp-stdio-smoke.js';
import { buildSyntheticSmokeWorkspace } from '../../tests/helpers/smoke-fixture.js';
import { checkAssertion, matchingItems, resolvePath, type ObservedCall } from './assertions.js';
import {
  findUserRoot,
  locateCorpus,
  pinCorpus,
  warmCorpusFiles,
  type CorpusPin,
  type LocatedCorpus,
} from './corpus.js';
import { addFiller, touchFiller } from './filler.js';
import {
  CallFailure,
  launchBenchServer,
  sourceServerSpec,
  type BenchServer,
  type CallFailureKind,
  type ServerSpec,
} from './server.js';
import {
  caseFileSchema,
  corpusFileSchema,
  type BenchCase,
  type CallCase,
  type Corpus,
  type Machine,
  type Surface,
  type SweepCase,
} from './schema.js';

export const BENCH_ROOT = path.resolve(import.meta.dirname, '..', '..', 'bench');
const run = promisify(execFile);

export interface CaseResult {
  id: string;
  surface: Surface;
  corpus: string;
  problem?: number;
  title: string;
  tool: string;
  /**
   * `failed`: the server answered and the answer was wrong. `error`: no usable answer (timeout,
   * crash, protocol error). `unavailable`: the corpus is not installed, or the server does not
   * serve the tool (`notServed`).
   */
  outcome: 'passed' | 'failed' | 'unavailable' | 'error';
  /** The server does not list this tool, so the case was not run (not a failure). */
  notServed?: boolean;
  /** Why an `error` outcome has no answer. */
  errorKind?: CallFailureKind;
  /** Order in which the case ran on this server, from 0. */
  seq?: number;
  /** Time of the first call of the case, which is the cold call of its tool when it ran first. */
  firstCallMs?: number;
  /** On a large mod: the second call with nothing changed in between. */
  unchangedMs?: number;
  /** Memory of the server's process tree right after the case, in bytes. */
  rssBytes?: number;
  /** Passed on the inline result alone, without reading an artifact. */
  inline: boolean;
  failures: string[];
  milliseconds: number[];
  /** The case's samples from the rerun of a case that was slower than its baseline. */
  rerunMilliseconds?: number[];
  /** A `cold` case measures the first touch after the server starts. */
  timing?: 'cold' | 'warm' | 'any';
  budgetMs?: number;
  structuredBytes: number;
  resultStatus?: string;
  resultCode?: string;
  falsePositives?: number;
  files?: number;
  falsePositiveCodes?: Record<string, number>;
  examples?: string[];
}

export interface ServerFigures {
  label: string;
  description: string;
  toolCount: number;
  /** Tools of the suite that this server does not list. */
  notServed: string[];
  /** Process start to the `initialize` answer, then to the `tools/list` answer. */
  initializeMs: number;
  toolsListMs: number;
  /** Memory of the process tree one second after start-up, with nothing called. */
  idleBytes?: number;
  /** Largest tree size seen between calls, and the largest per-process peaks the system reports. */
  peakSampledBytes?: number;
  peakReportedBytes?: number;
  /** Times the server stopped and was started again during the run. */
  restarts: number;
}

export interface RunResult {
  suite: string;
  startedAt: string;
  durationMs: number;
  platform: string;
  node: string;
  toolsCommit?: string;
  machine: Machine;
  server?: ServerFigures;
  corpora: CorpusPin[];
  /** What the warm-up pass read into the file cache before any case was timed. */
  warmUp?: { files: number; bytes: number; skipped: number; milliseconds: number };
  /** Free memory when the run started; little of it means the file cache had little room. */
  freeMemoryGb?: number;
  cases: CaseResult[];
}

export interface RunOptions {
  suite: 'synthetic' | 'real';
  /** Only these corpora; all of the suite's when absent. */
  corpora?: string[];
  /** Only cases whose id contains one of these strings. */
  filter?: string[];
  /** Only the cases with exactly these ids, for example the rerun of slow cases. */
  ids?: string[];
  /** Only the cases of these tools (`hoi4.` included). */
  tools?: string[];
  /** Adds this many files to the main synthetic mod, and changes one before each repeated call. */
  filler?: number;
  /** The server to drive; this checkout's TypeScript server when absent. */
  server?: ServerSpec;
  /** Calls a case at least this many times (a warm sample), whatever the case file says. */
  repeat?: number;
  /** Treat every case that is not `cold` as `warm`: one unmeasured call, then the repeats. */
  forceWarm?: boolean;
  /** No answer within this time is a timeout, not a wrong result. */
  callTimeoutMs?: number;
  /** Read every corpus file the tools read once before timing, so a cold disk is not measured. */
  warmUp?: boolean;
  temporaryRoot: string;
  hashContent: boolean;
  /** Where per-file content digests are kept between runs. */
  hashCacheDirectory?: string;
  /** Write each call's structured result here, for writing and debugging cases. */
  dumpDirectory?: string;
  log?: (line: string) => void;
}

export async function loadCorpora(): Promise<Corpus[]> {
  const file = corpusFileSchema.parse(
    JSON.parse(await readFile(path.join(BENCH_ROOT, 'corpus.json'), 'utf8')),
  );
  return file.corpora;
}

export async function loadCases(): Promise<BenchCase[]> {
  const directory = path.join(BENCH_ROOT, 'cases');
  const cases: BenchCase[] = [];
  for (const name of (await readdir(directory)).filter((entry) => entry.endsWith('.json')).sort()) {
    const parsed = caseFileSchema.safeParse(
      JSON.parse(await readFile(path.join(directory, name), 'utf8')),
    );
    if (!parsed.success)
      throw new Error(
        `bench/cases/${name}: ${parsed.error.issues.map((issue) => `${issue.path.join('.')}: ${issue.message}`).join('; ')}`,
      );
    cases.push(...parsed.data.cases);
  }
  const seen = new Set<string>();
  for (const benchCase of cases) {
    if (seen.has(benchCase.id)) throw new Error(`Duplicate benchmark case id ${benchCase.id}`);
    seen.add(benchCase.id);
  }
  return cases;
}

function percentile(values: number[], fraction: number): number {
  const sorted = [...values].sort((left, right) => left - right);
  return sorted[Math.min(sorted.length - 1, Math.ceil(fraction * sorted.length) - 1)] ?? 0;
}

/** The p95 of the first pass alone, before any rerun. */
export function firstPassLatency(result: CaseResult): number | undefined {
  if (result.milliseconds.length === 0) return undefined;
  return percentile(result.milliseconds, 0.95);
}

/**
 * The p95 a case is judged on: the warm repeats when there are any, else the only call. A case
 * that was rerun is judged on the faster pass, so it counts as slower only when both were slow.
 */
export function caseLatency(result: CaseResult): number | undefined {
  const first = firstPassLatency(result);
  const rerun =
    result.rerunMilliseconds === undefined || result.rerunMilliseconds.length === 0
      ? undefined
      : percentile(result.rerunMilliseconds, 0.95);
  if (first === undefined) return rerun;
  return rerun === undefined ? first : Math.min(first, rerun);
}

async function readArtifact(
  server: BenchServer,
  structured: unknown,
  prefix: string,
): Promise<unknown> {
  const artifacts =
    (structured as { artifacts?: Array<{ uri: string; name: string; mimeType: string }> })
      .artifacts ?? [];
  const artifact = artifacts.find(({ name }) => name.startsWith(prefix));
  if (artifact === undefined) return undefined;
  const read = await server.client.readResource({ uri: artifact.uri });
  const text = read.contents
    .map((content) => ('text' in content && typeof content.text === 'string' ? content.text : ''))
    .join('');
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return text;
  }
}

function textField(structured: unknown, key: string): string {
  const value = (structured as Record<string, unknown>)[key];
  return typeof value === 'string' ? value : '';
}

function observed(result: Awaited<ReturnType<BenchServer['call']>>): ObservedCall {
  return {
    structured: result.structured,
    text: result.text,
    isError: result.isError,
    structuredBytes: result.structuredBytes,
    milliseconds: result.milliseconds,
  };
}

interface CallContext {
  /** Calls of a case at least this often. */
  repeat: number;
  forceWarm: boolean;
  dumpDirectory?: string;
  /** Changes one file of the workspace before a repeated call. */
  change?: () => Promise<void>;
}

async function dumpCall(
  context: CallContext,
  name: string,
  result: Awaited<ReturnType<BenchServer['call']>>,
): Promise<void> {
  if (context.dumpDirectory === undefined) return;
  await mkdir(context.dumpDirectory, { recursive: true });
  await writeFile(
    path.join(context.dumpDirectory, `${name}.json`),
    `${JSON.stringify({ text: result.text, structured: result.structured }, null, 2)}\n`,
  );
}

async function waitForJob(server: BenchServer, taskId: string): Promise<void> {
  const deadline = Date.now() + 120_000;
  for (;;) {
    const task = await server.client.experimental.tasks.getTask(taskId);
    if (task.status === 'completed') return;
    if (task.status === 'failed' || task.status === 'cancelled')
      throw new Error(`the setup job ended as ${task.status}`);
    if (Date.now() > deadline) throw new Error('the setup job did not finish in 120 s');
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
}

/**
 * Starts a background job the way an agent does (a native task) and returns its job id, so the
 * job tools can be measured on a job that exists. The setup call is not timed.
 */
async function startJob(
  server: BenchServer,
  workspaceId: string,
  setup: NonNullable<CallCase['setupJob']>,
): Promise<string> {
  const created = await server.client.request(
    {
      method: 'tools/call',
      params: { name: setup.tool, arguments: { workspaceId, ...setup.arguments } },
    },
    CreateTaskResultSchema,
    { task: { ttl: 120_000 } },
  );
  const jobId = /job_[a-f0-9]{64}/u.exec(created.task.taskId)?.[0];
  if (jobId === undefined) throw new Error(`task id ${created.task.taskId} carries no job id`);
  await waitForJob(server, created.task.taskId);
  return jobId;
}

function substituteVariables(value: unknown, variables: Record<string, string>): unknown {
  if (typeof value === 'string')
    return Object.entries(variables).reduce(
      (text, [name, replacement]) => text.replaceAll(`{${name}}`, replacement),
      value,
    );
  if (Array.isArray(value)) return value.map((item) => substituteVariables(item, variables));
  if (typeof value === 'object' && value !== null)
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [key, substituteVariables(item, variables)]),
    );
  return value;
}

/** Makes the setup call of a case and reads its bound variables from the answer. */
async function runSetupCall(
  server: BenchServer,
  workspaceId: string,
  setup: NonNullable<CallCase['setupCall']>,
): Promise<Record<string, string>> {
  const answer = await server.call(setup.tool, 'setup', { workspaceId, ...setup.arguments });
  const variables: Record<string, string> = {};
  for (const [name, valuePath] of Object.entries(setup.bind)) {
    const value = resolvePath(answer.structured, valuePath).values[0];
    if (typeof value !== 'string') throw new Error(`setup: ${valuePath} is not a string`);
    variables[name] = value;
  }
  return variables;
}

async function runCall(
  server: BenchServer,
  benchCase: CallCase,
  workspaceId: string,
  context: CallContext,
): Promise<CaseResult> {
  let args: Record<string, unknown> = { workspaceId, ...benchCase.arguments };
  const milliseconds: number[] = [];
  const timing =
    context.forceWarm && benchCase.timing !== 'cold' && benchCase.repeatCap !== 1
      ? ('warm' as const)
      : benchCase.timing;
  const base: CaseResult = {
    id: benchCase.id,
    surface: benchCase.surface,
    corpus: benchCase.corpus,
    ...(benchCase.problem === undefined ? {} : { problem: benchCase.problem }),
    title: benchCase.title,
    tool: benchCase.tool,
    outcome: 'failed',
    inline: false,
    failures: [],
    milliseconds,
    timing,
    ...(benchCase.budgetMs === undefined ? {} : { budgetMs: benchCase.budgetMs }),
    structuredBytes: 0,
  };
  let result: SmokeResult | undefined;
  let firstCallMs: number | undefined;
  let unchangedMs: number | undefined;
  try {
    const variables: Record<string, string> = {};
    if (benchCase.setupJob !== undefined)
      variables.jobId = await startJob(server, workspaceId, benchCase.setupJob);
    if (benchCase.setupCall !== undefined)
      Object.assign(variables, await runSetupCall(server, workspaceId, benchCase.setupCall));
    if (Object.keys(variables).length > 0)
      args = substituteVariables(args, variables) as Record<string, unknown>;
    // A warm case is called once before it is measured; a cold one is measured on first touch.
    if (timing === 'warm') {
      const warmUp = await server.call(benchCase.tool, benchCase.id, args);
      firstCallMs = warmUp.milliseconds;
      if (context.change !== undefined) {
        await dumpCall(context, `${benchCase.id}.first`, warmUp);
        const unchanged = await server.call(benchCase.tool, benchCase.id, args);
        unchangedMs = unchanged.milliseconds;
        await dumpCall(context, `${benchCase.id}.unchanged`, unchanged);
      }
    }
    const times = Math.min(
      benchCase.repeatCap ?? Number.POSITIVE_INFINITY,
      Math.max(benchCase.repeat, context.repeat),
    );
    for (let attempt = 0; attempt < times; attempt++) {
      if (firstCallMs !== undefined) await context.change?.();
      result = await server.call(benchCase.tool, benchCase.id, args);
      milliseconds.push(result.milliseconds);
      firstCallMs ??= result.milliseconds;
    }
  } catch (error) {
    const kind: CallFailureKind = error instanceof CallFailure ? error.kind : 'protocol';
    return {
      ...base,
      outcome: 'error',
      errorKind: kind,
      ...(firstCallMs === undefined ? {} : { firstCallMs }),
      failures: [`${kind}: ${error instanceof Error ? error.message : String(error)}`],
    };
  }
  if (result === undefined) return { ...base, outcome: 'error', failures: ['no call was made'] };
  const call = observed(result);
  await dumpCall(
    context,
    context.change === undefined ? benchCase.id : `${benchCase.id}.changed`,
    result,
  );
  const failures: string[] = [];
  let usedArtifact = false;
  for (const assertion of benchCase.expect) {
    let target = call;
    if (assertion.artifact !== undefined) {
      usedArtifact = true;
      let content: unknown;
      try {
        content = await readArtifact(server, call.structured, assertion.artifact);
      } catch (error) {
        failures.push(
          `artifact ${assertion.artifact}* could not be read: ${error instanceof Error ? error.message : String(error)}`,
        );
        continue;
      }
      if (content === undefined) {
        failures.push(`no artifact named ${assertion.artifact}*`);
        continue;
      }
      target = { ...call, structured: content };
    }
    const failure = checkAssertion(assertion, target);
    if (failure !== null) failures.push(failure);
  }
  return {
    ...base,
    outcome: failures.length === 0 ? 'passed' : 'failed',
    inline: failures.length === 0 && !usedArtifact,
    failures,
    ...(firstCallMs === undefined ? {} : { firstCallMs }),
    ...(unchangedMs === undefined ? {} : { unchangedMs }),
    structuredBytes: call.structuredBytes,
    resultStatus: textField(call.structured, 'status'),
    resultCode: textField(call.structured, 'code'),
  };
}

/** Sorted matches of the globs, thinned evenly to `limit` so a sweep stays a fixed sample. */
export async function sweepFiles(root: string, benchCase: SweepCase): Promise<string[]> {
  const matches = new Set<string>();
  for (const pattern of benchCase.files)
    for (const file of await glob(pattern, {
      cwd: root,
      nodir: true,
      posix: true,
      dot: false,
      ignore: benchCase.exclude,
    }))
      matches.add(file.replaceAll('\\', '/'));
  const sorted = [...matches].sort();
  if (benchCase.limit === undefined || sorted.length <= benchCase.limit) return sorted;
  const step = sorted.length / benchCase.limit;
  return Array.from({ length: benchCase.limit }, (_, index) => sorted[Math.floor(index * step)]!);
}

function substitute(value: unknown, file: string): unknown {
  if (typeof value === 'string') return value.replaceAll('{path}', file);
  if (Array.isArray(value)) return value.map((item) => substitute(item, file));
  if (typeof value === 'object' && value !== null)
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [key, substitute(item, file)]),
    );
  return value;
}

async function runSweep(
  server: BenchServer,
  benchCase: SweepCase,
  workspaceId: string,
  root: string,
  log: (line: string) => void,
): Promise<CaseResult> {
  const files = await sweepFiles(root, benchCase);
  const milliseconds: number[] = [];
  const codes: Record<string, number> = {};
  const examples: string[] = [];
  const failures: string[] = [];
  let falsePositives = 0;
  for (const [index, file] of files.entries()) {
    if (index % 100 === 0) log(`  ${benchCase.id}: ${index}/${files.length}`);
    let result;
    try {
      result = await server.call(benchCase.tool, benchCase.id, {
        workspaceId,
        ...(substitute(benchCase.arguments, file) as Record<string, unknown>),
      });
    } catch (error) {
      failures.push(`${file}: ${error instanceof Error ? error.message : String(error)}`);
      continue;
    }
    milliseconds.push(result.milliseconds);
    if (result.isError) {
      failures.push(`${file}: tool error ${result.structured.code}`);
      continue;
    }
    const items = matchingItems(
      result.structured,
      benchCase.falsePositives.path,
      benchCase.falsePositives.where,
    ).filter(
      (item) =>
        !benchCase.knownErrors.some(
          (known) => known.file === file && known.line === item.line && known.code === item.code,
        ),
    );
    falsePositives += items.length;
    for (const item of items) {
      const code = typeof item.code === 'string' ? item.code : 'UNKNOWN';
      codes[code] = (codes[code] ?? 0) + 1;
      if (examples.length < 20)
        examples.push(
          `${file}${typeof item.line === 'number' ? `:${item.line}` : ''} ${code}${typeof item.command === 'string' ? ` (${item.command})` : ''}`,
        );
    }
  }
  return {
    id: benchCase.id,
    surface: benchCase.surface,
    corpus: benchCase.corpus,
    ...(benchCase.problem === undefined ? {} : { problem: benchCase.problem }),
    title: benchCase.title,
    tool: benchCase.tool,
    outcome: falsePositives === 0 && failures.length === 0 ? 'passed' : 'failed',
    inline: falsePositives === 0 && failures.length === 0,
    failures: [
      ...failures.slice(0, 20),
      ...(falsePositives > 0 ? [`${falsePositives} false positives`] : []),
    ],
    milliseconds,
    structuredBytes: 0,
    falsePositives,
    files: files.length,
    falsePositiveCodes: codes,
    examples,
  };
}

/** Latency depends on the machine, so every run names it and the engine binary it used. */
export async function describeMachine(): Promise<Machine> {
  const cpus = os.cpus();
  const engine = process.env.HOI4_ENGINE;
  let engineSha256: string | undefined;
  if (engine !== undefined && engine !== '') {
    try {
      engineSha256 = createHash('sha256')
        .update(await readFile(engine))
        .digest('hex');
    } catch {
      engineSha256 = undefined;
    }
  }
  return {
    platform: `${process.platform}-${process.arch}`,
    cpu: cpus[0]?.model.trim() ?? 'unknown',
    cores: Math.max(1, cpus.length),
    memoryGb: Math.round(os.totalmem() / 1024 ** 3),
    node: process.version,
    ...(engineSha256 === undefined ? {} : { engineSha256 }),
  };
}

async function gitHead(): Promise<string | undefined> {
  try {
    const { stdout } = await run('git', [
      '-C',
      path.resolve(BENCH_ROOT, '..'),
      'rev-parse',
      'HEAD',
    ]);
    return stdout.trim();
  } catch {
    return undefined;
  }
}

/**
 * The workspaces beside the main synthetic one: a generated-world mod for the map tools, and one
 * throw-away copy each of the focus and GUI fixtures for the rewrite tools. The fixtures are the
 * project's own, the same the stdio smoke suite uses.
 */
async function prepareSyntheticExtra(
  id: string,
  temporaryRoot: string,
): Promise<{ mod: string; game?: string; dependency?: string }> {
  const fixtures = path.join(BENCH_ROOT, '..', 'fixtures');
  const folder = path.join(temporaryRoot, id);
  if (id === 'synthetic_world') {
    // The map acceptance fixture: files spread over the mod, a dependency and the game.
    const [mod, game, dependency] = ['mod', 'game', 'dependency'].map((name) =>
      path.join(folder, name),
    ) as [string, string, string];
    for (const [target, name] of [
      [mod, 'mod'],
      [game, 'game'],
      [dependency, 'dependency'],
    ] as const)
      await cp(path.join(fixtures, 'map', 'roots', name), target, { recursive: true });
    return { mod, game, dependency };
  }
  if (id === 'synthetic_new_world') {
    // An empty mod over the fixture game, for previewing a generated world.
    const mod = path.join(folder, 'mod');
    const game = path.join(folder, 'game');
    await cp(path.join(fixtures, 'map', 'roots', 'game'), game, { recursive: true });
    await mkdir(mod, { recursive: true });
    await writeFile(path.join(mod, 'descriptor.mod'), 'name="Benchmark world"\n');
    return { mod, game };
  }
  const source = { synthetic_focus_copy: 'focus', synthetic_gui_copy: 'gui' }[id];
  if (source === undefined) throw new Error(`No builder for the synthetic corpus ${id}`);
  const mod = path.join(folder, 'mod');
  await cp(path.join(fixtures, source, 'workspace'), mod, { recursive: true });
  return { mod };
}

/** Builds the synthetic corpus: the CI smoke workspace plus the hand-written regression mod. */
async function prepareSynthetic(temporaryRoot: string): Promise<{
  mod: string;
  game: string;
  userRoot: string;
}> {
  const built = await buildSyntheticSmokeWorkspace(path.join(temporaryRoot, 'synthetic'));
  await cp(path.join(BENCH_ROOT, 'fixtures', 'synthetic'), built.mod, {
    recursive: true,
    force: true,
  });
  return built;
}

export async function runSuite(options: RunOptions): Promise<RunResult> {
  const log = options.log ?? (() => undefined);
  const started = Date.now();
  const freeMemoryGb = Math.round((os.freemem() / 1024 ** 3) * 10) / 10;
  const corpora = (await loadCorpora()).filter(
    (corpus) =>
      (options.suite === 'synthetic') === (corpus.kind === 'synthetic') &&
      (options.corpora === undefined || options.corpora.includes(corpus.id)),
  );
  const cases = (await loadCases()).filter(
    (benchCase) =>
      corpora.some(({ id }) => id === benchCase.corpus) &&
      (options.filter === undefined ||
        options.filter.some((part) => benchCase.id.includes(part))) &&
      (options.ids === undefined || options.ids.includes(benchCase.id)) &&
      (options.tools === undefined || options.tools.includes(benchCase.tool)),
  );
  const located: LocatedCorpus[] = [];
  const workspaces: Array<Record<string, unknown>> = [];
  const extra: Record<string, unknown> = {};
  const roots = new Map<string, string>();
  for (const corpus of corpora) {
    if (corpus.kind === 'synthetic' && corpus.id !== 'synthetic') {
      const built = await prepareSyntheticExtra(corpus.id, options.temporaryRoot);
      workspaces.push({
        id: corpus.id,
        name: corpus.name,
        root: built.mod,
        ...(built.game === undefined ? {} : { gameRoot: built.game, includeGameDlc: false }),
        ...(built.dependency === undefined ? {} : { dependencyRoots: [built.dependency] }),
      });
      roots.set(corpus.id, built.mod);
      located.push({ corpus, root: built.mod });
      continue;
    }
    if (corpus.kind === 'synthetic') {
      const built = await prepareSynthetic(options.temporaryRoot);
      if (options.filler !== undefined) {
        log(`adding ${options.filler} files`);
        await addFiller(built.mod, options.filler);
      }
      workspaces.push({
        id: corpus.id,
        name: corpus.name,
        root: built.mod,
        gameRoot: built.game,
        includeGameDlc: false,
      });
      extra.gameUserRoot = built.userRoot;
      roots.set(corpus.id, built.mod);
      located.push({ corpus, root: built.mod });
      continue;
    }
    const found = await locateCorpus(corpus);
    located.push(found);
    if (found.root === undefined) continue;
    if (corpus.kind === 'game') {
      const emptyMod = path.join(options.temporaryRoot, 'vanilla-mod');
      await mkdir(emptyMod, { recursive: true });
      await writeFile(path.join(emptyMod, 'descriptor.mod'), 'name="Benchmark vanilla"\n');
      workspaces.push({ id: corpus.id, name: corpus.name, root: emptyMod, gameRoot: found.root });
      roots.set(corpus.id, found.root);
    } else {
      const game = located.find(({ corpus: other }) => other.kind === 'game')?.root;
      workspaces.push({
        id: corpus.id,
        name: corpus.name,
        root: found.root,
        ...(game === undefined ? {} : { gameRoot: game }),
      });
      roots.set(corpus.id, found.root);
    }
  }
  if (options.suite === 'real') {
    const userRoot = await findUserRoot();
    if (userRoot !== undefined) extra.gameUserRoot = userRoot;
  }
  const pins: CorpusPin[] = [];
  for (const entry of located) {
    log(`pinning ${entry.corpus.id}`);
    pins.push(
      await pinCorpus(
        entry,
        options.hashContent && entry.corpus.kind !== 'synthetic',
        options.hashCacheDirectory,
      ),
    );
  }
  let warmUp: RunResult['warmUp'];
  if (options.warmUp === true) {
    const warmStarted = Date.now();
    let files = 0;
    let bytes = 0;
    let skipped = 0;
    for (const entry of located) {
      if (entry.root === undefined || entry.corpus.kind === 'synthetic') continue;
      log(`warming the file cache for ${entry.corpus.id}`);
      const warmed = await warmCorpusFiles(entry.root);
      files += warmed.files;
      bytes += warmed.bytes;
      skipped += warmed.skipped;
    }
    warmUp = { files, bytes, skipped, milliseconds: Date.now() - warmStarted };
  }
  const results: CaseResult[] = [];
  const unavailable = new Map(
    located
      .filter(({ unavailable }) => unavailable !== undefined)
      .map((entry) => [entry.corpus.id, entry.unavailable!]),
  );
  for (const benchCase of cases)
    if (unavailable.has(benchCase.corpus))
      results.push({
        id: benchCase.id,
        surface: benchCase.surface,
        corpus: benchCase.corpus,
        title: benchCase.title,
        tool: benchCase.tool,
        outcome: 'unavailable',
        inline: false,
        failures: [unavailable.get(benchCase.corpus)!],
        milliseconds: [],
        structuredBytes: 0,
      });
  const runnable = cases.filter((benchCase) => !unavailable.has(benchCase.corpus));
  let serverFigures: ServerFigures | undefined;
  if (runnable.length > 0) {
    const spec = options.server ?? sourceServerSpec();
    const config = await writeSmokeConfig(
      path.join(options.temporaryRoot, 'config'),
      workspaces,
      extra,
    );
    const callTimeoutMs = options.callTimeoutMs ?? 600_000;
    let round = 0;
    const largeMod = options.filler === undefined ? undefined : roots.get('synthetic');
    const context: CallContext = {
      repeat: options.repeat ?? 1,
      forceWarm: options.forceWarm === true,
      ...(options.dumpDirectory === undefined ? {} : { dumpDirectory: options.dumpDirectory }),
      ...(largeMod === undefined ? {} : { change: () => touchFiller(largeMod, ++round) }),
    };
    const start = async (): Promise<BenchServer> =>
      launchBenchServer(spec, config, { callTimeoutMs });
    let server = await start();
    let restarts = 0;
    const suiteTools = [...new Set(runnable.map(({ tool }) => tool))].sort();
    let notServed = suiteTools.filter((tool) => !server.toolNames.includes(tool));
    // Let start-up work settle before the idle reading, which is what a user's open session costs.
    await new Promise((resolve) => setTimeout(resolve, 1000));
    const idle = await server.memory();
    const figures: ServerFigures = {
      label: spec.label,
      description: spec.description,
      toolCount: server.toolNames.length,
      notServed,
      initializeMs: server.initializeMs,
      toolsListMs: server.toolsListMs,
      ...(idle === undefined ? {} : { idleBytes: idle.currentBytes }),
      restarts: 0,
    };
    const track = (sample: Awaited<ReturnType<BenchServer['memory']>>): void => {
      if (sample === undefined) return;
      figures.peakSampledBytes = Math.max(figures.peakSampledBytes ?? 0, sample.currentBytes);
      if (sample.peakBytes !== undefined)
        figures.peakReportedBytes = Math.max(figures.peakReportedBytes ?? 0, sample.peakBytes);
    };
    track(idle);
    try {
      // Cold cases measure the first touch of a corpus, so they run before everything else.
      const ordered = [
        ...runnable.filter((benchCase) => benchCase.kind === 'call' && benchCase.timing === 'cold'),
        ...runnable.filter(
          (benchCase) => !(benchCase.kind === 'call' && benchCase.timing === 'cold'),
        ),
      ];
      for (const [seq, benchCase] of ordered.entries()) {
        log(benchCase.id);
        if (notServed.includes(benchCase.tool)) {
          results.push({
            id: benchCase.id,
            surface: benchCase.surface,
            corpus: benchCase.corpus,
            title: benchCase.title,
            tool: benchCase.tool,
            outcome: 'unavailable',
            notServed: true,
            inline: false,
            failures: [`${spec.label} does not serve ${benchCase.tool}`],
            milliseconds: [],
            structuredBytes: 0,
            seq,
          });
          log('  not served');
          continue;
        }
        if (server.crashed()) {
          // A server that stopped is started again, so one crash costs one case and not the run.
          await server.close();
          server = await start();
          restarts++;
          figures.restarts = restarts;
          notServed = suiteTools.filter((tool) => !server.toolNames.includes(tool));
        }
        const result =
          benchCase.kind === 'sweep'
            ? await runSweep(server, benchCase, benchCase.corpus, roots.get(benchCase.corpus)!, log)
            : await runCall(server, benchCase, benchCase.corpus, context);
        const sample = await server.memory();
        track(sample);
        results.push({
          ...result,
          seq,
          ...(sample === undefined ? {} : { rssBytes: sample.currentBytes }),
        });
        log(
          `  ${result.outcome} ${result.milliseconds.join(',')} ms${result.failures.length > 0 ? ` - ${result.failures[0]}` : ''}`,
        );
      }
    } finally {
      await server.close();
    }
    serverFigures = figures;
  }
  const order = new Map(cases.map((benchCase, index) => [benchCase.id, index]));
  results.sort((left, right) => (order.get(left.id) ?? 0) - (order.get(right.id) ?? 0));
  const toolsCommit = await gitHead();
  return {
    suite: options.suite,
    startedAt: new Date(started).toISOString(),
    durationMs: Date.now() - started,
    platform: `${process.platform}-${process.arch}`,
    node: process.version,
    ...(toolsCommit === undefined ? {} : { toolsCommit }),
    machine: await describeMachine(),
    ...(serverFigures === undefined ? {} : { server: serverFigures }),
    corpora: pins,
    freeMemoryGb,
    ...(warmUp === undefined ? {} : { warmUp }),
    cases: results,
  };
}
