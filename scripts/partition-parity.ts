/**
 * Partition parity fixtures (packet at5-map-world, agent C1): runs the TypeScript partition fields
 * (`partitionFieldsFromBitmaps`, `smoothDiagonalContacts`, `repairSeamCorners`,
 * `surfacePartitionFields`, `partitionFieldsFromGeography`, `partitionFieldsWithTerrainLines`),
 * the seed and watershed engines (`placeSeeds`, `weightedWatershed`), the tuning
 * (`resolvePartitionTuning`) and the world partition with its clustering (`partitionWorld`,
 * `clusterStates`, `clusterRegions`) on project-owned synthetic inputs and writes, per group of
 * cases, the SHA-256 of every output array and every exact scalar to
 * `engine/crates/map/tests/fixtures/partition-parity/<group>.json`. The Rust test
 * `engine/crates/map/tests/partition_parity.rs` rebuilds the same inputs from the same
 * integer-only formulas (`syntheticWorld` here, `synthetic_world` there), runs the Rust port and
 * must reproduce every value:
 *
 *   npx tsx scripts/partition-parity.ts
 *
 * Agent C2 appends the cases of the province partition, graph and groups in a separate script
 * (`scripts/partition-provinces-parity.ts`); this file holds the cases of agent C1 only.
 */
import { createHash } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { ServiceError } from '../src/hoi4_agent_tools/core/result.js';
import { resolveGeography } from '../src/hoi4_agent_tools/map/geography/resolve.js';
import {
  partitionFieldsFromBitmaps,
  repairSeamCorners,
  smoothDiagonalContacts,
  type PartitionFields,
  type PartitionRegion,
} from '../src/hoi4_agent_tools/map/partition-fields.js';
import {
  partitionFieldsFromGeography,
  partitionFieldsWithTerrainLines,
} from '../src/hoi4_agent_tools/map/partition-geography.js';
import {
  resolvePartitionTuning,
  type PartitionBase,
  type PartitionTuning,
} from '../src/hoi4_agent_tools/map/partition-tuning.js';
import { placeSeeds, weightedWatershed } from '../src/hoi4_agent_tools/map/partition-watershed.js';
import {
  clusterRegions,
  clusterStates,
  partitionWorld,
} from '../src/hoi4_agent_tools/map/partition.js';
import { surfacePartitionFields } from '../src/hoi4_agent_tools/map/world-partition.js';
import type { BarrierField } from '../src/hoi4_agent_tools/map/relief/fields.js';
import type { GeographyModelInput } from '../src/hoi4_agent_tools/schemas/geography.js';

function sha(array: ArrayBufferView | string): string {
  const hash = createHash('sha256');
  if (typeof array === 'string') hash.update(array, 'utf8');
  else hash.update(new Uint8Array(array.buffer, array.byteOffset, array.byteLength));
  return hash.digest('hex');
}

function plain(value: unknown): unknown {
  return JSON.parse(
    JSON.stringify(value, (_key, item: unknown) =>
      ArrayBuffer.isView(item) && !(item instanceof DataView)
        ? Array.from(item as unknown as ArrayLike<number>)
        : item,
    ),
  );
}

// ---------------------------------------------------------------------------------------------
// The synthetic world: integer-only formulas, reproduced in the Rust test.

interface WorldFormula {
  width: number;
  height: number;
  /** Isolated pixels of the wrong kind sprinkled over the map (diagonal contacts). */
  speckle: boolean;
}

interface SyntheticWorld {
  kind: Uint8Array;
  heights: Uint8Array;
  rivers: Uint8Array;
  terrain: Uint8Array;
  moisture: Uint8Array;
}

