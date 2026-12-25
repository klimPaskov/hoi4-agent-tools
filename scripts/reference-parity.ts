import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { parseArgs } from 'node:util';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { callEngineOperation } from '../src/hoi4_agent_tools/core/engine-operation.js';
import { operationResultSchema } from '../src/hoi4_agent_tools/core/operation-result.js';
import { replaceSharedResidentEngine } from '../src/hoi4_agent_tools/core/resident-engine.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import { ReferenceService } from '../src/hoi4_agent_tools/reference/service.js';
import {
  referenceContextRequestSchema,
  referenceReadRequestSchema,
  referenceSearchRequestSchema,
} from '../src/hoi4_agent_tools/schemas/reference.js';
import { locateCorpus } from './bench/corpus.js';
import { corpusFileSchema } from './bench/schema.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'reference-parity' });

/**
 * Parity check for `hoi4.reference_search`, `reference_read` and `reference_context` (D-341). On
 * each workspace it runs the TypeScript `ReferenceService` and the engine operation
 * `tool.reference_*` on the same requests and diffs the whole `data` of the answers: the ranked
 * hits and their order, snippets, coverage, the sections `reference_read` returns for every hit of
 * every query, and the context cards. Queries are a fixed list of command, trigger and question
 * shapes, plus the headings of the first hits.
 *
 *   npx tsx scripts/reference-parity.ts [--config FILE] [--corpus vanilla,zin] [--out FILE]
 *
 * The engine is `HOI4_ENGINE` or the package's bundled binary. Exit status 1 when anything differs.
 */

const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    out: { type: 'string' },
    'max-reads': { type: 'string', default: '60' },
    'max-diffs': { type: 'string', default: '12' },
  },
});

function defaultConfigPath(): string {
  const appData = process.env.APPDATA ?? path.join(os.homedir(), 'AppData', 'Roaming');
  return process.platform === 'win32'
    ? path.join(appData, 'hoi4-agent-tools', 'config.json')
    : path.join(os.homedir(), '.config', 'hoi4-agent-tools', 'config.json');
}

const QUERIES = [
  'add_political_power',
  'every_owned_state',
  'has_country_flag',
  'how do I give a country a national spirit',
  'create_unit',
  'scripted effect with parameters',
  'on_actions daily',
  'focus tree prerequisite mutually exclusive',
  'event option trigger hidden',
  'ai_will_do factor',
  'set_variable',
  'localisation color codes',
  'gui container type',
  'state resources',
  'country_event',
  'limit',
  'NOT',
  'allowed',
  'add_ideas',
  'division template',
  'hidden effect',
  'for_each_scope_loop',
  'scope to ROOT',
  'trigger_tooltip',
  'what is the difference between OR and AND',
];
const CONTEXT = [
  { surface: 'event' as const },
  { surface: 'decision' as const },
  { surface: 'idea' as const },
  { surface: 'focus' as const, question: 'cancel a focus when a war starts' },
  { surface: 'technology' as const },
  { surface: 'gui' as const, question: 'button click effect' },
  { surface: 'map' as const },
  { surface: 'localisation' as const, question: 'variables in text' },
  { surface: 'ai' as const },
  { surface: 'general' as const },
];

const maxReads = Number(values['max-reads']);
const maxDiffs = Number(values['max-diffs']);
const serverConfig = JSON.parse(await readFile(values.config ?? defaultConfigPath(), 'utf8')) as {
  gameRoot?: string;
  modRoots?: string[];
  docsRoot?: string;
};

const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile(path.join('bench', 'corpus.json'), 'utf8')))
  .corpora.filter(({ kind }) => kind !== 'synthetic')
  .filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

function sorted(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(sorted);
  if (value !== null && typeof value === 'object')
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>)
        .filter(([, member]) => member !== undefined)
        .map(([key, member]) => [key, sorted(member)]),
    );
  return value;
}

