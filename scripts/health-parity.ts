import { execFileSync } from 'node:child_process';
import { mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { locateEngineBinary } from '../src/hoi4_agent_tools/core/engine-client.js';
import { sharedResidentEngine } from '../src/hoi4_agent_tools/core/resident-engine.js';
import { ServiceError } from '../src/hoi4_agent_tools/core/result.js';
import { WorkspaceResolver, type ResolvedWorkspace } from '../src/hoi4_agent_tools/core/workspace.js';
import { readErrorLog } from '../src/hoi4_agent_tools/reference/error-log.js';
import { explainErrors } from '../src/hoi4_agent_tools/reference/error-explain.js';
import { callHealthTool } from '../src/hoi4_agent_tools/reference/health-ops.js';
import { ReferenceToolService } from '../src/hoi4_agent_tools/reference/operations.js';
import { errorLogRequestSchema } from '../src/hoi4_agent_tools/schemas/mod-tools.js';
import {
  explainErrorRequestSchema,
  modHealthRequestSchema,
  scriptGuardRequestSchema,
} from '../src/hoi4_agent_tools/schemas/modder-tools.js';
import { scriptValidateRequestSchema } from '../src/hoi4_agent_tools/schemas/script-validation.js';
import { locateCorpus } from './bench/corpus.js';
import { corpusFileSchema } from './bench/schema.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';

capEngineMemory({ label: 'health-parity' });

/**
 * Parity check for the health tools (`hoi4.script_validate`, `hoi4.script_guard`,
 * `hoi4.mod_health`, `hoi4.error_log`, `hoi4.explain_error`) between the TypeScript
 * implementations that built the answers before the move and the Rust operations of `hoi4-health`.
 * On the installed game and every corpus of `bench/corpus.json` that has data it runs the same
 * inputs through both and diffs the answers' `data`, leaving out timings.
 *
 *   npx tsx scripts/health-parity.ts [--config FILE] [--corpus vanilla,zin] [--files 60]
 *     [--side both|node|rust] [--out FILE]
 *
 * `--side node` or `--side rust` runs one side only, for the time and memory comparison. The
 * engine is `HOI4_ENGINE` or the package's bundled binary. Exit status 1 when anything differs.
 */
const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    out: { type: 'string' },
    files: { type: 'string', default: '60' },
    side: { type: 'string', default: 'both' },
    'max-samples': { type: 'string', default: '6' },
  },
});

const side = values.side as 'both' | 'node' | 'rust';
const runNode = side !== 'rust';
const runRust = side !== 'node';
const maxFiles = Number(values.files);
const maxSamples = Number(values['max-samples']);

function defaultConfigPath(): string {
  const appData = process.env.APPDATA ?? path.join(os.homedir(), 'AppData', 'Roaming');
  return process.platform === 'win32'
    ? path.join(appData, 'hoi4-agent-tools', 'config.json')
    : path.join(os.homedir(), '.config', 'hoi4-agent-tools', 'config.json');
}

const serverConfig = JSON.parse(await readFile(values.config ?? defaultConfigPath(), 'utf8')) as {
  gameRoot?: string;
  modRoots?: string[];
  gameUserRoot?: string;
};
if (serverConfig.gameRoot !== undefined && process.env.HOI4_GAME_ROOT === undefined)
  process.env.HOI4_GAME_ROOT = serverConfig.gameRoot;
const located = locateEngineBinary();
if (!('path' in located)) {
  process.stderr.write(`${located.message}\n`);
  process.exit(2);
}

/** Timings and sizes never take part in the comparison. */
function stable(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stable);
  if (value !== null && typeof value === 'object')
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>)
        .filter(([key]) => key !== 'ms' && key !== 'durationMs')
        .map(([key, entry]) => [key, stable(entry)]),
    );
  return value;
}

function sameJson(left: unknown, right: unknown): boolean {
  return JSON.stringify(stable(left)) === JSON.stringify(stable(right));
}

/** The first path at which two values differ. */
function firstDifference(left: unknown, right: unknown, at = ''): string | undefined {
  if (JSON.stringify(left) === JSON.stringify(right)) return undefined;
  if (
    left !== null &&
    right !== null &&
    typeof left === 'object' &&
    typeof right === 'object' &&
    Array.isArray(left) === Array.isArray(right)
  ) {
    const keys = new Set([...Object.keys(left), ...Object.keys(right)]);
    for (const key of keys) {
      const found = firstDifference(
        (left as Record<string, unknown>)[key],
        (right as Record<string, unknown>)[key],
        `${at}/${key}`,
      );
      if (found !== undefined) return found;
    }
  }
  return `${at}: ${JSON.stringify(left).slice(0, 200)} <> ${JSON.stringify(right).slice(0, 200)}`;
}

