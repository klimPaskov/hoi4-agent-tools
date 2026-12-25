/**
 * Partition parity fixtures (packet at5-map-world, agent C2): runs the TypeScript feature-aware
 * partition (`partitionProvinces`, `buildBarrierField`, `buildStepField`, `provinceStatistics`) and
 * the province graph and clustering (`buildProvinceGraph`, `provinceEdgeCosts`, `clusterProvinces`)
 * on project-owned synthetic worlds and writes, per case, the SHA-256 of every output array and
 * every exact scalar to `engine/crates/map/tests/fixtures/partition-provinces-parity/<case>.json`.
 * The Rust test `engine/crates/map/tests/partition_provinces_parity.rs` rebuilds the same input
 * from the same integer-only formulas (`syntheticFields` here, `synthetic_fields` there), checks
 * the SHA-256 of every input plane, runs the Rust port and must reproduce every value:
 *
 *   npx tsx scripts/partition-provinces-parity.ts
 */
import { createHash } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { ServiceError } from '../src/hoi4_agent_tools/core/result.js';
import { smoothDiagonalContacts } from '../src/hoi4_agent_tools/map/partition-fields.js';
import type { PartitionFields } from '../src/hoi4_agent_tools/map/partition-fields.js';
import {
  buildProvinceGraph,
  provinceEdgeCosts,
} from '../src/hoi4_agent_tools/map/partition-graph.js';
import { clusterProvinces } from '../src/hoi4_agent_tools/map/partition-groups.js';
import {
  buildBarrierField,
  buildStepField,
  partitionProvinces,
  provinceStatistics,
} from '../src/hoi4_agent_tools/map/partition-provinces.js';
import { resolvePartitionTuning } from '../src/hoi4_agent_tools/map/partition-tuning.js';
import type { PartitionTuning } from '../src/hoi4_agent_tools/map/partition-tuning.js';
import { hash32 } from '../src/hoi4_agent_tools/map/partition-watershed.js';

/** The integer-only description of one synthetic world; the Rust test reads it back from the fixture. */
interface WorldSpec {
  width: number;
  height: number;
  seed: number;
  /** Base areas of the request (`PartitionBase`). */
  landPixels: number;
  seaPixels: number;
  river: boolean;
  lake: boolean;
  strait: boolean;
  /** Region ids on every pixel (west 1, east 2). */
  regionIds: boolean;
  /** The region table with `provinceAreaPx` 100 and 600. */
  regionTable: boolean;
  /** A wall range (barrier 255) at 30% of the width. */
  wall: boolean;
  /** The `wallSide` plane of that wall. */
  wallSide: boolean;
  /** `blank` is all land, `checker` an isolated land pixel on every second row and column. */
  mode: 'world' | 'blank' | 'checker';
  tuning?: PartitionTuning;
  pins: number;
}

function sha(array: ArrayBufferView | string): string {
  const hash = createHash('sha256');
  if (typeof array === 'string') hash.update(array, 'utf8');
  else hash.update(new Uint8Array(array.buffer, array.byteOffset, array.byteLength));
  return hash.digest('hex');
}

/** `hash32(seed, a, b)` as the formulas below use it. */
function h(a: number, b: number, salt: number): number {
  return hash32(salt, a, b);
}

