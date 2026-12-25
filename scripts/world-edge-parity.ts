/**
 * World edge, drainage and realms parity fixtures (packet at5-map-world, part D): runs the
 * TypeScript `resolveEdge`, `applyEdgePolicy`, `assertFeaturesOutsideBand`, the edge helpers,
 * `generateWorldDrainage`, `checkRealmPoints`, `resolveRealmRules` and `assignUnreachedRealmLand`
 * on project-owned synthetic inputs and writes the inputs' parameters and the SHA-256 of every
 * output array to `engine/crates/map/tests/fixtures/world-edge-parity/`. The Rust test
 * `engine/crates/map/tests/world_edge_parity.rs` rebuilds the same inputs from the same integer
 * rules and must reproduce every value bit for bit. Run it again whenever the TypeScript changes:
 *
 *   npx tsx scripts/world-edge-parity.ts
 */
import { createHash } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { generateWorldDrainage } from '../src/hoi4_agent_tools/map/world-drainage.js';
import {
  ambientObjectText,
  applyEdgePolicy,
  assertFeaturesOutsideBand,
  edgeWaterDarkness,
  frameBorderPositions,
  resolveEdge,
  rimHeight,
  rimStrength,
  wallRowKinds,
  WALL_TERRAIN_KINDS,
  type EdgeInput,
  type EdgeSpec,
  type WallTerrainKind,
} from '../src/hoi4_agent_tools/map/world-edge.js';
import {
  assignUnreachedRealmLand,
  checkRealmPoints,
  realmPointsError,
  resolveRealmRules,
} from '../src/hoi4_agent_tools/map/world-realms.js';
import type { WorldRealms } from '../src/hoi4_agent_tools/map/world.js';

const directory = path.resolve('engine', 'crates', 'map', 'tests', 'fixtures', 'world-edge-parity');
await mkdir(directory, { recursive: true });

function sha(data: Uint8Array | Buffer): string {
  return createHash('sha256').update(data).digest('hex');
}
function shaBytes(data: Uint8Array | Float32Array | Float64Array): string {
  return sha(Buffer.from(data.buffer, data.byteOffset, data.byteLength));
}

/** The integer hash every generated input uses; the Rust test has the same function. */
function mix(a: number, b: number, c: number): number {
  let h =
    Math.imul(a | 0, 0x85ebca6b) ^ Math.imul(b | 0, 0xc2b2ae35) ^ Math.imul(c | 0, 0x27d4eb2f);
  h = Math.imul(h ^ (h >>> 15), 0x2c1b3c6d);
  h = Math.imul(h ^ (h >>> 12), 0x297a2d39);
  return (h ^ (h >>> 15)) >>> 0;
}

/**
 * `landscape-v1`: 16-pixel blocks are land with probability `landPercent`, a few 8-pixel blocks of
 * land are lakes, single pixels of land are dropped at 3%. Land heights run 0.05 to 0.95, water
 * heights 0 to -1 (exclusive).
 */
function landscape(width: number, height: number, salt: number, landPercent: number) {
  const kind = new Uint8Array(width * height);
  const elevation = new Float32Array(width * height);
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) {
      const p = y * width + x;
      let value = mix(x >> 4, y >> 4, salt) % 100 < landPercent ? 1 : 0;
      if (value === 1 && mix(x >> 3, y >> 3, salt + 1) % 100 < 4) value = 2;
      if (value === 1 && mix(x, y, salt + 4) % 100 < 3) value = 0;
      kind[p] = value;
      elevation[p] =
        value === 0 || value === 2
          ? -((mix(x, y, salt + 3) % 1000) / 1000)
          : 0.05 + 0.9 * ((mix(x, y, salt + 2) % 1000) / 1000);
    }
  return { kind, elevation };
}

/** The island of the TS drainage tests: land inside a 2 pixel margin, rising 1/20 per pixel. */
function island(width: number, height: number, flat: boolean) {
  const kind = new Uint8Array(width * height);
  const elevation = new Float32Array(width * height).fill(-0.2);
  for (let y = 2; y < height - 2; y += 1)
    for (let x = 2; x < width - 2; x += 1) {
      const pixel = y * width + x;
      kind[pixel] = 1;
      const inland = Math.min(x - 1, y - 1, width - 2 - x, height - 2 - y);
      elevation[pixel] = flat ? 0.45 : Math.min(1, inland / 20);
    }
  return { kind, elevation };
}