interface Outcome {
  data?: unknown;
  error?: string;
  ms: number;
}

async function attempt(run: () => Promise<unknown>): Promise<Outcome> {
  const started = performance.now();
  try {
    return { data: await run(), ms: Math.round(performance.now() - started) };
  } catch (error) {
    const message =
      error instanceof ServiceError
        ? `${error.code}: ${error.message}`
        : error instanceof Error
          ? error.message
          : String(error);
    return { error: message.slice(0, 300), ms: Math.round(performance.now() - started) };
  }
}

/** Peak working set of the resident engine, in MiB, while it is alive. */
function enginePeakMiB(): number | undefined {
  const child = (sharedResidentEngine() as unknown as { child?: { pid?: number } }).child;
  if (child?.pid === undefined || process.platform !== 'win32') return undefined;
  try {
    const text = execFileSync(
      'powershell',
      ['-NoProfile', '-Command', `(Get-Process -Id ${child.pid}).PeakWorkingSet64`],
      { encoding: 'utf8' },
    );
    return Math.round(Number(text.trim()) / 1048576);
  } catch {
    return undefined;
  }
}

const SCRIPT_FILE =
  /^(?:events|common\/(?:decisions|national_focus|on_actions|scripted_effects|scripted_triggers|ideas))\/.+\.txt$/u;

async function modScriptFiles(root: string): Promise<string[]> {
  const entries = await readdir(root, { recursive: true }).catch(() => []);
  return entries
    .map((entry) => entry.replaceAll('\\', '/'))
    .filter((entry) => SCRIPT_FILE.test(entry))
    .sort();
}

/** Files spread evenly over the sorted list, so each folder is represented. */
function spread<T>(items: readonly T[], count: number): T[] {
  if (items.length <= count) return [...items];
  return Array.from({ length: count }, (_, i) => items[Math.floor((i * items.length) / count)]!);
}

interface Row {
  tool: string;
  input: string;
  equal: boolean;
  node?: Outcome;
  rust?: Outcome;
  difference?: string | undefined;
}

const SNIPPETS: Array<{ source: string; kind?: 'effect' | 'trigger'; scope: string }> = [
  { source: 'add_political_power = 50\nadd_stability = 0.05', kind: 'effect', scope: 'country' },
  { source: 'has_country_flag = x\nNOT = { is_ai = yes }', kind: 'trigger', scope: 'country' },
  { source: 'add_ideas = SOME_MISSING_IDEA\nadd_to_variable = { v = 1 }', scope: 'country' },
  { source: 'invented_command = yes', kind: 'effect', scope: 'country' },
  { source: 'every_owned_state = { limit = { is_core_of = ROOT } add_building_construction = { type = infrastructure level = 1 } }', scope: 'country' },
];