/** The fields of a spec, from integers only so the Rust test builds the same planes. */
function syntheticFields(spec: WorldSpec): PartitionFields {
  const { width, height } = spec;
  const total = width * height;
  const kind = new Uint8Array(total);
  const riverDistance = new Uint8Array(total).fill(255);
  const ridge = new Uint8Array(total);
  const slope = new Uint8Array(total);
  const terrainClass = new Uint8Array(total).fill(255);
  const regionId = new Uint16Array(total);
  const fertility = new Uint8Array(total);
  const barrier = new Uint8Array(total);
  const wallSide = new Uint8Array(total);
  const cx = Math.floor((width * 9) / 20);
  const cy = Math.floor(height / 2);
  const rx = Math.floor((width * 8) / 20);
  const ry = Math.floor((height * 7) / 20);
  const bx = Math.floor((width * 85) / 100);
  const by = Math.floor((height * 3) / 10);
  const brx = Math.max(4, Math.floor(width / 12));
  const bry = Math.max(4, Math.floor(height / 8));
  const lakeX = cx - Math.floor(rx / 3);
  const lakeR = Math.max(3, Math.floor(height / 12));
  const strait = Math.floor((height * 5) / 8);
  const wallX = Math.floor((width * 30) / 100);
  const wallFrom = Math.floor(height / 5);
  const wallTo = Math.floor((height * 4) / 5);
  // Pass 1: the mask. The noisy edge can leave a four-province corner, which the partition cannot
  // represent, so the mask goes through `smoothDiagonalContacts` like every real partition input.
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) {
      const p = y * width + x;
      if (spec.mode === 'blank') kind[p] = 1;
      else if (spec.mode === 'checker') kind[p] = x % 2 === 0 && y % 2 === 0 ? 1 : 0;
      else {
        const limit = 240 + (h(x >> 2, y >> 2, 1) & 31);
        const a = (x - cx) ** 2 * ry ** 2 + (y - cy) ** 2 * rx ** 2;
        const b = (x - bx) ** 2 * bry ** 2 + (y - by) ** 2 * brx ** 2;
        let k =
          a * 256 < rx ** 2 * ry ** 2 * limit || b * 256 < brx ** 2 * bry ** 2 * limit ? 1 : 0;
        if (k === 1 && spec.lake && (x - lakeX) ** 2 + (y - cy) ** 2 <= lakeR ** 2) k = 2;
        if (k === 1 && spec.strait && y >= strait && y < strait + 10) k = 0;
        kind[p] = k;
      }
    }
  if (spec.mode === 'world') smoothDiagonalContacts(kind, width, height);
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) {
      const p = y * width + x;
      if (spec.regionIds) regionId[p] = x < Math.floor(width / 2) ? 1 : 2;
      if (kind[p] !== 1) continue;
      if (spec.river) {
        const river = Math.floor((width * 45) / 100) + (Math.abs(((y * 3) % 24) - 12) - 6);
        riverDistance[p] = Math.min(255, Math.abs(x - river));
      }
      const r = h(x >> 3, y >> 3, 2);
      ridge[p] = (r & 3) === 0 ? (r >>> 8) & 255 : 0;
      const s = h(x >> 2, y >> 2, 3);
      slope[p] = (s & 7) === 0 ? 10 + ((s >>> 8) & 63) : (s >>> 8) & 15;
      terrainClass[p] = h(x >> 4, y >> 4, 4) % 10;
      fertility[p] = (h(x >> 3, y >> 3, 5) >>> 4) & 255;
      if (spec.wall && Math.abs(x - wallX) <= 1 && y >= wallFrom && y < wallTo) barrier[p] = 255;
      if (spec.wall && spec.wallSide && Math.abs(x - wallX) <= 4 && y >= wallFrom && y < wallTo)
        wallSide[p] = x < wallX ? 1 : x > wallX ? 2 : 3;
    }
  return {
    width,
    height,
    kind,
    riverDistance,
    ridge,
    slope,
    terrainClass,
    regionId,
    fertility,
    barrier,
    ...(spec.wall && spec.wallSide ? { wallSide } : {}),
    ...(spec.regionTable
      ? {
          regions: [
            { id: 1, kind: 'land' as const, name: 'Dense', provinceAreaPx: 100 },
            { id: 2, kind: 'land' as const, name: 'Wild', provinceAreaPx: 600 },
          ],
        }
      : {}),
  };
}

function planeHashes(fields: PartitionFields): Record<string, string> {
  return {
    kind: sha(fields.kind),
    riverDistance: sha(fields.riverDistance),
    ridge: sha(fields.ridge),
    slope: sha(fields.slope),
    terrainClass: sha(fields.terrainClass),
    regionId: sha(fields.regionId),
    fertility: sha(fields.fertility),
    barrier: sha(fields.barrier),
    ...(fields.wallSide === undefined ? {} : { wallSide: sha(fields.wallSide) }),
  };
}

function plain<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

const BASE = {
  provincesPerState: 6,
  landProvincesPerRegion: 25,
  seaProvincesPerRegion: 10,
};

function resolved(spec: WorldSpec) {
  return resolvePartitionTuning(spec.tuning, {
    ...BASE,
    width: spec.width,
    height: spec.height,
    landProvincePixels: spec.landPixels,
    seaProvincePixels: spec.seaPixels,
  });
}

function refusal(
  action: () => unknown,
): { code: string; message: string; details: unknown } | null {
  try {
    action();
  } catch (error) {
    if (error instanceof ServiceError)
      return { code: error.code, message: error.message, details: plain(error.details ?? null) };
    throw error;
  }
  return null;
}

const world = (
  over: Partial<WorldSpec> & Pick<WorldSpec, 'width' | 'height' | 'seed'>,
): WorldSpec => ({
  landPixels: 300,
  seaPixels: 1_500,
  river: true,
  lake: false,
  strait: false,
  regionIds: false,
  regionTable: false,
  wall: false,
  wallSide: false,
  mode: 'world',
  pins: 0,
  ...over,
});