/** `ridges-v1`: the island with a ridge, a bump and a lake, so routes have to detour. */
function ridges(width: number, height: number, salt: number) {
  const { kind, elevation } = island(width, height, false);
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) {
      const p = y * width + x;
      if (kind[p] !== 1) continue;
      elevation[p] = Math.min(1, elevation[p]! + (mix(x >> 2, y >> 2, salt) % 100) / 400);
      if (x === Math.floor(width / 2) && y > 4 && y < height - 6) elevation[p] = 0.97;
      if ((x - 20) ** 2 + (y - 18) ** 2 < 30) {
        kind[p] = 2;
        elevation[p] = -0.1;
      }
    }
  return { kind, elevation };
}

// ---------------------------------------------------------------------------------------------
// resolveEdge

interface WallSegmentInput {
  y0: number;
  y1: number;
  kind: WallTerrainKind;
}
const resolveInputs: Array<{ input: EdgeInput | null; width: number; height: number }> = [
  { input: null, width: 1024, height: 512 },
  { input: {}, width: 5120, height: 2560 },
  { input: {}, width: 1024, height: 512 },
  { input: {}, width: 256, height: 256 },
  { input: {}, width: 5632, height: 2048 },
  { input: {}, width: 4096, height: 1776 },
  { input: { mode: 'rim' }, width: 5120, height: 2560 },
  { input: { mode: 'rim', rimPx: 48 }, width: 256, height: 256 },
  { input: { mode: 'rim', rimPx: 300 }, width: 1024, height: 512 },
  { input: { mode: 'wall' }, width: 5120, height: 2560 },
  { input: { mode: 'wall', rimPx: 100 }, width: 256, height: 128 },
  { input: { mode: 'wall', rimPx: 48, polarPx: 0 }, width: 256, height: 256 },
  { input: { mode: 'wall', wallTerrain: 'auto' }, width: 2048, height: 1024 },
  {
    input: {
      mode: 'wall',
      wallTerrain: [
        { y0: 0, y1: 100, kind: 'snow' },
        { y0: 100.5, y1: 400, kind: 'desert' },
      ] satisfies WallSegmentInput[],
    },
    width: 2048,
    height: 1024,
  },
  { input: { mode: 'rim', wallTerrain: 'auto' }, width: 5120, height: 2560 },
  { input: { mode: 'sea-band', wallTerrain: 'auto' }, width: 5120, height: 2560 },
  { input: { mode: 'none', bandPx: 99 }, width: 1024, height: 512 },
  { input: { mode: 'none', bandPx: 2000 }, width: 1024, height: 512 },
  { input: { bandPx: 257 }, width: 1024, height: 512 },
  { input: { bandPx: 2000 }, width: 1024, height: 512 },
  { input: { polarPx: 200 }, width: 1024, height: 512 },
  { input: { polarPx: 128 }, width: 1024, height: 512 },
  { input: { bandPx: 0, polarPx: 0 }, width: 1024, height: 512 },
  { input: { bandPx: 33.5, polarPx: 12.25 }, width: 1024, height: 512 },
  { input: { bandPx: 32, polarPx: 12 }, width: 256, height: 128 },
  { input: { mode: 'wall', rimPx: 0, polarPx: 0 }, width: 1000, height: 333 },
  { input: {}, width: 1001, height: 333 },
  { input: {}, width: 7, height: 5 },
];
const resolveCases = resolveInputs.map(({ input, width, height }) => {
  try {
    return {
      input,
      width,
      height,
      result: resolveEdge(input ?? undefined, width, height) as EdgeSpec,
    };
  } catch (error) {
    const e = error as { code: string; message: string; details?: unknown };
    return {
      input,
      width,
      height,
      error: { code: e.code, message: e.message, details: e.details },
    };
  }
});

// ---------------------------------------------------------------------------------------------
// applyEdgePolicy