const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile(path.join('bench', 'corpus.json'), 'utf8')))
  .corpora.filter(({ kind }) => kind !== 'synthetic')
  .filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-health-parity-'));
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
    const isGame = corpus.kind === 'game';
    const gameRoot = isGame ? found.root : serverConfig.gameRoot;
    const root = found.root;
    const resolver = await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(temporary, 'state', corpus.id),
        ...(serverConfig.gameUserRoot === undefined ? {} : { gameUserRoot: serverConfig.gameUserRoot }),
        workspaces: [
          {
            id: 'parity',
            name: corpus.name,
            root,
            ...(isGame ? { kind: 'game' } : {}),
            ...(gameRoot === undefined || isGame ? {} : { gameRoot }),
          },
        ],
      }),
    );
    const engine = new CoreEngine(resolver);
    const service = new ReferenceToolService(engine);
    const internals = service as unknown as {
      validateScript(id: string, w: ResolvedWorkspace, r: unknown): Promise<unknown>;
      modHealth(id: string, w: ResolvedWorkspace, r: unknown): Promise<unknown>;
      scriptGuard(id: string, w: ResolvedWorkspace, r: unknown): Promise<unknown>;
    };
    const workspace = resolver.get('parity');
    const rows: Row[] = [];
    const timings: Record<string, { node: number; rust: number; runs: number }> = {};

    const compare = async (
      tool: string,
      input: string,
      node: () => Promise<unknown>,
      args: unknown,
    ): Promise<void> => {
      const left = runNode ? await attempt(node) : undefined;
      const right = runRust
        ? await attempt(async () => {
            const result = await callHealthTool(engine, tool, workspace, args);
            return (result as { data: unknown }).data;
          })
        : undefined;
      const row: Row = { tool, input, equal: true };
      if (left !== undefined) row.node = left;
      if (right !== undefined) row.rust = right;
      if (left !== undefined && right !== undefined) {
        row.equal = left.error === right.error && sameJson(left.data, right.data);
        if (!row.equal)
          row.difference =
            left.error !== right.error
              ? `error ${left.error ?? 'none'} <> ${right.error ?? 'none'}`
              : firstDifference(stable(left.data), stable(right.data));
      }
      const entry = (timings[tool] ??= { node: 0, rust: 0, runs: 0 });
      entry.node += left?.ms ?? 0;
      entry.rust += right?.ms ?? 0;
      entry.runs += 1;
      rows.push(row);
    };

    process.stderr.write(`${corpus.id}: script files\n`);
    const files = isGame ? [] : spread(await modScriptFiles(root), maxFiles);
    for (const file of files) {
      const args = scriptValidateRequestSchema.parse({ workspaceId: 'parity', path: file, limit: 32 });
      await compare('hoi4.script_validate', file, () => internals.validateScript('parity', workspace, args), args);
    }
    for (const snippet of SNIPPETS) {
      const args = scriptValidateRequestSchema.parse({ workspaceId: 'parity', ...snippet, limit: 32 });
      await compare('hoi4.script_validate', snippet.source.slice(0, 40), () => internals.validateScript('parity', workspace, args), args);
    }
    if (!isGame) {
      const closure = scriptValidateRequestSchema.parse({ workspaceId: 'parity', closure: true });
      await compare('hoi4.script_validate', 'closure', () => internals.validateScript('parity', workspace, closure), closure);
      const guardPaths = files.filter((file) => file.startsWith('events/')).slice(0, 12);
      if (guardPaths.length > 0) {
        const guard = scriptGuardRequestSchema.parse({ workspaceId: 'parity', paths: guardPaths });
        await compare('hoi4.script_guard', `${guardPaths.length} event files`, () => internals.scriptGuard('parity', workspace, guard), guard);
      }
      const health = modHealthRequestSchema.parse({ workspaceId: 'parity' });
      await compare('hoi4.mod_health', 'all checks', () => internals.modHealth('parity', workspace, health), health);
    }
    for (const scope of ['mod', 'all'] as const) {
      const log = errorLogRequestSchema.parse({ workspaceId: 'parity', scope, limit: 50 });
      await compare(
        'hoi4.error_log',
        `scope ${scope}`,
        () => readErrorLog(workspace, log, resolver.config().gameUserRoot),
        log,
      );
    }
    const sampleLines = [
      'Unknown effect: add_stabilty',
      '[effect.cpp:123]: Failed to find the scripted effect "my_missing_effect" in country scope',
      '[script_manager.cpp:55]: Duplicate focus id: GER_start',
      'events/my_events.txt:12 Unexpected token }',
    ];
    for (const line of sampleLines) {
      const args = explainErrorRequestSchema.parse({ workspaceId: 'parity', line });
      await compare(
        'hoi4.explain_error',
        line.slice(0, 40),
        async () => {
          const snapshot = await engine.scan('parity', {
            patterns: ['common/scripted_effects/**/*.txt', 'common/scripted_triggers/**/*.txt'],
          });
          const helpers = (kind: string) =>
            new Set(snapshot.index.symbols.filter((s) => s.kind === kind).map(({ id }) => id));
          return explainErrors(args, {
            workspace,
            helpers: { effect: helpers('scripted_effect'), trigger: helpers('scripted_trigger') },
          });
        },
        args,
      );
    }

    const failing = rows.filter(({ equal }) => !equal);
    if (failing.length > 0) differs = true;
    const peak = runRust ? enginePeakMiB() : undefined;
    report[corpus.id] = {
      compared: rows.length,
      differences: failing.length,
      samples: failing.slice(0, maxSamples),
      timingsMs: timings,
      ...(peak === undefined ? {} : { enginePeakMiB: peak }),
      nodeMaxRssMiB: Math.round(process.resourceUsage().maxRSS / 1024),
    };
    process.stderr.write(`${corpus.id}: ${rows.length} compared, ${failing.length} differing\n`);
    engine.releaseScanCaches();
  }
} finally {
  await rm(temporary, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}
const text = `${JSON.stringify(report, null, 2)}\n`;
if (values.out === undefined) process.stdout.write(text);
else {
  await mkdir(path.dirname(path.resolve(values.out)), { recursive: true });
  await writeFile(values.out, text);
}
void stat;
process.exit(differs ? 1 : 0);