const CASES: Array<{ name: string; spec: WorldSpec }> = [
  { name: 'plain-192', spec: world({ width: 192, height: 128, seed: 7, lake: true }) },
  {
    name: 'regions-wall-256',
    spec: world({
      width: 256,
      height: 160,
      seed: 4,
      regionIds: true,
      regionTable: true,
      wall: true,
      wallSide: true,
      strait: true,
    }),
  },
  {
    name: 'wall-no-side-224',
    spec: world({
      width: 224,
      height: 144,
      seed: 11,
      wall: true,
      tuning: {
        barrierStrength: 35,
        areaByRow: [
          [0, 1],
          [1, 2],
        ],
      },
    }),
  },
  {
    name: 'pins-lake-200',
    spec: world({ width: 200, height: 136, seed: 3, lake: true, strait: true, pins: 4 }),
  },
  {
    name: 'region-ids-only-160',
    spec: world({
      width: 160,
      height: 112,
      seed: 21,
      river: false,
      regionIds: true,
      landPixels: 150,
      seaPixels: 900,
    }),
  },
  { name: 'wide-384', spec: world({ width: 384, height: 256, seed: 7, lake: true, strait: true }) },
];

/** Pins: land pixels along the middle row, chosen by the same formula in both languages. */
function pinPixels(spec: WorldSpec, fields: PartitionFields): number[] {
  const pins: number[] = [];
  const row = Math.floor(spec.height / 2) * spec.width;
  for (let x = Math.floor(spec.width / 8); x < spec.width && pins.length < spec.pins; x += 13)
    if (fields.kind[row + x] === 1) pins.push(row + x);
  // A pin on water is dropped by the partition; one such pin keeps that rule in the fixture.
  if (spec.pins > 0) pins.push(0);
  return pins;
}

function float32Bytes(array: Float32Array): string {
  return sha(array);
}