function syntheticWorld(formula: WorldFormula): SyntheticWorld {
  const { width, height } = formula;
  const total = width * height;
  const kind = new Uint8Array(total);
  const cx = Math.floor((width * 9) / 20);
  const cy = Math.floor(height / 2);
  const a = Math.floor((width * 3) / 10);
  const b = Math.floor((height * 2) / 5);
  const bx = Math.floor((width * 7) / 10);
  const by = Math.floor((height * 3) / 10);
  const br = Math.floor(height / 6);
  const lx = cx - Math.floor(width / 10);
  const lr = Math.floor(height / 16);
  const seamRow = Math.floor((height * 5) / 8);
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      const dx = x - cx;
      const dy = y - cy;
      let land = dx * dx * b * b + dy * dy * a * a < a * a * b * b;
      if ((x - bx) * (x - bx) + (y - by) * (y - by) < br * br) land = true;
      if (y >= seamRow && y < seamRow + 20 && (x < 14 || x >= width - 10)) land = true;
      let value = land ? 1 : 0;
      if (land && (x - lx) * (x - lx) + dy * dy < lr * lr) value = 2;
      if (formula.speckle && (x * 31 + y * 17) % 211 === 0 && value !== 2) value = 1 - value;
      kind[y * width + x] = value;
    }
  const heights = new Uint8Array(total);
  const rivers = new Uint8Array(total);
  const terrain = new Uint8Array(total);
  const moisture = new Uint8Array(total);
  const riverX = Math.floor((width * 2) / 5);
  const riverY = Math.floor(height / 2) + 20;
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      const p = y * width + x;
      const land = kind[p] === 1;
      heights[p] = land
        ? Math.min(
            255,
            96 +
              ((x * 3 + y * 5) % 41) +
              (Math.abs(x - Math.floor(width / 3)) < 5 ? 60 : 0) +
              (y < Math.floor(height / 6) ? 30 : 0),
          )
        : 89;
      rivers[p] = land ? 255 : 254;
      if (land && x === riverX && y >= 20 && y < height - 20) rivers[p] = 4;
      if (land && y === riverY && x >= riverX && x < riverX + 110) rivers[p] = 7;
      if (land && y === riverY - 9 && x >= riverX && x < riverX + 30) rivers[p] = 12;
      terrain[p] = land ? ((x >> 5) * 3 + (y >> 6)) % 23 : 15;
      moisture[p] = (x * 13 + y * 7) % 256;
    }
  return { kind, heights, rivers, terrain, moisture };
}

function regionTable(): PartitionRegion[] {
  return [
    { id: 1, kind: 'land', name: 'Dense', provinceAreaPx: 100, provincesPerState: [2, 3, 4] },
    { id: 2, kind: 'land', name: 'Wild', provinceAreaPx: 600 },
  ];
}

/** Region ids west and east of the middle and a three-pixel wall at a quarter of the width. */
function modelPlanes(
  width: number,
  height: number,
): { regionId: Uint16Array; barrier: Uint8Array } {
  const regionId = new Uint16Array(width * height);
  const barrier = new Uint8Array(width * height);
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      regionId[y * width + x] = x < Math.floor(width / 2) ? 1 : 2;
      if (
        y >= Math.floor(height / 8) &&
        y < Math.floor((height * 7) / 8) &&
        x >= Math.floor(width / 4) - 1 &&
        x <= Math.floor(width / 4) + 1
      )
        barrier[y * width + x] = 255;
    }
  return { regionId, barrier };
}