/** The first JSON path at which two values differ, with both values clipped. */
function firstDifference(left: unknown, right: unknown, at = '$'): string | undefined {
  if (JSON.stringify(left) === JSON.stringify(right)) return undefined;
  if (Array.isArray(left) && Array.isArray(right)) {
    if (left.length !== right.length) return `${at}: length ${left.length} vs ${right.length}`;
    for (let index = 0; index < left.length; index += 1) {
      const inner = firstDifference(left[index], right[index], `${at}[${index}]`);
      if (inner !== undefined) return inner;
    }
  }
  if (
    left !== null &&
    right !== null &&
    typeof left === 'object' &&
    typeof right === 'object' &&
    !Array.isArray(left) &&
    !Array.isArray(right)
  ) {
    const keys = new Set([...Object.keys(left), ...Object.keys(right)]);
    for (const key of [...keys].sort()) {
      const inner = firstDifference(
        (left as Record<string, unknown>)[key],
        (right as Record<string, unknown>)[key],
        `${at}.${key}`,
      );
      if (inner !== undefined) return inner;
    }
  }
  const clip = (value: unknown) =>
    (value === undefined ? 'absent' : JSON.stringify(value)).slice(0, 160);
  return `${at}: ${clip(left)} vs ${clip(right)}`;
}

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-reference-parity-'));
const report: Record<string, unknown> = {};
let differs = false as boolean;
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
      root = path.join(temporary, `${corpus.id}-mod`);
      await mkdir(root, { recursive: true });
      await writeFile(path.join(root, 'descriptor.mod'), 'name="Parity vanilla"\n');
    }
    const resolver = await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(temporary, 'state', corpus.id),
        ...(serverConfig.docsRoot === undefined ? {} : { docsRoot: serverConfig.docsRoot }),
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
    const references = new ReferenceService({ docsRoot: resolver.config().docsRoot });
    const ask = async (tool: string, args: Record<string, unknown>) => {
      const started = performance.now();
      const { result } = await callEngineOperation({
        op: `tool.${tool}`,
        body: {
          arguments: args,
          workspace: {
            ...workspace,
            ...(resolver.config().docsRoot === undefined
              ? {}
              : { docsRoot: resolver.config().docsRoot }),
          },
        },
        result: operationResultSchema,
      });
      return { result, milliseconds: performance.now() - started };
    };
    const entry: Record<string, unknown> = {};
    const diffs: Array<Record<string, unknown>> = [];
    const times = { typescript: 0, engine: 0, calls: 0 };
    const compare = async (
      label: string,
      tool: string,
      args: Record<string, unknown>,
      typescript: () => Promise<unknown>,
    ) => {
      const started = performance.now();
      let expected: unknown;
      let failure: string | undefined;
      try {
        expected = sorted(JSON.parse(JSON.stringify(await typescript())));
      } catch (error) {
        failure = (error as { code?: string }).code ?? (error as Error).message;
      }
      times.typescript += performance.now() - started;
      let actual: unknown;
      let actualFailure: string | undefined;
      try {
        const answered = await ask(tool, args);
        times.engine += answered.milliseconds;
        actual = sorted(JSON.parse(JSON.stringify(answered.result.data)));
      } catch (error) {
        actualFailure = (error as { code?: string }).code ?? (error as Error).message;
      }
      times.calls += 1;
      const difference =
        failure !== undefined || actualFailure !== undefined
          ? failure === actualFailure
            ? undefined
            : `refusal ${String(failure)} vs ${String(actualFailure)}`
          : firstDifference(expected, actual);
      if (difference !== undefined) {
        differs = true;
        if (diffs.length < maxDiffs) diffs.push({ label, difference });
      }
      return expected as Record<string, unknown> | undefined;
    };
    const hitsOf = (data: unknown): Array<{ id: string; revision: string; source: string }> =>
      ((data as { hits?: unknown[] } | undefined)?.hits ?? []) as Array<{
        id: string;
        revision: string;
        source: string;
      }>;
    let reads = 0;
    const headings: string[] = [];
    for (const query of QUERIES) {
      const args = referenceSearchRequestSchema.parse({ workspaceId: 'parity', query });
      const data = await compare(`search ${query}`, 'reference_search', args, () =>
        references.searchHits(workspace, args),
      );
      const hits = hitsOf(data);
      for (const hit of hits.slice(0, 2)) {
        const heading = (hit as unknown as { heading?: string }).heading;
        if (heading !== undefined && headings.length < 20) headings.push(heading);
      }
      for (const hit of hits) {
        if (reads >= maxReads) break;
        reads += 1;
        const readArgs = referenceReadRequestSchema.parse({
          workspaceId: 'parity',
          id: hit.id,
          revision: hit.revision,
          source: hit.source,
        });
        await compare(`read ${hit.id}`, 'reference_read', readArgs, () =>
          references.read(workspace, readArgs),
        );
      }
    }
    for (const query of headings) {
      if (query.length < 2) continue;
      const args = referenceSearchRequestSchema.parse({
        workspaceId: 'parity',
        query: query.slice(0, 160),
      });
      await compare(`search ${query}`, 'reference_search', args, () =>
        references.searchHits(workspace, args),
      );
    }
    for (const request of CONTEXT) {
      const args = referenceContextRequestSchema.parse({ workspaceId: 'parity', ...request });
      await compare(
        `context ${request.surface} ${'question' in request ? request.question : ''}`,
        'reference_context',
        args,
        () => references.contextHits(workspace, args),
      );
    }
    void engine;
    entry.calls = times.calls;
    entry.reads = reads;
    entry.typescriptMs = Math.round(times.typescript);
    entry.engineMs = Math.round(times.engine);
    entry.differences = diffs;
    report[corpus.id] = entry;
    process.stderr.write(
      `${corpus.id}: ${times.calls} calls, TypeScript ${Math.round(times.typescript)} ms, engine ${Math.round(times.engine)} ms, ${diffs.length} differences shown\n`,
    );
  }
} finally {
  replaceSharedResidentEngine(undefined);
  await rm(temporary, { recursive: true, force: true });
}
const text = `${JSON.stringify(report, null, 2)}\n`;
if (values.out === undefined) process.stdout.write(text);
else await writeFile(values.out, text);
process.exit(differs ? 1 : 0);