interface ApplyCase {
  name: string;
  width: number;
  height: number;
  salt: number;
  landPercent: number;
  input: EdgeInput | null;
  seed: number;
  minimumIsland: number;
}
const applyCases: ApplyCase[] = [
  {
    name: 'band-small',
    width: 256,
    height: 128,
    salt: 11,
    landPercent: 70,
    input: { bandPx: 32, polarPx: 12 },
    seed: 7,
    minimumIsland: 40,
  },
  {
    name: 'band-sinking',
    width: 256,
    height: 128,
    salt: 12,
    landPercent: 55,
    input: { bandPx: 32, polarPx: 12 },
    seed: 7,
    minimumIsland: 4000,
  },
  {
    name: 'band-default',
    width: 512,
    height: 256,
    salt: 13,
    landPercent: 75,
    input: {},
    seed: 3,
    minimumIsland: 40,
  },
  {
    name: 'band-large-seed',
    width: 384,
    height: 200,
    salt: 14,
    landPercent: 65,
    input: { bandPx: 50 },
    seed: 4294967299,
    minimumIsland: 120,
  },
  {
    name: 'band-negative-seed',
    width: 300,
    height: 160,
    salt: 15,
    landPercent: 80,
    input: { bandPx: 40, polarPx: 20 },
    seed: -12345,
    minimumIsland: 300,
  },
  {
    name: 'band-no-polar',
    width: 300,
    height: 160,
    salt: 16,
    landPercent: 80,
    input: { bandPx: 40, polarPx: 0 },
    seed: 99,
    minimumIsland: 40,
  },
  {
    name: 'rim',
    width: 256,
    height: 256,
    salt: 17,
    landPercent: 70,
    input: { mode: 'rim', rimPx: 48 },
    seed: 5,
    minimumIsland: 40,
  },
  {
    name: 'rim-polar-only',
    width: 400,
    height: 240,
    salt: 18,
    landPercent: 90,
    input: { mode: 'rim', rimPx: 60, polarPx: 30 },
    seed: 8,
    minimumIsland: 500,
  },
  {
    name: 'wall',
    width: 256,
    height: 256,
    salt: 19,
    landPercent: 60,
    input: { mode: 'wall', rimPx: 48, polarPx: 0 },
    seed: 5,
    minimumIsland: 40,
  },
  {
    name: 'wall-polar',
    width: 512,
    height: 256,
    salt: 20,
    landPercent: 70,
    input: { mode: 'wall' },
    seed: 21,
    minimumIsland: 200,
  },
  {
    name: 'wall-wide',
    width: 400,
    height: 200,
    salt: 21,
    landPercent: 50,
    input: { mode: 'wall', rimPx: 100, polarPx: 10 },
    seed: 1234567,
    minimumIsland: 10,
  },
  {
    name: 'none',
    width: 128,
    height: 128,
    salt: 22,
    landPercent: 60,
    input: null,
    seed: 1,
    minimumIsland: 40,
  },
  {
    name: 'sea-all-water',
    width: 128,
    height: 96,
    salt: 23,
    landPercent: 0,
    input: {},
    seed: 1,
    minimumIsland: 40,
  },
  {
    name: 'wide-ramp',
    width: 1200,
    height: 400,
    salt: 24,
    landPercent: 72,
    input: { bandPx: 150, polarPx: 60 },
    seed: 31,
    minimumIsland: 400,
  },
];
const applyOut = applyCases.map((c) => {
  const { kind, elevation } = landscape(c.width, c.height, c.salt, c.landPercent);
  const before = { kind: sha(kind), elevation: shaBytes(elevation) };
  const edge = resolveEdge(c.input ?? undefined, c.width, c.height);
  const result = applyEdgePolicy(kind, elevation, c.width, c.height, edge, c.seed, c.minimumIsland);
  return {
    ...c,
    before,
    edge,
    clearedLandPixels: result.clearedLandPixels,
    notes: result.notes,
    hashes: {
      kind: sha(kind),
      elevation: shaBytes(elevation),
      wall: result.wall === undefined ? null : sha(result.wall),
    },
  };
});

// ---------------------------------------------------------------------------------------------
// wallRowKinds on the walls above