function fieldHashes(fields: PartitionFields): Record<string, string> {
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

async function write(directory: string, name: string, value: unknown): Promise<void> {
  await writeFile(path.join(directory, `${name}.json`), `${JSON.stringify(value)}\n`);
}

const directory = path.resolve('engine', 'crates', 'map', 'tests', 'fixtures', 'partition-parity');
await mkdir(directory, { recursive: true });

// ---------------------------------------------------------------------------------------------
// Group 1: fields from bitmaps, the mask repairs, the surface adapter.

{
  const cases: Array<Record<string, unknown>> = [];
  const sizes: Array<[number, number]> = [
    [384, 256],
    [200, 130],
  ];
  for (const [width, height] of sizes) {
    for (const speckle of [false, true]) {
      const world = syntheticWorld({ width, height, speckle });
      const planes = modelPlanes(width, height);
      const variants: Array<{
        name: string;
        input: Parameters<typeof partitionFieldsFromBitmaps>[0];
        table?: boolean;
        riverMax?: number;
        custom?: boolean;
      }> = [
        {
          name: 'all',
          input: {
            width,
            height,
            kind: world.kind,
            heights: world.heights,
            rivers: world.rivers,
            terrain: world.terrain,
            moisture: world.moisture,
          },
        },
        { name: 'kind-only', input: { width, height, kind: world.kind } },
        {
          name: 'river-max-5',
          input: {
            width,
            height,
            kind: world.kind,
            heights: world.heights,
            rivers: world.rivers,
            riverMaxIndex: 5,
          },
          riverMax: 5,
        },
        {
          name: 'model-planes',
          input: {
            width,
            height,
            kind: world.kind,
            heights: world.heights,
            terrain: world.terrain,
            regionId: planes.regionId,
            regions: regionTable(),
            barrier: planes.barrier,
          },
          table: true,
        },
        {
          name: 'custom-classes',
          input: {
            width,
            height,
            kind: world.kind,
            terrain: world.terrain,
            // Class = index modulo 11, with 15 as water.
            terrainClasses: Uint8Array.from({ length: 256 }, (_, i) => (i === 15 ? 255 : i % 11)),
          },
          custom: true,
        },
      ];
      for (const variant of variants) {
        const fields = partitionFieldsFromBitmaps(variant.input);
        cases.push({
          name: `bitmaps-${width}x${height}-${speckle ? 'speckle' : 'plain'}-${variant.name}`,
          width,
          height,
          speckle,
          variant: variant.name,
          hashes: fieldHashes(fields),
        });
      }
      // The mask repairs on the same kind plane: changed pixels and the repaired mask.
      const smoothed = world.kind.slice();
      const smooth = smoothDiagonalContacts(smoothed, width, height);
      const repaired = smoothed.slice();
      const seam = repairSeamCorners(repaired, width, height);
      const onePass = world.kind.slice();
      const first = smoothDiagonalContacts(onePass, width, height, 1);
      cases.push({
        name: `contacts-${width}x${height}-${speckle ? 'speckle' : 'plain'}`,
        width,
        height,
        speckle,
        smoothed: smooth.length,
        smoothedList: sha(Int32Array.from(smooth)),
        smoothedKind: sha(smoothed),
        seam: seam.length,
        seamList: sha(Int32Array.from(seam)),
        repairedKind: sha(repaired),
        onePass: first.length,
        onePassKind: sha(onePass),
      });
    }
  }
  // The surface adapter: elevation and moisture as Float32 from exact fractions.
  for (const [width, height] of sizes) {
    const world = syntheticWorld({ width, height, speckle: false });
    const total = width * height;
    const elevation = new Float32Array(total);
    const moisture = new Float32Array(total);
    const reference = new Uint8Array(total);
    for (let y = 0; y < height; y++)
      for (let x = 0; x < width; x++) {
        const p = y * width + x;
        elevation[p] =
          world.kind[p] === 1
            ? (((x * 131 + y * 71) % 1000) / 1000) * 1.05 - 0.02
            : -(((x * 17 + y * 29) % 100) / 100);
        moisture[p] = ((x * 37 + y * 23) % 1001) / 1000 - 0.01;
        reference[p] = (x * 7 + y * 3) % 12;
      }
    const surfaceVariants: Array<[string, Uint8Array | undefined, Uint8Array | undefined]> = [
      ['plain', undefined, undefined],
      ['reference', reference, undefined],
      ['heights', undefined, world.heights],
      ['reference-heights', reference, world.heights],
    ];
    for (const [variant, referenceTerrain, heights] of surfaceVariants) {
      const fields = surfacePartitionFields({
        width,
        height,
        kind: world.kind,
        elevation,
        moisture,
        riverPixels: world.rivers,
        ...(referenceTerrain === undefined ? {} : { referenceTerrain }),
        ...(heights === undefined ? {} : { heights }),
      });
      cases.push({
        name: `surface-${width}x${height}-${variant}`,
        width,
        height,
        variant,
        hashes: fieldHashes(fields),
      });
    }
  }
  await write(directory, 'c1-fields', { cases });
  console.log(`c1-fields: ${cases.length} cases`);
}

// ---------------------------------------------------------------------------------------------
// Group 2: geography fields and the terrain lines.

function geographyModel(): GeographyModelInput {
  return {
    version: 1,
    seas: [
      {
        id: 'outer_sea',
        name: 'Outer Sea',
        polygons: [
          [
            [0, 0],
            [1, 0],
            [1, 1],
            [0, 1],
          ],
        ],
      },
      {
        id: 'inner_gulf',
        name: 'Inner Gulf',
        polygons: [
          [
            [0.55, 0.55],
            [0.8, 0.55],
            [0.8, 0.9],
            [0.55, 0.9],
          ],
        ],
      },
    ],
    lands: [
      {
        id: 'main',
        polygons: [
          [
            [0.1, 0.2],
            [0.9, 0.2],
            [0.9, 0.8],
            [0.1, 0.8],
          ],
        ],
      },
    ],
    regions: [
      {
        id: 'west',
        name: 'West',
        polygons: [
          [
            [0, 0],
            [0.5, 0],
            [0.5, 1],
            [0, 1],
          ],
        ],
        density: { provinceAreaPx: 90, provincesPerState: [3, 5, 8] },
      },
      {
        id: 'east',
        name: 'East',
        polygons: [
          [
            [0.5, 0],
            [1, 0],
            [1, 1],
            [0.5, 1],
          ],
        ],
      },
      { id: 'unplaced' },
    ],
    ranges: [
      {
        id: 'wall',
        path: [
          [0.3, 0.1],
          [0.3, 0.9],
        ],
        halfWidth: 0.01,
        profile: 'wall',
        barrier: 'impassable',
      },
      {
        id: 'bend',
        path: [
          [0.6, 0.25],
          [0.68, 0.4],
          [0.62, 0.6],
          [0.75, 0.75],
        ],
        halfWidth: 0.015,
        barrier: 'impassable',
      },
      {
        id: 'soft',
        path: [
          [0.7, 0.1],
          [0.7, 0.9],
        ],
        halfWidth: 0.01,
      },
    ],
  } as unknown as GeographyModelInput;
}

{
  const cases: Array<Record<string, unknown>> = [];
  const width = 512;
  const height = 256;
  const resolution = resolveGeography(geographyModel(), {
    frame: { width, height },
    hasReference: false,
    operationId: 'partition-parity',
  });
  if (!resolution.valid)
    throw new Error(resolution.diagnostics.map(({ message }) => message).join('; '));
  const geography = resolution.geography;
  const kind = new Uint8Array(width * height);
  for (let y = 51; y < 205; y++) for (let x = 52; x < 460; x++) kind[y * width + x] = 1;
  // A lake inside the east region.
  for (let y = 100; y < 120; y++) for (let x = 380; x < 400; x++) kind[y * width + x] = 2;
  const heights = new Uint8Array(width * height).fill(89);
  for (let p = 0; p < heights.length; p++) if (kind[p] === 1) heights[p] = 100 + ((p * 7) % 60);
  const base = partitionFieldsFromBitmaps({ width, height, kind, heights });
  for (const stripRows of [undefined, 64, 37]) {
    const fields = partitionFieldsFromGeography(
      base,
      geography,
      stripRows === undefined ? {} : { stripRows },
    );
    cases.push({
      name: `geography-strips-${stripRows ?? 'default'}`,
      stripRows: stripRows ?? null,
      hashes: fieldHashes(fields),
      regions: plain(fields.regions),
    });
  }
  // Terrain lines from a formula: flags cycle through every combination.
  const flags = [16, 32, 2, 1, 4, 8, 18, 0];
  const sources = new Uint8Array(width * height);
  const strength = new Uint8Array(width * height);
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      sources[y * width + x] = flags[(x * 5 + y * 3) % 8]!;
      strength[y * width + x] = (x * y) % 256;
    }
  const lines: BarrierField = { width, height, strength, sources };
  const withGeography = partitionFieldsFromGeography(base, geography);
  const full = partitionFieldsWithTerrainLines(withGeography, lines);
  cases.push({
    name: 'geography-and-lines',
    hashes: fieldHashes(full),
    regions: plain(full.regions),
  });
  let refusal: { code: string; message: string; details: unknown } | null = null;
  try {
    partitionFieldsWithTerrainLines(base, { ...lines, width: width / 2 });
  } catch (error) {
    if (!(error instanceof ServiceError)) throw error;
    refusal = { code: error.code, message: error.message, details: plain(error.details) };
  }
  cases.push({ name: 'lines-refusal', refusal });
  await write(directory, 'c1-geography', {
    width,
    height,
    geography: plain(geography),
    cases,
  });
  console.log(`c1-geography: ${cases.length} cases`);
}