async function main(): Promise<void> {
  const directory = path.resolve(
    import.meta.dirname,
    '../engine/crates/map/tests/fixtures/partition-provinces-parity',
  );
  await mkdir(directory, { recursive: true });
  for (const { name, spec } of CASES) {
    const fields = syntheticFields(spec);
    const tuning = resolved(spec);
    const pins = pinPixels(spec, fields);
    const result = partitionProvinces({
      fields,
      tuning,
      seed: spec.seed,
      ...(pins.length > 0 ? { pins } : {}),
    });
    const { provinces, barrier, statistics, notes } = result;
    const shore = Uint8Array.from({ length: spec.width * spec.height }, (_, p) => {
      const x = p % spec.width;
      const y = (p - x) / spec.width;
      return h(x >> 2, y >> 2, 6) % 40;
    });
    const standalone = {
      barrierNoShore: sha(buildBarrierField(fields, tuning, undefined)),
      barrierShore: sha(buildBarrierField(fields, tuning, shore)),
      step: sha(buildStepField(fields, barrier, tuning, spec.seed)),
      stepOtherSeed: sha(buildStepField(fields, barrier, tuning, spec.seed * 1000 + 17)),
    };
    const graphInput = {
      width: spec.width,
      height: spec.height,
      pixel: provinces.pixel,
      kind: provinces.kind,
      size: provinces.size,
      sumX: provinces.sumX,
      sumY: provinces.sumY,
    };
    const graphs = [
      { label: 'barrier', graph: buildProvinceGraph({ ...graphInput, barrier }) },
      { label: 'plain', graph: buildProvinceGraph(graphInput) },
    ].map(({ label, graph }) => ({
      label,
      count: graph.count,
      edges: graph.to.length,
      offsets: sha(graph.offsets),
      to: sha(graph.to),
      length: sha(graph.length),
      barrier: float32Bytes(graph.barrier),
      centerX: float32Bytes(graph.centerX),
      centerY: float32Bytes(graph.centerY),
      size: sha(graph.size),
      kind: sha(graph.kind),
      costDefault: float32Bytes(provinceEdgeCosts(graph)),
      costCustom: float32Bytes(provinceEdgeCosts(graph, { barrier: 2.5, water: 7 })),
      costZero: float32Bytes(provinceEdgeCosts(graph, { barrier: 0, water: 1 })),
    }));
    const graph = buildProvinceGraph({ ...graphInput, barrier });
    const land: number[] = [];
    const sea: number[] = [];
    provinces.kind.forEach((k, id) => (k === 1 ? land : sea).push(id));
    // Unsorted members with a duplicate: the clustering sorts them and keeps the later duplicate.
    const shuffled = [...land].sort((a, b) => h(a, 0, 9) - h(b, 0, 9));
    const clusterRuns = [
      { label: 'land', members: land, options: { min: 2, target: 6, max: 9 }, hooks: {} },
      {
        label: 'land-fractional',
        members: land,
        options: {
          min: 2.5,
          target: 5.5,
          max: 11.5,
          lambda: 5,
          hardBarrier: 0.4,
          unlikeGround: 0.3,
        },
        hooks: { label: (id: number) => (id * 7) % 3 },
      },
      {
        label: 'land-groups',
        members: land,
        options: { min: 3, target: 12, max: 20 },
        hooks: { group: (id: number) => id % 3, label: (id: number) => id % 2 },
      },
      {
        label: 'sea',
        members: sea,
        options: { min: 2, target: 8, max: 12 },
        hooks: { group: (id: number) => provinces.kind[id]! },
      },
      {
        label: 'shuffled-duplicate',
        members: [...shuffled, shuffled[0]!, shuffled[shuffled.length >> 1]!],
        options: { min: 2, target: 6, max: 9 },
        hooks: {},
      },
      { label: 'empty', members: [], options: { min: 2, target: 4, max: 6 }, hooks: {} },
      { label: 'single', members: [land[0]!], options: { min: 2, target: 4, max: 6 }, hooks: {} },
    ].map(({ label, members, options, hooks }) => {
      const clusters = [...clusterProvinces(members, graph, options, hooks)];
      return { label, size: clusters.length, sha: sha(JSON.stringify(clusters)) };
    });
    const fixture = {
      name,
      spec: plain(spec),
      pins,
      tuning: plain(tuning),
      planes: planeHashes(fields),
      provinces: {
        count: provinces.kind.length,
        pixel: sha(provinces.pixel),
        kind: sha(Uint8Array.from(provinces.kind)),
        size: sha(JSON.stringify(provinces.size)),
        sumX: sha(JSON.stringify(provinces.sumX)),
        sumY: sha(JSON.stringify(provinces.sumY)),
        neighbors: sha(JSON.stringify(provinces.neighbors.map((set) => [...set]))),
      },
      barrier: sha(barrier),
      statistics: plain(statistics),
      notes: plain(notes),
      standalone,
      graphs,
      clusters: clusterRuns,
    };
    await writeFile(path.join(directory, `${name}.json`), `${JSON.stringify(fixture)}\n`);
    console.log(
      `${name}: ${provinces.kind.length} provinces, ${notes.length} notes, ${clusterRuns.length} clusterings`,
    );
  }
  // Province statistics alone, on kinds and sizes from the hash.
  const statistics = [0, 1, 2, 3, 40, 500, 4_000].map((count) => {
    const kind = Array.from({ length: count }, (_, id) => h(id, 0, 31) % 3);
    const size = Array.from({ length: count }, (_, id) => 8 + (h(id, 1, 32) % 1_900));
    return {
      count,
      expected: count * 3 + 1,
      kind: sha(Uint8Array.from(kind)),
      size: sha(JSON.stringify(size)),
      result: plain(provinceStatistics({ kind, size }, count * 3 + 1)),
      defaulted: plain(provinceStatistics({ kind, size })),
    };
  });
  // Refusals: codes, messages and details.
  const refusals: Array<{ name: string; spec: WorldSpec; seed: number; result: unknown }> = [];
  const refuse = (name: string, spec: WorldSpec, seed: number): void => {
    const fields = syntheticFields(spec);
    refusals.push({
      name,
      spec,
      seed,
      result: refusal(() => partitionProvinces({ fields, tuning: resolved(spec), seed })),
    });
  };
  refuse('fractional-seed', CASES[0]!.spec, 1.5);
  refuse(
    'too-many-planned',
    world({
      width: 1_024,
      height: 512,
      seed: 1,
      mode: 'blank',
      river: false,
      landPixels: 20,
      tuning: {
        landArea: { fertile: 20, hills: 20, mountain: 20, waste: 20 },
        minProvincePixels: 20,
      },
    }),
    1,
  );
  refuse(
    'checkerboard',
    world({ width: 1_024, height: 512, seed: 1, mode: 'checker', river: false }),
    1,
  );
  await writeFile(
    path.join(directory, 'standalone.json'),
    `${JSON.stringify({ statistics, refusals })}\n`,
  );
  console.log(`standalone: ${statistics.length} statistics, ${refusals.length} refusals`);
}

await main();