const wallOut = applyCases
  .filter((c) => c.input?.mode === 'wall')
  .flatMap((c) => {
    const { kind, elevation } = landscape(c.width, c.height, c.salt, c.landPercent);
    const edge = resolveEdge(c.input ?? undefined, c.width, c.height);
    const result = applyEdgePolicy(
      kind,
      elevation,
      c.width,
      c.height,
      edge,
      c.seed,
      c.minimumIsland,
    );
    const wall = result.wall!;
    const landKind = (pixel: number): WallTerrainKind | undefined =>
      kind[pixel] === 1
        ? WALL_TERRAIN_KINDS[
            (mix((pixel % c.width) >> 3, Math.floor(pixel / c.width) >> 4, 99) % 11) % 8
          ]
        : undefined;
    const variants: Array<{ label: string; edge: EdgeSpec }> = [
      { label: 'auto', edge },
      {
        label: 'segments',
        edge: {
          ...edge,
          wallTerrain: [
            { y0: 10, y1: 40, kind: 'desert' },
            { y0: -5, y1: 3, kind: 'jungle' },
            { y0: c.height - 20, y1: c.height + 50, kind: 'marsh' },
            { y0: 60.5, y1: 80, kind: 'forest' },
          ],
        },
      },
    ];
    return variants.map(({ label, edge: used }) => {
      const kinds = wallRowKinds({ edge: used, width: c.width, height: c.height, wall, landKind });
      return {
        name: c.name,
        label,
        edge: used,
        west: kinds.west.join(','),
        east: kinds.east.join(','),
      };
    });
  });

// ---------------------------------------------------------------------------------------------
// Features, curves and text

const featureInputs: Array<{
  edge: { input: EdgeInput | null; width: number; height: number };
  features: Array<{ name: string; x: number; y: number; kind: string }>;
}> = [
  {
    edge: { input: { bandPx: 32, polarPx: 12 }, width: 256, height: 128 },
    features: [
      { name: 'Westhaven', x: 10, y: 60, kind: 'city' },
      { name: 'Inland', x: 120, y: 60, kind: 'city' },
    ],
  },
  {
    edge: { input: { bandPx: 32, polarPx: 12 }, width: 256, height: 128 },
    features: [{ name: 'Polarport', x: 100, y: 3, kind: 'city' }],
  },
  {
    edge: { input: { bandPx: 32, polarPx: 12 }, width: 256, height: 128 },
    features: [{ name: 'Edge Sea', x: 4, y: 4, kind: 'sea' }],
  },
  {
    edge: { input: null, width: 256, height: 128 },
    features: [{ name: 'Anywhere', x: 0, y: 0, kind: 'city' }],
  },
  {
    edge: { input: { mode: 'wall', rimPx: 48, polarPx: 0 }, width: 256, height: 256 },
    features: [
      { name: 'Wallhold', x: 20.4, y: 100.6, kind: 'city' },
      { name: 'Pole', x: 120, y: 2, kind: 'city' },
      { name: 'East', x: 250.5, y: 10.5, kind: 'city' },
    ],
  },
  {
    edge: { input: { mode: 'rim', rimPx: 48, polarPx: 12 }, width: 256, height: 256 },
    features: [
      { name: 'Seam', x: 2, y: 100, kind: 'city' },
      { name: 'South', x: 100, y: 250, kind: 'city' },
    ],
  },
  {
    edge: { input: { bandPx: 20, polarPx: 10 }, width: 400, height: 200 },
    features: Array.from({ length: 30 }, (_, i) => ({
      name: `Town ${i}`,
      x: i * 1.5 + 0.25,
      y: 100 + i,
      kind: 'city',
    })),
  },
];
const featureCases = featureInputs.map(({ edge, features }) => {
  const resolved = resolveEdge(edge.input ?? undefined, edge.width, edge.height);
  try {
    assertFeaturesOutsideBand(resolved, edge.width, edge.height, features);
    return { edge, features, ok: true };
  } catch (error) {
    const e = error as { code: string; message: string; details?: unknown };
    return { edge, features, error: { code: e.code, message: e.message, details: e.details } };
  }
});