// ---------------------------------------------------------------------------------------------
// Group 3: seeds and watershed.

{
  const cases: Array<Record<string, unknown>> = [];
  const width = 320;
  const height = 200;
  const world = syntheticWorld({ width, height, speckle: false });
  const barrier = new Uint8Array(width * height);
  const step = new Uint16Array(width * height);
  const regionId = new Uint16Array(width * height);
  const terrainClass = new Uint8Array(width * height);
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      const p = y * width + x;
      barrier[p] = (x * 11 + y * 5) % 97 === 0 || x === 100 ? 200 : (x + y) % 90;
      step[p] = 256 + ((x * 7 + y * 3) % 5) * 64 + (x === 90 ? 3000 : 0);
      regionId[p] = x < width / 2 ? 1 : 2;
      terrainClass[p] = (x >> 4) % 4;
    }
  const areaAt = (pixel: number): number => 200 + (((pixel % width) >> 4) % 4) * 150;
  const seedCases: Array<{ name: string; wanted: number; withBarrier: boolean; limit?: number }> = [
    { name: 'land', wanted: 1, withBarrier: true },
    { name: 'land-limit-120', wanted: 1, withBarrier: true, limit: 120 },
    { name: 'sea', wanted: 0, withBarrier: false },
    { name: 'lake', wanted: 2, withBarrier: false },
  ];
  const seedSets: Record<string, Int32Array> = {};
  for (const salt of [17, 29]) {
    for (const seed of [3, 4_294_967_303, 12_345]) {
      for (const seedCase of seedCases) {
        const seeds = placeSeeds({
          width,
          height,
          kind: world.kind,
          wanted: seedCase.wanted,
          areaAt,
          minArea: seedCase.wanted === 2 ? 60 : 200,
          ...(seedCase.withBarrier ? { barrier } : {}),
          ...(seedCase.limit === undefined ? {} : { avoidBarrierAbove: seedCase.limit }),
          seed,
          salt,
        });
        seedSets[`${seedCase.name}-${seed}-${salt}`] = seeds;
        cases.push({
          name: `seeds-${seedCase.name}-${seed}-${salt}`,
          seedCase,
          seed,
          salt,
          count: seeds.length,
          hash: sha(seeds),
        });
      }
    }
  }
  const watershedSeeds = seedSets['land-3-17']!;
  const everySeed = Int32Array.from([
    ...seedSets['land-3-17']!,
    ...seedSets['sea-3-17']!,
    ...seedSets['lake-3-17']!,
  ]);
  const watershedCases: Array<{
    name: string;
    seeds: Int32Array;
    regions: boolean;
    terrain: boolean;
  }> = [
    { name: 'land-plain', seeds: watershedSeeds, regions: false, terrain: false },
    { name: 'land-regions', seeds: watershedSeeds, regions: true, terrain: false },
    { name: 'land-terrain', seeds: watershedSeeds, regions: false, terrain: true },
    { name: 'land-both', seeds: watershedSeeds, regions: true, terrain: true },
    { name: 'every-kind', seeds: everySeed, regions: true, terrain: true },
  ];
  for (const watershed of watershedCases) {
    const labels = weightedWatershed({
      width,
      height,
      kind: world.kind,
      step,
      ...(watershed.regions ? { regionId, regionPenalty: 3_000 } : {}),
      ...(watershed.terrain ? { terrainClass, terrainPenalty: 30 } : {}),
      seeds: watershed.seeds,
    });
    cases.push({
      name: `watershed-${watershed.name}`,
      watershed,
      seedCount: watershed.seeds.length,
      hash: sha(labels),
      labelled: labels.reduce((n, v) => (v >= 0 ? n + 1 : n), 0),
    });
  }
  await write(directory, 'c1-seeds', { width, height, cases });
  console.log(`c1-seeds: ${cases.length} cases`);
}

