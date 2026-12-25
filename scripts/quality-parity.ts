import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { execFileSync } from 'node:child_process';
import { parseArgs } from 'node:util';
import { z } from 'zod/v4';
import { canonicalJson } from '../src/hoi4_agent_tools/core/canonical.js';
import { serverConfigurationSchema } from '../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../src/hoi4_agent_tools/core/engine.js';
import { locateEngineBinary } from '../src/hoi4_agent_tools/core/engine-client.js';
import { callEngineOperation } from '../src/hoi4_agent_tools/core/engine-operation.js';
import { WorkspaceResolver } from '../src/hoi4_agent_tools/core/workspace.js';
import {
  borderEdgePixels,
  forEachBorderEdge,
  measureBorderNaturalness,
} from '../src/hoi4_agent_tools/map/border-quality.js';
import {
  borderQualityInputFromIndex,
  measureIndexBorderNaturalness,
  summarizeBorderQuality,
  type BorderQualityScope,
} from '../src/hoi4_agent_tools/map/border-quality-input.js';
import { mapValidateRequest } from '../src/hoi4_agent_tools/map/engine-validation.js';
import type { MapWorkspaceIndex } from '../src/hoi4_agent_tools/map/model.js';
import {
  naturalLandsFromIndex,
  summarizeNaturalLands,
  type NaturalLandsOptions,
} from '../src/hoi4_agent_tools/map/natural-lands.js';
import {
  allocateMapIdentifiersAsync,
  type MapAllocationRequest,
} from '../src/hoi4_agent_tools/map/operations.js';
import { AgentNudger } from '../src/hoi4_agent_tools/map/service.js';
import { evaluateTerritoryQuality } from '../src/hoi4_agent_tools/map/territory-quality.js';
import { locateCorpus } from './bench/corpus.js';
import { corpusFileSchema } from './bench/schema.js';
import { capEngineMemory } from './bench/engine-memory-cap.js';

// Every engine this script starts runs under a hard memory cap (HOI4_PARITY_ENGINE_MAX_MB).
capEngineMemory({ label: 'quality-parity' });

/**
 * Parity check for border quality, natural lands, identifier allocation and territory quality on
 * the engine (`map.border_quality`, `map.natural_lands`, `map.allocate`, `map.territory_quality`,
 * ADR 0089, packet at5-map-quality). On each workspace it scans the map, runs the TypeScript
 * functions and the engine operations on the same scanned files and compares the answers as
 * canonical JSON: every differing leaf is counted (a full count, never a sample's length) and the
 * first ones are listed. The overlay of `border-quality` is painted on a black canvas by both and
 * compared by hash. It also times both sides and reports the peak working set of this process
 * (the TypeScript side plus the scan) and of the engine.
 *
 *   npx tsx scripts/quality-parity.ts [--config FILE] [--corpus vanilla,owb] [--out FILE]
 *
 * The engine is `HOI4_ENGINE` (build it from this branch); the script stops when its `hello`
 * does not list the four operations. Exit status 1 when anything differs.
 */