const curveEdges: Array<{ input: EdgeInput | null; width: number; height: number }> = [
  { input: null, width: 256, height: 256 },
  { input: {}, width: 256, height: 256 },
  { input: { mode: 'rim', rimPx: 48 }, width: 256, height: 256 },
  { input: { mode: 'wall', rimPx: 60, polarPx: 20 }, width: 300, height: 200 },
  { input: { bandPx: 77, polarPx: 33 }, width: 512, height: 256 },
];
const curves = curveEdges.map(({ input, width, height }) => {
  const edge = resolveEdge(input ?? undefined, width, height);
  const strength: number[] = [];
  const darkness: number[] = [];
  for (let x = 0; x < width; x += 7) strength.push(rimStrength(edge, width, x));
  for (let y = 0; y < height; y += 9)
    for (let x = 0; x < width; x += 11) darkness.push(edgeWaterDarkness(edge, width, height, x, y));
  const heights: number[] = [];
  for (let existing = 0; existing <= 255; existing += 5)
    for (const s of [0, 0.01, 0.3, 0.5, 0.77, 1]) heights.push(rimHeight(existing, s));
  return { input, width, height, strength, darkness, heights };
});
const textSizes = [
  [256, 256],
  [5120, 2560],
  [5632, 2048],
  [1001, 333],
  [4096, 1776],
];
const text = textSizes.map(([width, height]) => ({
  width,
  height,
  positions: frameBorderPositions(width!, height!),
  text: ambientObjectText(width!, height!),
}));

await writeFile(
  path.join(directory, 'edge.json'),
  `${JSON.stringify({ resolve: resolveCases, apply: applyOut, wall: wallOut, features: featureCases, curves, text })}\n`,
);
console.log(
  `edge: ${resolveCases.length} resolve, ${applyOut.length} apply, ${wallOut.length} wall looks, ${featureCases.length} feature, ${curves.length} curve, ${text.length} text cases`,
);

// ---------------------------------------------------------------------------------------------
// generateWorldDrainage