// ---------------------------------------------------------------------------------------------
// Group 4: tuning.

{
  const cases: Array<Record<string, unknown>> = [];
  const base: PartitionBase = {
    width: 2048,
    height: 1024,
    landProvincePixels: 400,
    seaProvincePixels: 2500,
    provincesPerState: 6,
    landProvincesPerRegion: 25,
    seaProvincesPerRegion: 10,
  };
  const small: PartitionBase = { ...base, width: 256, height: 256 };
  const odd: PartitionBase = {
    ...base,
    landProvincePixels: 133.7,
    provincesPerState: 4.5,
    landProvincesPerRegion: 17.3,
    seaProvincesPerRegion: 1,
  };
  const tunings: Array<[string, PartitionTuning | undefined, PartitionBase]> = [
    ['none', undefined, base],
    ['empty', {}, base],
    ['odd-base', undefined, odd],
    [
      'explicit-bands',
      {
        landArea: { fertile: 90, hills: 300, mountain: 700, waste: 1000 },
        seaArea: { coastal: 800, open: 5000 },
        provincesPerState: [6, 12],
        regionSize: [20, 45],
        barrierStrength: 30,
        minProvincePixels: 50,
        narrowStraitPx: 16,
      },
      base,
    ],
    ['partial-land', { landArea: { hills: 500 } }, base],
    ['lake', { lakeArea: 14000 }, base],
    ['lake-small-map', { lakeArea: 14000 }, { ...base, width: 5632, height: 2048 }],
    [
      'area-by-row',
      {
        areaByRow: [
          [0, 3],
          [0.3, 1.6],
          [0.45, 1],
          [1, 1],
        ],
      },
      base,
    ],
    ['states-range', { provincesPerState: [3, 6], regionSize: [10, 30] }, odd],
    ['strength-0', { barrierStrength: 0 }, base],
    ['strength-60', { barrierStrength: 60.5 }, base],
    ['fractional-lake', { lakeArea: 3333.5, minProvincePixels: 25 }, odd],
    ['fertile-over-hills', { landArea: { fertile: 900, hills: 300 } }, base],
    ['hills-over-mountain', { landArea: { hills: 500, mountain: 400 } }, base],
    ['fertile-under-min', { landArea: { fertile: 30 }, minProvincePixels: 60 }, base],
    ['coastal-over-open', { seaArea: { coastal: 5000, open: 1000 } }, base],
    ['coastal-under-min', { seaArea: { coastal: 10 } }, base],
    ['lake-under-min', { lakeArea: 50, minProvincePixels: 60 }, base],
    ['states-reversed', { provincesPerState: [9, 3] }, base],
    ['region-reversed', { regionSize: [40, 10] }, base],
    ['too-small', { minProvincePixels: 400 }, small],
    ['min-too-low', { minProvincePixels: 12 }, base],
    ['strength-90', { barrierStrength: 90 }, base],
    ['strait-2', { narrowStraitPx: 2 }, base],
    ['strait-fraction', { narrowStraitPx: 10.5 }, base],
    [
      'by-row-unordered',
      {
        areaByRow: [
          [0.5, 2],
          [0.4, 1],
        ],
      },
      base,
    ],
    ['by-row-empty', { areaByRow: [] }, base],
    ['by-row-factor', { areaByRow: [[0.5, 9]] }, base],
  ];
  for (const [name, tuning, input] of tunings) {
    try {
      const resolved = resolvePartitionTuning(tuning, input);
      cases.push({ name, tuning: tuning ?? null, base: input, resolved: plain(resolved) });
    } catch (error) {
      if (!(error instanceof ServiceError)) throw error;
      cases.push({
        name,
        tuning: tuning ?? null,
        base: input,
        refusal: { code: error.code, message: error.message, details: plain(error.details) },
      });
    }
  }
  await write(directory, 'c1-tuning', { cases });
  console.log(`c1-tuning: ${cases.length} cases`);
}