const { values } = parseArgs({
  options: {
    config: { type: 'string' },
    corpus: { type: 'string' },
    out: { type: 'string' },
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
const OPS = ['map.border_quality', 'map.natural_lands', 'map.allocate', 'map.territory_quality'];
const hello = await callEngineOperation({
  op: 'hello',
  result: z.looseObject({ engine: z.string(), ops: z.array(z.string()) }),
});
for (const op of OPS)
  if (!hello.result.ops.includes(op)) {
    process.stderr.write(
      `${located.path} does not list ${op}; build the engine from this branch\n`,
    );
    process.exit(2);
  }

/** A JSON value as the engine sends it: no undefined, the same numbers. */
function plain(value: unknown): unknown {
  return JSON.parse(canonicalJson(value));
}

/** The start of a value's JSON; a missing value has none. */
function shown(value: unknown): string {
  return ((JSON.stringify(value) as string | undefined) ?? 'undefined').slice(0, 120);
}

/** Every differing leaf of two JSON values, as `path: left | right`. */
function differences(left: unknown, right: unknown, at = '$', found: string[] = []): string[] {
  if (left === right) return found;
  if (typeof left === 'number' && typeof right === 'number' && Object.is(left, right)) return found;
  if (Array.isArray(left) && Array.isArray(right)) {
    const length = Math.max(left.length, right.length);
    for (let i = 0; i < length; i += 1) differences(left[i], right[i], `${at}[${i}]`, found);
    return found;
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
    for (const key of [...keys].sort())
      differences(
        (left as Record<string, unknown>)[key],
        (right as Record<string, unknown>)[key],
        `${at}.${key}`,
        found,
      );
    return found;
  }
  found.push(`${at}: ${shown(left)} | ${shown(right)}`);
  return found;
}

interface CaseResult {
  name: string;
  typeScriptMs: number;
  engineMs: number;
  differing: number;
  samples: string[];
  note?: string;
}

/** One allocation as the engine answers it. */
interface EngineAllocation {
  error?: { code: string; message: string };
}

function errorShape(error: unknown): { error: { code: string; message: string } } {
  const code = error instanceof Error && 'code' in error ? String(error.code) : 'error';
  return { error: { code, message: error instanceof Error ? error.message : String(error) } };
}

async function timed<T>(run: () => Promise<T>): Promise<[T, number]> {
  const started = performance.now();
  const value = await run();
  return [value, Math.round(performance.now() - started)];
}

async function engineCall(
  op: string,
  body: Record<string, unknown>,
  payload: Buffer,
): Promise<unknown> {
  const answer = await callEngineOperation({
    op,
    body,
    payload,
    result: z.object({ format: z.literal('json') }).strict(),
    options: { timeoutMs: 1_800_000 },
  });
  return JSON.parse(answer.payload.toString('utf8'));
}

/** Paints the overlay of `border-quality` on a black canvas as `paintBorderQuality` does. */
async function typeScriptOverlay(index: MapWorkspaceIndex): Promise<unknown> {
  const raster = index.raster!;
  const { input } = borderQualityInputFromIndex(index);
  const measured = await measureBorderNaturalness(input, { collectPaint: true });
  const canvas = Buffer.alloc(raster.width * raster.height * 3);
  let calls = 0;
  const set = (pixel: number, color: [number, number, number]) => {
    const x = pixel % raster.width;
    const y = Math.floor(pixel / raster.width);
    if (x < 0 || y < 0 || x >= raster.width || y >= raster.height) return;
    canvas.set(color, (y * raster.width + x) * 3);
    calls += 1;
  };
  const surface = input.layers.find(({ name }) => name === 'state') ?? input.layers[0];
  if (surface !== undefined)
    forEachBorderEdge(measured.table, surface.labels, (key, natural) => {
      set(borderEdgePixels(raster.width, key)[0], natural ? [86, 214, 126] : [226, 128, 48]);
    });
  const colors: Record<string, [number, number, number]> = {
    province: [255, 255, 255],
    state: [255, 64, 64],
    region: [255, 224, 64],
    country: [255, 64, 255],
  };
  for (const layer of input.layers)
    for (const keys of measured.paint?.get(layer.name) ?? [])
      for (const key of keys)
        for (const pixel of borderEdgePixels(raster.width, key))
          set(pixel, colors[layer.name] ?? [255, 255, 255]);
  const { createHash } = await import('node:crypto');
  return {
    width: raster.width,
    height: raster.height,
    paintCalls: calls,
    sha256: createHash('sha256').update(canvas).digest('hex'),
  };
}

function peakEnginePrivateBytes(): number | undefined {
  if (process.platform !== 'win32') return undefined;
  try {
    const out = execFileSync(
      'powershell',
      [
        '-NoProfile',
        '-Command',
        '(Get-Process hoi4-engine -ErrorAction SilentlyContinue | Measure-Object -Property PeakWorkingSet64 -Maximum).Maximum',
      ],
      { encoding: 'utf8' },
    ).trim();
    return out === '' ? undefined : Number(out);
  } catch {
    return undefined;
  }
}

async function runCorpus(index: MapWorkspaceIndex): Promise<CaseResult[]> {
  const { body: base, payload } = mapValidateRequest(index);
  const framed = (extra: Record<string, unknown>) => ({ ...base, ...extra });
  const results: CaseResult[] = [];
  const record = async (
    name: string,
    op: string,
    extra: Record<string, unknown>,
    typeScript: () => Promise<unknown>,
    engineAnswer: (answer: unknown) => unknown = (answer) => answer,
  ) => {
    const [left, typeScriptMs] = await timed(() => typeScript().catch(errorShape));
    const [right, engineMs] = await timed(() =>
      engineCall(op, framed(extra), payload).then(engineAnswer).catch(errorShape),
    );
    const found = differences(plain(left), plain(right));
    results.push({
      name,
      typeScriptMs,
      engineMs,
      differing: found.length,
      samples: found.slice(0, 8),
    });
  };
  const raster = index.raster;
  const width = raster?.width ?? 0;
  const height = raster?.height ?? 0;
  const owners = [
    ...new Set(index.states.map((state) => state.owner).filter((o) => o !== undefined)),
  ];

  const quality = async (scope: BorderQualityScope | undefined, options: object) => {
    const measured = await measureIndexBorderNaturalness(index, options, scope);
    return {
      report: measured.report,
      summary: summarizeBorderQuality(measured.report, measured.skipped),
      skippedInputs: measured.skipped,
    };
  };
  const qualityCases: [string, BorderQualityScope | undefined, object][] = [
    ['border quality, whole map', undefined, {}],
    [
      'border quality, tuned options',
      undefined,
      { worstRunLimit: 5, minRunEdges: 20, sampleStride: 4 },
    ],
    [
      'border quality, box scope',
      { box: { x: 0, y: 0, width: Math.max(1, width >> 1), height: Math.max(1, height >> 1) } },
      {},
    ],
    ['border quality, bad option', undefined, { sampleStride: -1 }],
  ];
  if (owners[0] !== undefined)
    qualityCases.push(['border quality, owner scope', { owners: [owners[0]] }, {}]);
  if (index.states[0] !== undefined)
    qualityCases.push(['border quality, state scope', { stateIds: [index.states[0].id] }, {}]);
  qualityCases.push(['border quality, empty scope', { owners: ['ZZZ'] }, {}]);
  for (const [name, scope, options] of qualityCases)
    await record(
      name,
      'map.border_quality',
      { ...(scope === undefined ? {} : { scope }), options },
      () => quality(scope, options),
      (answer) => answer,
    );
  await record(
    'border quality overlay',
    'map.border_quality',
    { overlay: true },
    () => typeScriptOverlay(index),
    (answer) => (answer as { overlay: unknown }).overlay,
  );

  const landCases: [string, NaturalLandsOptions][] = [
    ['natural lands, defaults', {}],
    ['natural lands, tuned', { minProvinces: 3, maxBasinProvinces: 20, splitRangesAtCrests: true }],
    ['natural lands, river and crest', { riverMajorIndex: 3, riverShare: 0.25, crestExcess: 2 }],
    ['natural lands, small', { minProvinces: 1, minBasinProvinces: 1 }],
    ['natural lands, bad option', { minProvinces: 0 }],
  ];
  for (const [name, landOptions] of landCases)
    await record(name, 'map.natural_lands', { landOptions }, async () => {
      const computed = await naturalLandsFromIndex(index, landOptions);
      return {
        result: computed.result,
        summary: summarizeNaturalLands(computed.result, computed.skipped),
        skippedInputs: computed.skipped,
      };
    });

  const highest = index.definitions.reduce((high, { id }) => Math.max(high, id), 0);
  const firstDefinition = index.definitions.find(({ id }) => id > 0);
  const requests: MapAllocationRequest[] = [
    { kind: 'state' },
    { kind: 'state', requestedId: 1 },
    { kind: 'state', requestedId: 0 },
    { kind: 'province' },
    { kind: 'province', requestedId: highest + 1 },
    { kind: 'province', requestedId: highest + 5 },
    { kind: 'province', requestedId: 1 },
    { kind: 'province', requestedColor: { r: 0, g: 0, b: 0 } },
    { kind: 'province', requestedColor: { r: 1, g: 2, b: 3 } },
    ...(firstDefinition === undefined
      ? []
      : [
          {
            kind: 'province',
            requestedColor: { ...firstDefinition.color },
          } as MapAllocationRequest,
        ]),
  ];
  await record(
    'allocation',
    'map.allocate',
    { requests },
    async () => ({
      answers: await Promise.all(
        requests.map((request) =>
          allocateMapIdentifiersAsync(index, request).then(
            (allocation) => ({ allocation }),
            (error: unknown) => ({ error: errorShape(error).error }),
          ),
        ),
      ),
    }),
    (answer) => ({
      // The engine answers an error with the code and message; the details travel beside them.
      answers: (answer as { answers: EngineAllocation[] }).answers.map((entry) =>
        entry.error === undefined
          ? entry
          : { error: { code: entry.error.code, message: entry.error.message } },
      ),
    }),
  );

  // Territory quality: the plan shape the TypeScript module reads, and the same requests.
  const territory = [
    {
      operationId: 'op-state',
      kind: 'assign_territory',
      borderQuality: { mode: 'report', layer: 'state', targets: undefined, scope: undefined },
    },
    {
      operationId: 'op-country',
      kind: 'repartition_states',
      borderQuality: {
        mode: 'enforce',
        layer: 'country',
        targets: { minEnrichment: 5 },
        scope: undefined,
      },
    },
    {
      operationId: 'op-box',
      kind: 'assign_territory',
      borderQuality: {
        mode: 'enforce',
        layer: 'state',
        targets: { minNaturalShare: 0.99, maxStraightness: 0.01 },
        scope: {
          box: { x: 0, y: 0, width: Math.max(1, width >> 1), height: Math.max(1, height >> 1) },
        },
      },
    },
  ];
  const world = [
    {
      id: 'op-world',
      kind: 'create_world',
      data: { borderQuality: 'enforce', borderTargets: { minEnrichment: 9 } },
    },
  ];
  const engineRequests = [
    {
      operationId: 'op-state',
      kind: 'assign_territory',
      mode: 'report',
      layers: ['state'],
      enforced: ['state'],
    },
    {
      operationId: 'op-country',
      kind: 'repartition_states',
      mode: 'enforce',
      layers: ['country', 'state'],
      enforced: ['country'],
      overrides: { minEnrichment: 5 },
    },
    {
      operationId: 'op-box',
      kind: 'assign_territory',
      mode: 'enforce',
      layers: ['state'],
      enforced: ['state'],
      overrides: { minNaturalShare: 0.99, maxStraightness: 0.01 },
      scope: {
        box: { x: 0, y: 0, width: Math.max(1, width >> 1), height: Math.max(1, height >> 1) },
      },
    },
    {
      operationId: 'op-world',
      kind: 'create_world',
      mode: 'enforce',
      layers: ['province', 'state', 'region', 'country'],
      enforced: ['province', 'state', 'region', 'country'],
      overrides: { minEnrichment: 9 },
    },
  ];
  await record(
    'territory quality',
    'map.territory_quality',
    { requests: engineRequests },
    async () => {
      const quality = await evaluateTerritoryQuality({
        territory,
        operations: world,
        blockers: [],
        finalIndex: index,
      } as never);
      return {
        diagnostics: quality?.diagnostics,
        blockers: quality?.blockers,
        operations: quality?.operations,
        report: quality?.report,
        skippedInputs: quality?.skippedInputs,
      };
    },
  );
  return results;
}

const corpora = corpusFileSchema
  .parse(JSON.parse(await readFile(path.join('bench', 'corpus.json'), 'utf8')))
  .corpora.filter(({ kind }) => kind !== 'synthetic')
  .filter(({ id }) => values.corpus === undefined || values.corpus.split(',').includes(id));

const temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-quality-parity-'));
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
        scanMaxBytes: 2 * 1024 * 1024 * 1024,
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
    const nudger = new AgentNudger(new CoreEngine(resolver));
    let index;
    try {
      ({ index } = await nudger.scan('parity', undefined, undefined, false, false, true));
    } catch (error) {
      const code = error instanceof Error && 'code' in error ? String(error.code) : 'error';
      process.stderr.write(`${corpus.id}: map model not built (${code})\n`);
      report[corpus.id] = { unavailable: `map model not built: ${code}` };
      continue;
    }
    const rssAfterScan = process.resourceUsage().maxRSS * 1024;
    const cases = await runCorpus(index);
    const processPeak = process.resourceUsage().maxRSS * 1024;
    const enginePeak = peakEnginePrivateBytes();
    const total = cases.reduce((sum, c) => sum + c.differing, 0);
    differs ||= total > 0;
    report[corpus.id] = {
      files: index.sourceFiles.length,
      rssAfterScanBytes: rssAfterScan,
      nodeProcessPeakBytes: processPeak,
      enginePeakWorkingSetBytes: enginePeak ?? null,
      differing: total,
      cases,
    };
    for (const c of cases)
      process.stderr.write(
        `${corpus.id}: ${c.name}: ${c.differing} differing; TypeScript ${c.typeScriptMs} ms, engine ${c.engineMs} ms${c.samples.length > 0 ? `; first ${c.samples[0]}` : ''}\n`,
      );
  }
} finally {
  await rm(temporary, { recursive: true, force: true });
}
const text = `${JSON.stringify({ engine: located.path, engineVersion: hello.result.engine, corpora: report }, null, 2)}\n`;
if (values.out === undefined) process.stdout.write(text);
else await writeFile(values.out, text);
process.exit(differs ? 1 : 0);