interface DrainageCase {
  name: string;
  width: number;
  height: number;
  shape: 'island' | 'flat' | 'ridges' | 'landscape' | 'landscape-all-land';
  salt: number;
  landPercent: number;
  seed: number;
  count: number;
  hints?: Array<Array<{ x: number; y: number }>>;
}
const diag = (x0: number, y0: number, x1: number, y1: number) => [
  { x: x0, y: y0 },
  { x: x1, y: y1 },
];
const drainageCases: DrainageCase[] = [
  {
    name: 'island-4',
    width: 48,
    height: 40,
    shape: 'island',
    salt: 0,
    landPercent: 0,
    seed: 1821,
    count: 4,
  },
  {
    name: 'island-seed2',
    width: 48,
    height: 40,
    shape: 'island',
    salt: 0,
    landPercent: 0,
    seed: 1936,
    count: 4,
  },
  {
    name: 'island-hints',
    width: 48,
    height: 40,
    shape: 'island',
    salt: 0,
    landPercent: 0,
    seed: 1821,
    count: 3,
    hints: [
      diag(24, 20, 24, 21),
      diag(5, 5, 30, 33),
      [
        { x: 0, y: 0 },
        { x: 0, y: 39 },
      ],
    ],
  },
  {
    name: 'island-many',
    width: 96,
    height: 80,
    shape: 'island',
    salt: 0,
    landPercent: 0,
    seed: 7,
    count: 40,
  },
  {
    name: 'island-zero',
    width: 48,
    height: 40,
    shape: 'island',
    salt: 0,
    landPercent: 0,
    seed: 7,
    count: 0,
  },
  {
    name: 'island-short',
    width: 8,
    height: 8,
    shape: 'island',
    salt: 0,
    landPercent: 0,
    seed: 7,
    count: 100,
  },
  {
    name: 'flat-seed-0',
    width: 30,
    height: 28,
    shape: 'flat',
    salt: 0,
    landPercent: 0,
    seed: 0,
    count: 2,
  },
  {
    name: 'flat-seed-neg',
    width: 30,
    height: 28,
    shape: 'flat',
    salt: 0,
    landPercent: 0,
    seed: -77,
    count: 2,
  },
  {
    name: 'flat-seed-large',
    width: 64,
    height: 50,
    shape: 'flat',
    salt: 0,
    landPercent: 0,
    seed: 123456789012,
    count: 6,
  },
  {
    name: 'flat-seed-big-neg',
    width: 64,
    height: 50,
    shape: 'flat',
    salt: 0,
    landPercent: 0,
    seed: -9007199254740991,
    count: 6,
  },
  {
    name: 'ridges',
    width: 80,
    height: 60,
    shape: 'ridges',
    salt: 5,
    landPercent: 0,
    seed: 11,
    count: 8,
  },
  {
    name: 'ridges-hints',
    width: 80,
    height: 60,
    shape: 'ridges',
    salt: 6,
    landPercent: 0,
    seed: 12,
    count: 5,
    hints: [diag(10, 10, 70, 50), diag(40, 5, 41, 55)],
  },
  {
    name: 'landscape-257x131',
    width: 257,
    height: 131,
    shape: 'landscape',
    salt: 31,
    landPercent: 70,
    seed: 3,
    count: 25,
  },
  {
    name: 'landscape-300x200',
    width: 300,
    height: 200,
    shape: 'landscape',
    salt: 32,
    landPercent: 80,
    seed: 4294967296,
    count: 60,
  },
  {
    name: 'landscape-hints',
    width: 300,
    height: 200,
    shape: 'landscape',
    salt: 33,
    landPercent: 75,
    seed: 5,
    count: 30,
    hints: [diag(20, 20, 280, 180), diag(150, 10, 150, 190), diag(5, 100, 295, 101)],
  },
  {
    name: 'landscape-512',
    width: 512,
    height: 300,
    shape: 'landscape',
    salt: 34,
    landPercent: 78,
    seed: 2026,
    count: 200,
  },
  {
    name: 'landscape-sealed',
    width: 64,
    height: 48,
    shape: 'landscape-all-land',
    salt: 35,
    landPercent: 100,
    seed: 9,
    count: 4,
  },
  {
    name: 'landscape-lakes-no-sea',
    width: 120,
    height: 90,
    shape: 'landscape-all-land',
    salt: 36,
    landPercent: 100,
    seed: 10,
    count: 6,
  },
];
function drainageInput(c: DrainageCase) {
  if (c.shape === 'island') return island(c.width, c.height, false);
  if (c.shape === 'flat') return island(c.width, c.height, true);
  if (c.shape === 'ridges') return ridges(c.width, c.height, c.salt);
  const { kind, elevation } = landscape(c.width, c.height, c.salt, c.landPercent);
  if (c.shape === 'landscape-all-land') {
    // Land everywhere; only the 4% lakes (water blocks) give outlets, and the dropped pixels.
    for (let p = 0; p < kind.length; p += 1) {
      if (kind[p] === 0) {
        kind[p] = 1;
        elevation[p] = 0.05 + 0.9 * ((mix(p, 0, c.salt + 9) % 1000) / 1000);
      }
    }
    if (c.name === 'landscape-sealed') {
      for (let p = 0; p < kind.length; p += 1) {
        if (kind[p] === 2) {
          kind[p] = 1;
          elevation[p] = 0.5;
        }
      }
    }
  }
  return { kind, elevation };
}
const drainageOut = drainageCases.map((c) => {
  const { kind, elevation } = drainageInput(c);
  const result = generateWorldDrainage({
    width: c.width,
    height: c.height,
    kind,
    elevation,
    seed: c.seed,
    count: c.count,
    ...(c.hints === undefined ? {} : { referenceRivers: c.hints }),
  });
  return {
    ...c,
    input: { kind: sha(kind), elevation: shaBytes(elevation) },
    count_out: result.count,
    warnings: result.warnings,
    hashes: { riverPixels: sha(result.riverPixels), elevation: shaBytes(result.elevation) },
  };
});
await writeFile(
  path.join(directory, 'drainage.json'),
  `${JSON.stringify({ cases: drainageOut })}\n`,
);
console.log(
  `drainage: ${drainageOut.length} cases, ${drainageOut.map((c) => c.count_out).join(',')} rivers`,
);

// ---------------------------------------------------------------------------------------------
// Realms