// ---------------------------------------------------------------------------------------------
// Group 5: the world partition and the clustering.

{
  const cases: Array<Record<string, unknown>> = [];
  const worlds: Array<{
    name: string;
    width: number;
    height: number;
    seed: number;
    model: boolean;
    pins: number;
    tuning?: PartitionTuning;
    base: Omit<PartitionBase, 'width' | 'height'>;
  }> = [
    {
      name: 'plain',
      width: 384,
      height: 256,
      seed: 7,
      model: false,
      pins: 0,
      base: {
        landProvincePixels: 300,
        seaProvincePixels: 1500,
        provincesPerState: 6,
        landProvincesPerRegion: 25,
        seaProvincesPerRegion: 10,
      },
    },
    {
      name: 'model',
      width: 384,
      height: 256,
      seed: 4,
      model: true,
      pins: 0,
      base: {
        landProvincePixels: 300,
        seaProvincePixels: 1500,
        provincesPerState: 6,
        landProvincesPerRegion: 25,
        seaProvincesPerRegion: 10,
      },
    },
    {
      name: 'model-tuned-pins',
      width: 320,
      height: 200,
      seed: 11,
      model: true,
      pins: 3,
      tuning: { provincesPerState: [3, 8], regionSize: [10, 30], barrierStrength: 35 },
      base: {
        landProvincePixels: 200,
        seaProvincePixels: 1200,
        provincesPerState: 5,
        landProvincesPerRegion: 20,
        seaProvincesPerRegion: 8,
      },
    },
  ];
  for (const spec of worlds) {
    const { width, height } = spec;
    const world = syntheticWorld({ width, height, speckle: false });
    // The mask is smoothed first, as the generator does before it partitions.
    smoothDiagonalContacts(world.kind, width, height);
    repairSeamCorners(world.kind, width, height);
    const planes = modelPlanes(width, height);
    let fields = partitionFieldsFromBitmaps({
      width,
      height,
      kind: world.kind,
      heights: world.heights,
      rivers: world.rivers,
      terrain: world.terrain,
      moisture: world.moisture,
      ...(spec.model
        ? { regionId: planes.regionId, regions: regionTable(), barrier: planes.barrier }
        : {}),
    });
    // Pins: the first `pins` land pixels on every 997th land pixel, so no two are near.
    const pins: number[] = [];
    let counter = 0;
    for (let p = 0; p < width * height && pins.length < spec.pins; p++)
      if (world.kind[p] === 1 && counter++ % 997 === 0 && p > width * 20) pins.push(p);
    const tuning = resolvePartitionTuning(spec.tuning, { ...spec.base, width, height });
    const partition = partitionWorld({
      fields,
      tuning,
      seed: spec.seed,
      ...(pins.length === 0 ? {} : { pins }),
    });
    fields = partition.fields;
    const land: number[] = [];
    const sea: number[] = [];
    partition.provinces.kind.forEach((value, id) => {
      if (value === 1) land.push(id);
      else if (value === 0) sea.push(id);
    });
    const pairs = (map: Map<number, number>): number[] => [...map].flat();
    const states = clusterStates(partition, land);
    // A subset in reverse order: the TS sorts members itself.
    const subset = land.filter((id) => id % 3 !== 0).reverse();
    const subsetStates = clusterStates(partition, subset);
    const landRegions = clusterRegions(partition, land, 'land');
    const seaRegions = clusterRegions(partition, sea, 'sea');
    cases.push({
      name: spec.name,
      spec: { ...spec, tuning: spec.tuning ?? null },
      pins,
      resolved: plain(tuning),
      provinceCount: partition.provinces.kind.length,
      pixel: sha(partition.provinces.pixel),
      barrier: sha(partition.barrier),
      provinceRegion: sha(partition.provinceRegion),
      provinceGround: sha(partition.provinceGround),
      states: { count: states.size, hash: sha(JSON.stringify(pairs(states))) },
      subsetStates: { count: subsetStates.size, hash: sha(JSON.stringify(pairs(subsetStates))) },
      landRegions: { count: landRegions.size, hash: sha(JSON.stringify(pairs(landRegions))) },
      seaRegions: { count: seaRegions.size, hash: sha(JSON.stringify(pairs(seaRegions))) },
      statistics: plain(partition.statistics),
      notes: plain(partition.notes),
    });
  }
  await write(directory, 'c1-world', { cases });
  console.log(`c1-world: ${cases.length} cases`);
}