const RASTER = { width: 512, height: 256, cellW: 24, cellH: 20, salt: 77 };
function realmRaster() {
  const { width, height, cellW, cellH, salt } = RASTER;
  const columns = Math.ceil(width / cellW);
  const rows = Math.ceil(height / cellH);
  const pixelProvince = new Int32Array(width * height);
  const provinceSize = new Array<number>(columns * rows).fill(0);
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) {
      const id = Math.floor(y / cellH) * columns + Math.floor(x / cellW);
      pixelProvince[y * width + x] = id;
      provinceSize[id]! += 1;
    }
  const land = Array.from(
    { length: columns * rows },
    (_, id) => mix(id % columns, Math.floor(id / columns), salt) % 100 < 72,
  );
  return { width, height, columns, rows, pixelProvince, provinceSize, land };
}
const raster = realmRaster();
const point = (x: number, y: number) => ({ x, y });
const box = (l: number, t: number, r: number, b: number) => [
  point(l, t),
  point(r, t),
  point(r, b),
  point(l, b),
];
const landCells = raster.land.flatMap((isLand, id) => (isLand ? [id] : []));
function cellPoint(id: number, jitter: number) {
  const x =
    (id % raster.columns) * RASTER.cellW + RASTER.cellW / 2 + (mix(id, jitter, 1) % 9) - 4 + 0.5;
  const y =
    Math.floor(id / raster.columns) * RASTER.cellH +
    RASTER.cellH / 2 +
    (mix(id, jitter, 2) % 7) -
    3 +
    0.25;
  return point(x, y);
}
function randomRealms(k: number): WorldRealms {
  const count = 1 + (mix(k, 1, 500) % 5);
  const pick = () => landCells[mix(k, pickCounter++, 501) % landCells.length]!;
  let pickCounter = 0;
  const list = Array.from({ length: count }, (_, index) => {
    const capital =
      k % 7 === 3 && index === 0
        ? point((mix(k, 2, 502) % 600) - 20, (mix(k, 3, 503) % 300) - 20)
        : cellPoint(pick(), k + index);
    const seeds = mix(k, index, 504) % 3 === 0 ? [cellPoint(pick(), k + 100)] : undefined;
    const claimBox =
      mix(k, index, 505) % 3 === 0
        ? [
            box(
              mix(k, index, 506) % 400,
              mix(k, index, 507) % 200,
              400 + (mix(k, index, 508) % 112),
              200 + (mix(k, index, 509) % 56),
            ),
          ]
        : undefined;
    const exclude =
      mix(k, index, 510) % 4 === 0
        ? [
            box(
              mix(k, index, 511) % 300,
              mix(k, index, 512) % 150,
              200 + (mix(k, index, 513) % 300),
              100 + (mix(k, index, 514) % 156),
            ),
          ]
        : undefined;
    return {
      tag: `R${index}${String.fromCharCode(65 + (k % 26))}`,
      capital,
      ...(seeds === undefined ? {} : { seeds }),
      ...(claimBox === undefined ? {} : { claim: claimBox }),
      ...(exclude === undefined ? {} : { exclude }),
    };
  });
  const unowned =
    k % 3 === 0
      ? [
          box(
            mix(k, 1, 520) % 300,
            mix(k, 2, 521) % 150,
            250 + (mix(k, 3, 522) % 250),
            120 + (mix(k, 4, 523) % 136),
          ),
        ]
      : undefined;
  return { list, ...(unowned === undefined ? {} : { unowned }) };
}
// Hand-made lists first: the shapes of the realm tests of the repository.
const handMade: WorldRealms[] = [
  {
    list: [
      { tag: 'AAA', capital: point(80, 128) },
      { tag: 'BBB', capital: point(300, 128), claim: [box(200, 30, 260, 110)] },
    ],
    unowned: [box(150, 170, 230, 230)],
  },
  {
    list: [
      { tag: 'AAA', capital: point(80, 128) },
      { tag: 'BBB', capital: point(84, 128) },
      { tag: 'CCC', capital: point(440, 20) },
      { tag: 'DDD', capital: point(190, 200) },
    ],
    unowned: [box(150, 170, 230, 230)],
  },
  {
    list: [
      { tag: 'AAA', capital: point(80, 128), claim: [box(150, 40, 260, 120)] },
      { tag: 'BBB', capital: point(300, 128), claim: [box(200, 40, 280, 120)] },
    ],
  },
  {
    list: [
      { tag: 'AAA', capital: point(80.9, 128.9), seeds: [point(82.2, 128.1)] },
      { tag: 'BBB', capital: point(89.5, 128) },
    ],
  },
  { list: [{ tag: 'AAA', capital: point(80, 128), exclude: [box(40, 90, 120, 160)] }] },
];
const realmLists: WorldRealms[] = [
  ...handMade,
  ...Array.from({ length: 600 }, (_, k) => randomRealms(k)),
];

function jsonError(error: unknown) {
  const e = error as { code: string; message: string; details?: unknown };
  return { code: e.code, message: e.message, details: e.details };
}
const partOf = (id: number) =>
  ((id % raster.columns) >> 2) * 7 + (Math.floor(id / raster.columns) >> 2);
const centerOf = (id: number) =>
  point(
    (id % raster.columns) * RASTER.cellW + RASTER.cellW / 2 + (id % 5) * 0.1,
    Math.floor(id / raster.columns) * RASTER.cellH + RASTER.cellH / 2 + (id % 3) * 0.3,
  );
let kept = { ok: 0, refused: 0 };
const realmOut = realmLists.flatMap((realms, index) => {
  const problems = checkRealmPoints(realms, {
    width: raster.width,
    height: raster.height,
    land: (pixel) => raster.land[raster.pixelProvince[pixel]!]!,
  });
  const pointsError = problems.length > 0 ? jsonError(realmPointsError(problems)) : null;
  const base = { index, realms, problems, pointsError };
  let outcome: Record<string, unknown>;
  try {
    const rules = resolveRealmRules(realms, {
      width: raster.width,
      height: raster.height,
      pixelProvince: raster.pixelProvince,
      provinceSize: raster.provinceSize,
      isLand: (id) => raster.land[id] === true,
    });
    const assigned = (['nearest', 'one-owner', 'unowned'] as const).map((islands) => {
      const owner = new Map<number, number>();
      for (const [id, realm] of rules.forced) owner.set(id, realm);
      // Every third land cell is already held by a realm, as growth would leave it.
      for (const [position, id] of landCells.entries())
        if (
          position % 3 === 0 &&
          !owner.has(id) &&
          !rules.unowned.has(id) &&
          !rules.excluded[position % realms.list.length]!.has(id)
        )
          owner.set(id, position % realms.list.length);
      const unowned = new Set(rules.unowned);
      assignUnreachedRealmLand({
        landIds: landCells,
        owner,
        unowned,
        capitals: rules.capitals,
        excluded: rules.excluded,
        islands,
        part: partOf,
        center: centerOf,
      });
      return { islands, owner: [...owner], unowned: [...unowned].sort((a, b) => a - b) };
    });
    return {
      ...base,
      rules: {
        capitals: rules.capitals,
        forced: [...rules.forced],
        excluded: rules.excluded.map((set) => [...set].sort((a, b) => a - b)),
        unowned: [...rules.unowned].sort((a, b) => a - b),
      },
      assigned,
    };
  } catch (error) {
    return { ...base, error: jsonError(error) };
  }
});

// Numbers the realm code depends on: V8's Math.hypot and `** 2`.
const hypotInts = new Float64Array(121 * 121);
for (let dx = 0; dx <= 120; dx += 1)
  for (let dy = 0; dy <= 120; dy += 1) hypotInts[dx * 121 + dy] = Math.hypot(dx, dy);
const hypotReals = new Float64Array(30_000);
const hypotArgs = new Float64Array(60_000);
const squares = new Float64Array(20_000);
const squareArgs = new Float64Array(20_000);
for (let i = 0; i < 30_000; i += 1) {
  const a = (mix(i, 1, 900) / 4294967296 - 0.5) * 2000;
  const b = (mix(i, 2, 900) / 4294967296 - 0.5) * (i % 5 === 0 ? 2 : 2000);
  hypotArgs[i * 2] = a;
  hypotArgs[i * 2 + 1] = b;
  hypotReals[i] = Math.hypot(a, b);
}
for (let i = 0; i < 20_000; i += 1) {
  const a = (mix(i, 3, 901) / 4294967296) * 700;
  const b = (mix(i, 4, 901) / 4294967296) * 700;
  squareArgs[i] = a - b;
  squares[i] = (a - b) ** 2;
}
const numbers = {
  hypotInts: shaBytes(hypotInts),
  hypotReals: shaBytes(hypotReals),
  hypotArgs: shaBytes(hypotArgs),
  squares: shaBytes(squares),
  squareArgs: shaBytes(squareArgs),
};
await writeFile(
  path.join(directory, 'realms.json'),
  `${JSON.stringify({ raster: RASTER, cases: realmOut, numbers })}\n`,
);
console.log(
  `realms: ${realmOut.length} cases, ${realmOut.filter((c) => 'error' in c).length} refusals, ${realmOut.filter((c) => c.problems.length > 0).length} with point problems`,
);
