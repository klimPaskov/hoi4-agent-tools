/**
 * A new world from a compact description: land and sea, provinces, terrain, heights, rivers,
 * trees, colour maps, continents, strategic regions with weather, countries, states with their
 * population, buildings, resources and victory points, country history and flags, a start
 * bookmark, and localisation. Generation is deterministic for a seed. Positions and the supply
 * network are derived afterwards from the generated map by the shared planners in derived.ts.
 */
import { ServiceError } from '../core/result.js';
import { fractal2 } from './relief/math.js';
import { createBmp, type RgbColor } from './bmp.js';
import type { ReferenceWorldRaster } from './reference-world.js';
import { generateWorldDrainage } from './world-drainage.js';
import { generateWorldProvinces, type WorldProvinces } from './world-provinces.js';
import {
  clusterRegions,
  clusterStates,
  partitionWorldFromRequest,
  type WorldPartition,
} from './partition.js';
import { repairSeamCorners, smoothDiagonalContacts } from './partition-fields.js';
import {
  areaRowFactor,
  PARTITION_PROVINCE_ERROR,
  PARTITION_PROVINCE_WARNING,
} from './partition-tuning.js';
import { buildTerritoryAtoms, territoryGraphFromPartition } from './territory-graph.js';
import { growTerritory } from './territory.js';
import {
  geographyPartitionFields,
  provinceCountNote,
  surfacePartitionFields,
  type SurfacePartitionInput,
  type WorldPartitionSpec,
} from './world-partition.js';
import { climateLatitude, type WorldClimateInput } from './climate.js';
import { adjacencyRowText, adjacencyRulesText, type CrossingPlan } from './gameplay/crossings.js';
import { realmReachNotes } from './gameplay/reachability.js';
import { convertInlandSeas } from './gameplay/inland-sea.js';
import { planEconomy, type EconomyPlan } from './gameplay/economy.js';
import { prepareGameplay, type GameplayBase } from './gameplay/prepare.js';
import type { RailCostModel } from './derived.js';
import { fractal, lattice } from './world-noise.js';
import {
  calibratedColourMap,
  COLOUR_CLASSES,
  type ColourClass,
  type ColourMapProfile,
  type WorldLook,
} from './colormap.js';
import {
  ambientObjectText,
  applyEdgePolicy,
  assertFeaturesOutsideBand,
  edgeWaterDarkness,
  hasRimRange,
  RIM_COLOUR_FACTOR,
  rimHeight,
  rimStrength,
  WALL_TERRAIN_KINDS,
  wallRowKinds,
  type EdgeNote,
  type WallTerrainKind,
  type EdgeSpec,
} from './world-edge.js';
import { landDistanceField, lakeHeight, normalizeLakes, waterColourLevel } from './water.js';
import { DEFAULT_PAINTED_RELIEF, type PaintedReliefSettings } from './relief/painted-relief.js';
import { rowStrips, scanAreaStrip, type ResolvedGeography } from './geography/index.js';
import { overlayGeographyLakes, rasterizeGeographyKind } from './relief/land.js';
import {
  checkTerrainRiversWithRelief,
  synthesizeTerrain,
  type CheckedRelief,
  type SynthesizedTerrain,
} from './relief/terrain-synthesis.js';
import type { ReliefSettings } from './relief/macro-relief.js';
import {
  assignUnreachedRealmLand,
  checkRealmPoints,
  realmPointsError,
  resolveRealmRules,
} from './world-realms.js';

export interface WorldCountry {
  tag: string;
  name: string;
  adjective?: string;
  color?: RgbColor;
  /** Relative share of the land; default 1. */
  share?: number;
  ideology?: 'democratic' | 'communism' | 'fascism' | 'neutrality';
}

interface WorldPoint {
  x: number;
  y: number;
}
type WorldPolygon = ReadonlyArray<WorldPoint>;

/** A country the workspace owns: the world places it and writes none of its country files. */
export interface WorldRealm {
  tag: string;
  capital: WorldPoint;
  seeds?: readonly WorldPoint[] | undefined;
  claim?: readonly WorldPolygon[] | undefined;
  exclude?: readonly WorldPolygon[] | undefined;
}

/** Workspace-owned countries (ADR 0069); `countries` then carries their tags, names and weights. */
export interface WorldRealms {
  list: readonly WorldRealm[];
  unowned?: readonly WorldPolygon[];
  islands?: 'nearest' | 'one-owner' | 'unowned';
}

export interface WorldRealmSummary {
  tag: string;
  capitalState: number;
  capitalProvince: number;
  states: number[];
  provinces: number;
  landShare: number;
  targetShare: number;
}

export interface WorldSpec {
  worldName?: string;
  startingScenario?: boolean;
  width: number;
  height: number;
  seed: number;
  landCoverage: number;
  continents: number;
  /** Optional land outlines in top-left pixel coordinates; they replace generated land. */
  landPolygons?: ReadonlyArray<ReadonlyArray<{ x: number; y: number }>>;
  landProvincePixels: number;
  seaProvincePixels: number;
  /**
   * True when the caller gave neither province size: the sizes may then grow so the world stays
   * near the base game's province count instead of failing.
   */
  provinceSizesDefaulted?: boolean;
  provincesPerState: number;
  landProvincesPerRegion: number;
  seaProvincesPerRegion: number;
  countries: readonly WorldCountry[];
  /** When present the workspace owns the countries; `countries` lists them in the same order. */
  realms?: WorldRealms;
  continentNames?: readonly string[];
  /**
   * `keep` (default) also lists the continents of the active `continent.txt`; `drop` writes only
   * the generated continents and reports the dropped keys in `droppedContinents`.
   */
  inheritedContinents?: 'keep' | 'drop';
  /** Where land drawn as snow stays permanent snow; the rest is ordinary land with seasonal snow. */
  permanentSnow?: PermanentSnowInput;
  /** A temperature ramp from the top of the map to the bottom instead of the default equator. */
  climate?: WorldClimateInput;
  startDate: string;
  rivers: number;
  /** Resolved reference data is internal; callers provide a guarded workspace image path. */
  referenceSurface?: ReferenceWorldRaster;
  referenceCities?: ReadonlyArray<{ name: string; x: number; y: number; countryTag?: string }>;
  referenceLabels?: ReadonlyArray<{
    name: string;
    x: number;
    y: number;
    kind: 'state' | 'country' | 'city' | 'sea' | 'region' | 'mountain' | 'geography';
  }>;
  /** Resolved world edge policy (ADR 0061); absent keeps the previous behaviour. */
  edge?: EdgeSpec;
  /** Write the base map's north and south frame borders in `ambient_object.txt`. */
  ambientFrame?: boolean;
  /**
   * A resolved geography model (ADR 0056): land, relief and rivers are synthesised from it. The
   * model must have been resolved for this map size. A reference picture, when given, still
   * supplies the coast and the terrain classes.
   */
  geography?: ResolvedGeography;
  relief?: Partial<ReliefSettings>;
  /** Raise the relief toward the reference picture's painted classes (ZR-27); needs both inputs. */
  paintedRelief?: PaintedReliefSettings;
  /** Share of land pixels the river network covers (geography worlds); default 2%. */
  riverDensity?: number;
  /** Largest number of unnamed river systems (geography worlds); absent keeps every system. */
  riverCount?: number;
  /** `legacy` keeps the original flat tints; `calibrated` follows ADR 0054. */
  colormapProfile?: ColourMapProfile;
  look?: WorldLook;
  /**
   * Opt-in feature-aware provinces, states and regions (ADR 0058). Absent or `legacy` keeps the
   * warped Voronoi provinces and breadth-first clusters, byte for byte.
   */
  partition?: WorldPartitionSpec;
  /** Colour overrides by class for `look: 'custom'`. */
  colormapPalette?: Partial<Record<ColourClass, readonly [number, number, number]>>;
  /**
   * Also write a crossing for every narrow channel the model does not declare (ADR 0062); the
   * largest gap in pixels. Needs a geography.
   */
  autoStraits?: { maxGapPx: number };
  /**
   * `geography` (default for a geography world) plans ports, development, resources, victory
   * points and names from the model; `legacy` keeps the random economy (ADR 0063).
   */
  developmentModel?: 'geography' | 'legacy';
  /** Most impassable adjacency rows (default 2,000); lowered by tests of the limit. */
  impassableRowLimit?: number;
}

/** Installed base-game data that makes generated files match the game's conventions. */
export interface WorldContext {
  palettes: Partial<Record<'terrain' | 'rivers' | 'trees' | 'cities', RgbColor[]>>;
  /** Graphical terrain palette index for each provincial terrain type. */
  terrainIndex?: ReadonlyMap<string, number>;
  stateCategories?: ReadonlySet<string>;
  /** Every graphical terrain entry of the active `common/terrain` files, by index. */
  terrainEntries?: ReadonlyArray<{
    name: string;
    index: number;
    type: string;
    texture?: number;
    permSnow: boolean;
  }>;
  /** Entries never chosen because the engine draws no atlas tile for them (`texture = 255`). */
  unrenderedTerrain?: ReadonlyArray<{ name: string; index: number; type: string; reason: string }>;
  /** Existing identifiers remain declared for shared portrait and script references. */
  continentKeys?: readonly string[];
  inheritedCountryTags?: readonly string[];
  mapRoot: string;
  statesRoot: string;
  localisationRoot: string;
}

export interface WorldFile {
  relativePath: string;
  content: Buffer;
  mediaType: string;
}

/** A diagnostic raised while generating; the planner reports it with its code. */
export interface WorldNote {
  code: string;
  /** `error` only in a synthesis check, which reports every blocking problem together. */
  severity: 'error' | 'warning' | 'info';
  message: string;
  details?: Record<string, unknown>;
}

export interface GeneratedWorld {
  files: WorldFile[];
  /** The synthesised terrain and its fields, for worlds built from a geography model (ADR 0056). */
  terrain?: SynthesizedTerrain;
  /** Terrain-aware railway costs for `planSupplyRebuild` (geography worlds, ADR 0063). */
  railCost?: RailCostModel;
  /** The crossing and economy plans of a geography world, for reports and tests. */
  gameplay?: { crossings: CrossingPlan; economy: EconomyPlan | undefined };
  warnings: string[];
  notes: WorldNote[];
  summary: {
    width: number;
    height: number;
    landProvinces: number;
    seaProvinces: number;
    lakeProvinces: number;
    states: number;
    landRegions: number;
    seaRegions: number;
    countries: number;
    rivers: number;
  };
  /** Workspace-owned countries and the states nobody owns (ADR 0069). */
  realms?: { countries: WorldRealmSummary[]; unownedStates: number[] };
  /** Keys of the active `continent.txt` left out with `inheritedContinents: 'drop'`, sorted. */
  droppedContinents?: string[];
}

// ---------------------------------------------------------------------------------------------
// Deterministic randomness and noise

export class Random {
  #state: number;
  constructor(seed: number) {
    this.#state = (seed ^ 0x9e3779b9) >>> 0;
  }
  next(): number {
    this.#state = (this.#state + 0x6d2b79f5) >>> 0;
    let value = this.#state;
    value = Math.imul(value ^ (value >>> 15), value | 1);
    value ^= value + Math.imul(value ^ (value >>> 7), value | 61);
    return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
  }
  int(limit: number): number {
    return Math.floor(this.next() * limit);
  }
}

// ---------------------------------------------------------------------------------------------
// Raster helpers

const LAND = 1;
const SEA = 0;
const LAKE = 2;

function neighbors4(width: number, height: number, pixel: number): number[] {
  const x = pixel % width;
  const y = (pixel - x) / width;
  const result: number[] = [];
  if (x > 0) result.push(pixel - 1);
  if (x < width - 1) result.push(pixel + 1);
  if (y > 0) result.push(pixel - width);
  if (y < height - 1) result.push(pixel + width);
  return result;
}

/** Connected components of equal values; returns the component of each pixel and their sizes. */
function components(
  values: Uint8Array,
  width: number,
  height: number,
): { component: Int32Array; sizes: number[]; values: number[] } {
  const component = new Int32Array(values.length).fill(-1);
  const sizes: number[] = [];
  const kinds: number[] = [];
  const queue = new Int32Array(values.length);
  for (let start = 0; start < values.length; start += 1) {
    if (component[start] !== -1) continue;
    const id = sizes.length;
    let head = 0;
    let tail = 0;
    queue[tail++] = start;
    component[start] = id;
    while (head < tail) {
      const pixel = queue[head++]!;
      for (const next of neighbors4(width, height, pixel))
        if (component[next] === -1 && values[next] === values[start]) {
          component[next] = id;
          queue[tail++] = next;
        }
    }
    sizes.push(tail);
    kinds.push(values[start]!);
  }
  return { component, sizes, values: kinds };
}

function pointInPolygon(x: number, y: number, points: ReadonlyArray<{ x: number; y: number }>) {
  let inside = false;
  for (let index = 0, previous = points.length - 1; index < points.length; previous = index++) {
    const a = points[index]!;
    const b = points[previous]!;
    if (a.y > y !== b.y > y && x < ((b.x - a.x) * (y - a.y)) / (b.y - a.y) + a.x) inside = !inside;
  }
  return inside;
}

// ---------------------------------------------------------------------------------------------
// Land, water and height

interface Surface {
  kind: Uint8Array;
  elevation: Float32Array;
  moisture: Float32Array;
}

function generateSurface(spec: WorldSpec, random: Random): Surface {
  const { width, height } = spec;
  const total = width * height;
  const elevation = new Float32Array(total);
  const moisture = new Float32Array(total);
  const kind = new Uint8Array(total);
  const margin = Math.max(4, Math.round(width * 0.02));
  const polar = Math.max(4, Math.round(height * 0.05));
  const scale = Math.max(width, height) / 6;
  const centers = Array.from({ length: Math.max(1, spec.continents) }, () => ({
    x: margin * 3 + random.next() * (width - margin * 6),
    y: polar * 3 + random.next() * (height - polar * 6),
    radius:
      (0.55 + random.next() * 0.6) *
      Math.sqrt((width * height * spec.landCoverage) / Math.max(1, spec.continents) / Math.PI),
  }));
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) {
      const pixel = y * width + x;
      let blob = 0;
      for (const center of centers) {
        const distance = Math.hypot(x - center.x, y - center.y) / center.radius;
        blob = Math.max(blob, Math.exp(-distance * distance * 1.4));
      }
      const noise = fractal(spec.seed, x, y, scale);
      elevation[pixel] = spec.landPolygons === undefined ? blob * 0.65 + noise * 0.55 : noise;
      moisture[pixel] = fractal(spec.seed + 7919, x, y, scale * 0.8, 4);
    }
  if (spec.landPolygons !== undefined) {
    for (let y = 0; y < height; y += 1)
      for (let x = 0; x < width; x += 1)
        if (spec.landPolygons.some((polygon) => pointInPolygon(x + 0.5, y + 0.5, polygon)))
          kind[y * width + x] = LAND;
  } else {
    // The land threshold that gives the requested coverage.
    const sorted = Float32Array.from(elevation).sort();
    const threshold = sorted[Math.min(total - 1, Math.floor(total * (1 - spec.landCoverage)))]!;
    for (let pixel = 0; pixel < total; pixel += 1)
      kind[pixel] = elevation[pixel]! >= threshold ? LAND : SEA;
  }
  // Keep the wrapping east-west seam and the polar rows at sea, so no land touches an edge.
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1)
      if (x < margin || x >= width - margin || y < polar || y >= height - polar)
        kind[y * width + x] = SEA;
  // Tiny islands sink; enclosed water becomes land when small and a lake when large.
  const parts = components(kind, width, height);
  const minimumIsland = Math.max(40, Math.round(spec.landProvincePixels / 4));
  const ocean = new Set<number>();
  for (let x = 0; x < width; x += 1) ocean.add(parts.component[x]!);
  for (let pixel = 0; pixel < total; pixel += 1) {
    const part = parts.component[pixel]!;
    if (kind[pixel] === LAND && parts.sizes[part]! < minimumIsland) kind[pixel] = SEA;
    else if (kind[pixel] === SEA && !ocean.has(part))
      kind[pixel] = parts.sizes[part]! < spec.landProvincePixels * 1.5 ? LAND : LAKE;
  }
  // Normalised land height above the coast, and sea depth below it.
  const coastDistance = new Int32Array(total).fill(-1);
  const queue = new Int32Array(total);
  let head = 0;
  let tail = 0;
  for (let pixel = 0; pixel < total; pixel += 1)
    if (
      kind[pixel] === LAND &&
      neighbors4(width, height, pixel).some((next) => kind[next] !== LAND)
    ) {
      coastDistance[pixel] = 0;
      queue[tail++] = pixel;
    }
  while (head < tail) {
    const pixel = queue[head++]!;
    for (const next of neighbors4(width, height, pixel))
      if (coastDistance[next] === -1) {
        coastDistance[next] = coastDistance[pixel]! + 1;
        queue[tail++] = next;
      }
  }
  for (let pixel = 0; pixel < total; pixel += 1) {
    const inland = Math.min(1, (coastDistance[pixel] ?? 0) / 80);
    const x = pixel % width;
    const y = (pixel - x) / width;
    const ridges = Math.abs(fractal(spec.seed + 104729, x, y, scale / 2, 4) - 0.5) * 2;
    elevation[pixel] =
      kind[pixel] === LAND
        ? Math.min(1, inland * (0.12 + Math.pow(1 - ridges, 5) * 0.65))
        : -Math.min(1, (coastDistance[pixel] ?? 0) / 30);
  }
  return { kind, elevation, moisture };
}

/**
 * Surface of a world described by a geography model: land and lakes from the model (or lakes laid
 * over a reference picture's coast); elevation is filled in by the terrain synthesis later.
 */
/** Province count the vanilla map holds; defaulted sizes grow towards it. */
const PROVINCE_COUNT_GOAL = 13_000;

/**
 * Check the province count the sizes give before partitioning. Defaulted sizes above the warning
 * grow until the world holds about the base game's count; sizes the caller chose that give more
 * than the text tables allow are refused before any work.
 */
function provinceBudget(
  spec: WorldSpec,
  kind: Uint8Array,
): { landProvincePixels: number; seaProvincePixels: number; note?: WorldNote } {
  let land = 0;
  let water = 0;
  for (const value of kind)
    if (value === LAND) land += 1;
    else water += 1;
  const expected = land / spec.landProvincePixels + water / spec.seaProvincePixels;
  const sizes = {
    landProvincePixels: spec.landProvincePixels,
    seaProvincePixels: spec.seaProvincePixels,
  };
  if (expected <= PARTITION_PROVINCE_WARNING) return sizes;
  if (spec.provinceSizesDefaulted === true) {
    const factor = expected / PROVINCE_COUNT_GOAL;
    const landProvincePixels = Math.ceil(spec.landProvincePixels * factor);
    const seaProvincePixels = Math.ceil(spec.seaProvincePixels * factor);
    return {
      landProvincePixels,
      seaProvincePixels,
      note: {
        code: 'MAP_WORLD_PROVINCE_SIZE_RAISED',
        severity: 'info',
        message: `The default province sizes would give about ${Math.round(expected)} provinces on this much land; they were raised to ${landProvincePixels} land and ${seaProvincePixels} sea pixels for about ${PROVINCE_COUNT_GOAL}. Set landProvincePixels and seaProvincePixels to choose them`,
        details: { expectedProvinces: Math.round(expected), landProvincePixels, seaProvincePixels },
      },
    };
  }
  if (expected > PARTITION_PROVINCE_ERROR)
    throw new ServiceError(
      'MAP_PARTITION_PROVINCE_COUNT_HIGH',
      `landProvincePixels ${spec.landProvincePixels} and seaProvincePixels ${spec.seaProvincePixels} give about ${Math.round(expected)} provinces on this map, above the ${PARTITION_PROVINCE_ERROR} the text tables allow; raise them`,
      { expectedProvinces: Math.round(expected), maximum: PARTITION_PROVINCE_ERROR },
    );
  return sizes;
}

function geographySurface(
  spec: WorldSpec,
  geography: ResolvedGeography,
  reference: ReferenceWorldRaster | undefined,
): Surface {
  const { width, height } = spec;
  const total = width * height;
  const options = { width, height, seed: spec.seed };
  let kind: Uint8Array;
  let moisture: Float32Array;
  if (reference === undefined) {
    kind = rasterizeGeographyKind(geography, options);
    moisture = new Float32Array(total);
    const scale = Math.max(width, height) / 6;
    for (let y = 0; y < height; y += 1)
      for (let x = 0; x < width; x += 1)
        moisture[y * width + x] = fractal(spec.seed + 7919, x, y, scale * 0.8, 4);
  } else {
    kind = new Uint8Array(reference.kind);
    overlayGeographyLakes(kind, geography, options);
    moisture = new Float32Array(reference.moisture);
  }
  return { kind, elevation: new Float32Array(total), moisture };
}

/** Reference terrain code of drawn snow (`REFERENCE_TERRAIN.snow`). */
const REFERENCE_SNOW = 4;
/**
 * Where land drawn as snow keeps permanent snow: nearer a pole than `iceCapLatitude` (0 in the
 * middle row, 1 at the top and bottom edge) or at `peakHeight` and above. `paintedHeight` is the
 * lowest the snow line of painted mountains, volcanoes and impassable land may go (256 puts none).
 * `snowlines` keeps it only above the snow lines of ranges and painted mountains.
 */
export type PermanentSnowInput =
  'snowlines' | { iceCapLatitude?: number; peakHeight?: number; paintedHeight?: number };
/** The base game keeps flat permanent snow in the tenth of rows nearest each pole. */
const ICE_CAP_LATITUDE = 0.8;
/** Drawn snow at or above this height stays permanent, as the base game's snowy high ground. */
const PEAK_SNOW_HEIGHT = 150;

function permanentSnowRule(input: PermanentSnowInput | undefined): {
  iceCapLatitude: number;
  peakHeight: number;
  paintedHeight?: number;
} {
  // A latitude above 1 and a height above 255 are never reached.
  if (input === 'snowlines') return { iceCapLatitude: 2, peakHeight: 256 };
  return {
    iceCapLatitude: input?.iceCapLatitude ?? ICE_CAP_LATITUDE,
    peakHeight: input?.peakHeight ?? PEAK_SNOW_HEIGHT,
    ...(input?.paintedHeight === undefined ? {} : { paintedHeight: input.paintedHeight }),
  };
}

/** Permanent-snow pixels of a world by what put them there, with its land and drawn snow. */
interface PermanentSnowCount {
  permanent: number;
  /** Above a range's snow line. */
  rangeSnowLines: number;
  /** Above the snow line of painted mountains, volcanoes and impassable land only. */
  paintedSnowLines: number;
  /** Drawn snow on an ice cap or at `peakHeight` and up, below every snow line. */
  drawnSnow: number;
  painted: number;
  seasonal: number;
  land: number;
  edge: number;
}

function emptySnowCount(): PermanentSnowCount {
  return {
    permanent: 0,
    rangeSnowLines: 0,
    paintedSnowLines: 0,
    drawnSnow: 0,
    painted: 0,
    seasonal: 0,
    land: 0,
    edge: 0,
  };
}
/** Strategic regions drawn mostly as snow take the weather of at least this latitude. */
const SNOW_REGION_LATITUDE = 0.7;
/**
 * Permanent snow (`perm_snow = yes`, indices 16 and 19) in the base game 1.19.4.2 `terrain.bmp`,
 * over its land pixels: 10,628 mountain and 22,626 plains pixels, the plains almost all in the
 * tenth of rows nearest each pole.
 */
export const VANILLA_PERMANENT_SNOW = { pixels: 33_254, land: 4_353_170, share: 0.0076 } as const;
/** A permanent-snow share above this multiple of the base game's is reported as a warning. */
const PERMANENT_SNOW_WARNING_FACTOR = 4;

/**
 * Distance of a pixel row from the equator: 0 in the middle row, 1 at the top and bottom. With a
 * climate ramp, the latitude at which the default world has the ramp's temperature (issue 265).
 */
function pixelLatitude(y: number, height: number, climate?: WorldClimateInput): number {
  return climate === undefined
    ? Math.abs((y + 0.5) / height - 0.5) * 2
    : climateLatitude(climate, (y + 0.5) / height);
}

function permanentSnowNote(
  count: PermanentSnowCount,
  input: PermanentSnowInput | undefined,
  estimate = false,
): WorldNote {
  const rule = permanentSnowRule(input);
  const share = count.permanent / Math.max(1, count.land);
  const ratio = share / VANILLA_PERMANENT_SNOW.share;
  const high = ratio > PERMANENT_SNOW_WARNING_FACTOR;
  const percent = (value: number) => `${(value * 100).toFixed(2)}%`;
  // The hint names what put most of the snow there, since each source has its own setting.
  const largest = (
    [
      ['paintedSnowLines', count.paintedSnowLines],
      ['rangeSnowLines', count.rangeSnowLines],
      ['drawnSnow', count.drawnSnow],
    ] as const
  ).reduce((best, next) => (next[1] > best[1] ? next : best));
  const hint =
    largest[0] === 'paintedSnowLines'
      ? `${largest[1]} of them lie above the snow line of painted mountains, volcanoes and impassable land: raise permanentSnow.paintedHeight (256 puts none)`
      : largest[0] === 'rangeSnowLines'
        ? `${largest[1]} of them lie above the snow lines of the model's ranges: raise or remove their snowline`
        : 'raise permanentSnow.iceCapLatitude or peakHeight, or set permanentSnow to "snowlines"';
  return {
    code: estimate ? 'MAP_PERMANENT_SNOW_ESTIMATE' : 'MAP_PERMANENT_SNOW_SHARE',
    severity: high ? 'warning' : 'info',
    message:
      (estimate
        ? `Estimated from the half-resolution relief of this check, permanent snow would cover ${percent(share)} of the land (${count.permanent} pixels), `
        : `Permanent snow covers ${percent(share)} of the land (${count.permanent} pixels), `) +
      `${ratio.toFixed(1)} times the base game's ${percent(VANILLA_PERMANENT_SNOW.share)}` +
      (count.painted > 0
        ? `; ${count.seasonal} of ${count.painted} drawn snow pixels are ordinary land with seasonal snow`
        : '') +
      (high ? `. The game draws permanent snow as bright ice; ${hint}` : ''),
    details: {
      permanentPixels: count.permanent,
      landPixels: count.land,
      share: Number(share.toFixed(5)),
      vanilla: VANILLA_PERMANENT_SNOW,
      ratio: Number(ratio.toFixed(2)),
      // What put each permanent pixel there, in this order of precedence.
      bySource: {
        rangeSnowLines: count.rangeSnowLines,
        paintedSnowLines: count.paintedSnowLines,
        drawnSnow: count.drawnSnow,
      },
      drawnSnowPixels: count.painted,
      seasonalSnowPixels: count.seasonal,
      // The snow range or wall at a `rim` or `wall` seam, counted apart from the land.
      edgePixels: count.edge,
      permanentSnow:
        input === 'snowlines'
          ? 'snowlines'
          : {
              iceCapLatitude: rule.iceCapLatitude,
              peakHeight: rule.peakHeight,
              ...(rule.paintedHeight === undefined ? {} : { paintedHeight: rule.paintedHeight }),
            },
      // The write adds full-resolution detail to these heights, so its share differs a little.
      ...(estimate ? { estimate: true, grid: 'half-resolution' } : {}),
    },
  };
}

/**
 * The permanent-snow count of the write, estimated on the half-resolution relief of the river
 * check: the same rule as the terrain writer (snow lines, then drawn snow on ice caps and peaks),
 * with each pixel taking the height and snow lines of its half-resolution cell.
 */
function estimatePermanentSnow(input: {
  width: number;
  height: number;
  kind: Uint8Array;
  drawnSnow: (pixel: number) => boolean;
  edgePixel: (pixel: number) => boolean;
  relief: CheckedRelief;
  permanentSnow: PermanentSnowInput | undefined;
  climate?: WorldClimateInput | undefined;
  signal?: AbortSignal | undefined;
}): PermanentSnowCount {
  const { width, height, kind, relief } = input;
  const rule = permanentSnowRule(input.permanentSnow);
  const count = emptySnowCount();
  for (let y = 0; y < height; y += 1) {
    if (y % 64 === 0) input.signal?.throwIfAborted();
    const iceCap = pixelLatitude(y, height, input.climate) >= rule.iceCapLatitude;
    const row = Math.min(relief.height - 1, y >> 1) * relief.width;
    for (let x = 0; x < width; x += 1) {
      const pixel = y * width + x;
      if (kind[pixel] !== LAND) continue;
      if (input.edgePixel(pixel)) {
        count.edge += 1;
        continue;
      }
      count.land += 1;
      const cell = row + Math.min(relief.width - 1, x >> 1);
      const value = Math.round(relief.heights[cell]!);
      const line = relief.snowLine[cell]!;
      const range = relief.rangeSnowLine[cell]!;
      const drawn = input.drawnSnow(pixel);
      const source =
        range < 255 && value >= range
          ? 'range'
          : line < 255 && value >= line
            ? 'painted'
            : drawn && (iceCap || value >= rule.peakHeight)
              ? 'drawn'
              : undefined;
      if (source !== undefined) {
        count.permanent += 1;
        if (source === 'range') count.rangeSnowLines += 1;
        else if (source === 'painted') count.paintedSnowLines += 1;
        else count.drawnSnow += 1;
      }
      if (drawn) {
        count.painted += 1;
        if (source === undefined) count.seasonal += 1;
      }
    }
  }
  return count;
}

/**
 * The realised land province areas of `partitionTuning.areaByRow`: for each band between two of
 * its rows (and the rows beyond its ends), the land provinces whose centre lies there, their mean
 * area and its ratio to the mean of the band with the smallest factor.
 */
function areaByRowNote(
  provinces: { kind: readonly number[]; size: readonly number[]; sumY: readonly number[] },
  points: ReadonlyArray<readonly [number, number]>,
  height: number,
): WorldNote {
  const edges = [...new Set([0, ...points.map(([row]) => row), 1])].sort((a, b) => a - b);
  const bands = edges.slice(0, -1).map((from, index) => ({
    from,
    to: edges[index + 1]!,
    factor: [
      Number(areaRowFactor(points, from * height - 0.5, height).toFixed(3)),
      Number(areaRowFactor(points, edges[index + 1]! * height - 0.5, height).toFixed(3)),
    ] as const,
    provinces: 0,
    pixels: 0,
  }));
  for (let id = 0; id < provinces.kind.length; id += 1) {
    if (provinces.kind[id] !== LAND || (provinces.size[id] ?? 0) === 0) continue;
    const row = provinces.sumY[id]! / provinces.size[id]! / height;
    const band =
      bands.find(
        ({ from, to }, index) => row >= from && (row < to || index === bands.length - 1),
      ) ?? bands[bands.length - 1]!;
    band.provinces += 1;
    band.pixels += provinces.size[id]!;
  }
  const filled = bands.filter(({ provinces: count }) => count > 0);
  const smallest = filled.reduce<(typeof bands)[number] | undefined>(
    (best, band) =>
      best === undefined || Math.max(...band.factor) < Math.max(...best.factor) ? band : best,
    undefined,
  );
  const reference = smallest === undefined ? 0 : smallest.pixels / smallest.provinces;
  const report = bands.map(({ from, to, factor, provinces: count, pixels }) => {
    const mean = count === 0 ? 0 : pixels / count;
    return {
      rows: [from, to] as const,
      factor,
      landProvinces: count,
      meanAreaPx: Math.round(mean),
      ...(reference > 0 && count > 0 ? { ratio: Number((mean / reference).toFixed(2)) } : {}),
    };
  });
  return {
    code: 'MAP_PARTITION_AREA_BY_ROW',
    severity: 'info',
    message: `Land province area by row: ${report
      .map(
        ({ rows, landProvinces, meanAreaPx }) =>
          `rows ${rows[0]}-${rows[1]}: ${landProvinces} provinces of ${meanAreaPx} px on average`,
      )
      .join('; ')}`,
    details: { areaByRow: points, bands: report },
  };
}

/** Land relief of the base game 1.19.4.1 (`reliefStatistics` over its land provinces). */
export const VANILLA_RELIEF = { median: 107, p99: 213, maximum: 239, meanStep: 2.69 } as const;

function terrainSummaryNote(terrain: SynthesizedTerrain, geography: ResolvedGeography): WorldNote {
  const { relief, riverStatistics } = terrain;
  return {
    code: 'MAP_RELIEF_SYNTHESIZED',
    severity: 'info',
    message: `Synthesised relief and rivers from the geography model: land height median ${relief.median}, 99th percentile ${relief.p99}, maximum ${relief.maximum}, mean step ${relief.meanStep.toFixed(2)} per half-resolution pixel; ${riverStatistics.count} rivers (${riverStatistics.named} named) on ${(riverStatistics.landShare * 100).toFixed(2)}% of the land`,
    details: {
      modelHash: geography.hash,
      relief,
      // The base game 1.19.4.1 over its land provinces, for comparison.
      vanilla: VANILLA_RELIEF,
      rivers: riverStatistics,
      // The first of the named rivers only: the response budget is shared with everything else the
      // world reports, and a river that did not complete is always listed.
      namedRivers: terrain.rivers
        .filter((river) => river.named && river.junction !== 'distributary')
        .slice(0, 24)
        .map(({ id, pixels, mouth, complete }) => ({ id, pixels, mouth, complete })),
      incompleteRivers: terrain.rivers
        .filter((river) => river.named && !river.complete)
        .slice(0, 24)
        .map(({ id }) => id),
    },
  };
}

// ---------------------------------------------------------------------------------------------
// Grouping provinces into regions and states

/** Grow clusters of about `target` members over a graph from spread-out seeds. */
export function growClusters(
  members: readonly number[],
  neighbors: (id: number) => Iterable<number>,
  target: number,
  random: Random,
  weight: (id: number) => number = () => 1,
): Map<number, number> {
  const cluster = new Map<number, number>();
  const memberSet = new Set(members);
  const pending = new Set(members);
  let clusterId = 0;
  while (pending.size > 0) {
    // Start each cluster from the remaining member with the fewest remaining neighbours, so
    // clusters fill pockets before open ground.
    const ordered = [...pending];
    const start = ordered[random.int(ordered.length)]!;
    const queue = [start];
    let filled = 0;
    while (queue.length > 0 && filled < target) {
      const current = queue.shift()!;
      if (!pending.has(current)) continue;
      pending.delete(current);
      cluster.set(current, clusterId);
      filled += weight(current);
      for (const next of neighbors(current))
        if (memberSet.has(next) && pending.has(next)) queue.push(next);
    }
    clusterId += 1;
  }
  // Absorb tiny leftover clusters into a neighbouring one.
  const sizes = new Map<number, number>();
  for (const id of cluster.values()) sizes.set(id, (sizes.get(id) ?? 0) + 1);
  for (const member of members) {
    const id = cluster.get(member)!;
    if ((sizes.get(id) ?? 0) * 3 >= target || target <= 2) continue;
    for (const next of neighbors(member)) {
      const other = cluster.get(next);
      if (other !== undefined && other !== id && memberSet.has(next)) {
        sizes.set(id, (sizes.get(id) ?? 1) - 1);
        sizes.set(other, (sizes.get(other) ?? 0) + 1);
        cluster.set(member, other);
        break;
      }
    }
  }
  // Absorption can empty a cluster. Native region identifiers and reported counts must agree.
  const dense = new Map(
    [...new Set(cluster.values())].sort((a, b) => a - b).map((id, index) => [id, index]),
  );
  for (const [member, id] of cluster) cluster.set(member, dense.get(id)!);
  return cluster;
}

// ---------------------------------------------------------------------------------------------
// File writers

function bmpPalette(
  base: RgbColor[] | undefined,
  fallback: (index: number) => RgbColor,
): RgbColor[] {
  return Array.from({ length: 256 }, (_, index) => base?.[index] ?? fallback(index));
}

/** Uncompressed 32-bit DDS (A8R8G8B8, one mip level), as the map colour maps use. */
export function encodeDds(width: number, height: number, bgra: Uint8Array): Buffer {
  const header = Buffer.alloc(128);
  header.write('DDS ', 0, 'ascii');
  header.writeUInt32LE(124, 4);
  header.writeUInt32LE(0x100f, 8);
  header.writeUInt32LE(height, 12);
  header.writeUInt32LE(width, 16);
  header.writeUInt32LE(width * 4, 20);
  header.writeUInt32LE(1, 24);
  header.writeUInt32LE(1, 28);
  header.writeUInt32LE(32, 76);
  header.writeUInt32LE(0x41, 80);
  header.writeUInt32LE(32, 88);
  header.writeUInt32LE(0x00ff0000, 92);
  header.writeUInt32LE(0x0000ff00, 96);
  header.writeUInt32LE(0x000000ff, 100);
  header.writeUInt32LE(0xff000000, 104);
  header.writeUInt32LE(0x1000, 108);
  return Buffer.concat([header, Buffer.from(bgra)]);
}

/** Uncompressed 32-bit TGA with a bottom-left origin, as country flags use. */
export function encodeTga(
  width: number,
  height: number,
  rgba: (x: number, y: number) => RgbColor,
): Buffer {
  const header = Buffer.alloc(18);
  header[2] = 2;
  header.writeUInt16LE(width, 12);
  header.writeUInt16LE(height, 14);
  header[16] = 32;
  header[17] = 8;
  const pixels = Buffer.alloc(width * height * 4);
  for (let row = 0; row < height; row += 1)
    for (let x = 0; x < width; x += 1) {
      const color = rgba(x, height - 1 - row);
      const offset = (row * width + x) * 4;
      pixels[offset] = color.b;
      pixels[offset + 1] = color.g;
      pixels[offset + 2] = color.r;
      pixels[offset + 3] = 255;
    }
  return Buffer.concat([header, pixels]);
}

function text(value: string): Buffer {
  return Buffer.from(value, 'utf8');
}

function localisation(entries: ReadonlyArray<readonly [string, string]>): Buffer {
  const escape = (value: string) =>
    value
      .replaceAll('\\', '\\\\')
      .replaceAll('"', '\\"')
      .replaceAll('\r', '\\r')
      .replaceAll('\n', '\\n');
  return Buffer.from(
    `\ufeffl_english:\n${entries.map(([key, value]) => ` ${key}: "${escape(value)}"`).join('\n')}\n`,
    'utf8',
  );
}

function slug(value: string): string {
  return value.replace(/[^A-Za-z0-9 _-]/gu, '').trim() || 'Country';
}

const DEFAULT_TERRAIN_INDEX = new Map<string, number>([
  ['plains', 0],
  ['forest', 1],
  ['hills', 17],
  ['desert', 3],
  ['mountain', 6],
  ['marsh', 9],
  ['urban', 13],
  ['lakes', 15],
  ['ocean', 15],
  ['jungle', 21],
]);

/**
 * A graphical terrain index of the base game's numbering (farmland 5, sparse forest 4, mountain
 * with grass 20), used only when the active terrain files confirm that index still has that
 * category and draws a tile. Without any terrain files the base game's numbering is assumed.
 */
function terrainVariant(context: WorldContext, index: number, type: string): number | undefined {
  const entries = context.terrainEntries;
  if (entries === undefined) return context.terrainIndex === undefined ? index : undefined;
  return entries.some(
    (entry) =>
      entry.index === index && entry.type === type && entry.texture !== 255 && !entry.permSnow,
  )
    ? index
    : undefined;
}

/** Approximate seasonal weather: signed latitude is positive north of the equator. */
function weatherBlock(signedLatitude: number, desert: boolean): string {
  const latitude = Math.abs(signedLatitude);
  const periods: string[] = [];
  const days = [30, 27, 30, 29, 30, 29, 30, 30, 29, 30, 29, 30];
  for (let month = 0; month < 12; month += 1) {
    const season = Math.cos(((month - 6.5) / 12) * Math.PI * 2);
    const mean = 30 - latitude * 45 + season * (6 + latitude * 18) * Math.sign(signedLatitude);
    const low = Math.round(mean - 8);
    const high = Math.round(mean + 8);
    const snow = Math.max(0, Math.min(0.6, (-mean + 2) / 20));
    const rain = desert ? 0.1 : Math.max(0.2, 0.9 - snow);
    periods.push(
      [
        '\t\tperiod={',
        `\t\t\tbetween={ 0.${month} ${days[month]}.${month} }`,
        `\t\t\ttemperature={ ${low.toFixed(1)} ${high.toFixed(1)} }`,
        '\t\t\tno_phenomenon=0.500',
        `\t\t\train_light=${rain.toFixed(3)}`,
        `\t\t\train_heavy=${(rain * 0.15).toFixed(3)}`,
        `\t\t\tsnow=${snow.toFixed(3)}`,
        `\t\t\tblizzard=${(snow * 0.25).toFixed(3)}`,
        '\t\t\tarctic_water=0.000',
        `\t\t\tmud=${(desert ? 0.05 : 0.3).toFixed(3)}`,
        `\t\t\tsandstorm=${(desert ? 0.2 : 0).toFixed(3)}`,
        `\t\t\tmin_snow_level=${(snow > 0.3 ? 0.1 : 0).toFixed(3)}`,
        '\t\t}',
      ].join('\n'),
    );
  }
  return `\tweather={\n${periods.join('\n')}\n\t}`;
}

// ---------------------------------------------------------------------------------------------
// Generation

interface StateDraft {
  id: number;
  provinces: number[];
  /** Absent for land no workspace country owns. */
  owner?: string;
  region: number;
  capital: number;
  manpower: number;
  category: string;
  infrastructure: number;
  civilian: number;
  military: number;
  dockyard: number;
  airBase: number;
  resources: Map<string, number>;
  victoryPoints: Map<number, number>;
  navalBases: Map<number, number>;
  /** Land fort levels by province, from the passes of the model. */
  forts: Map<number, number>;
  /** A state of the `wall` edge or impassable land: `impassable = yes`, linked to `link`. */
  impassable?: boolean;
  link?: number;
}

export interface WorldGenerationOptions {
  /**
   * The request's cancellation: the terrain synthesis and the feature-aware partition check it
   * between rows and stop with its reason.
   */
  signal?: AbortSignal | undefined;
  /**
   * Stop after the geography's relief and river hydrology and return their notes without files
   * (`create_world.synthesisCheck`, ADR 0070). A river that cannot reach its mouth throws.
   */
  riverCheck?: boolean;
}

/**
 * The land pixels that each get a province of their own: every capital and seed. A point of the
 * same realm within a few pixels of an earlier pin shares its province.
 */
function realmPins(
  realms: WorldRealms | undefined,
  width: number,
  height: number,
  kind: Uint8Array,
): number[] | undefined {
  if (realms === undefined) return undefined;
  const pins: Array<{ pixel: number; x: number; y: number; realm: number }> = [];
  for (const [index, realm] of realms.list.entries())
    for (const point of [realm.capital, ...(realm.seeds ?? [])]) {
      const x = Math.floor(point.x);
      const y = Math.floor(point.y);
      if (x < 0 || y < 0 || x >= width || y >= height || kind[y * width + x] !== LAND) continue;
      if (pins.some((pin) => pin.realm === index && Math.hypot(pin.x - x, pin.y - y) < 6)) continue;
      pins.push({ pixel: y * width + x, x, y, realm: index });
    }
  return pins.map(({ pixel }) => pixel);
}

/** The union of painted impassable land and the model's impassable regions, or undefined. */
function impassableLand(
  painted: Uint8Array | undefined,
  geography: ResolvedGeography | undefined,
  width: number,
  height: number,
): Uint8Array | undefined {
  const regions = (geography?.regions ?? []).filter(
    (region) => region.impassable === true && region.area !== undefined,
  );
  if (regions.length === 0) return painted;
  const mask = painted === undefined ? new Uint8Array(width * height) : new Uint8Array(painted);
  const grid = { width, height };
  for (const strip of rowStrips(grid))
    for (const region of regions)
      scanAreaStrip(region.area!, grid, strip, (y, x0, x1) =>
        mask.fill(1, y * width + x0, y * width + x1),
      );
  return mask;
}

/**
 * Make the states of a `wall` edge and of impassable land (ZR-28) what the base game's impassable
 * states are: `impassable = yes`,
 * linked by `force_link_ownership_to` to the nearest passable state and owned as it is, `enclave`
 * where the category exists, and without infrastructure, buildings, resources, victory points,
 * ports or forts. Nearest counts province steps over land and water, since a wall often stands
 * in what was sea; ties go to the passable state met through most borders, then the lowest id.
 */
function finishImpassableStates(
  states: StateDraft[],
  neighbors: readonly ReadonlySet<number>[],
  context: WorldContext,
): void {
  const stateOfProvince = new Map<number, StateDraft>();
  for (const state of states) for (const id of state.provinces) stateOfProvince.set(id, state);
  const enclave = context.stateCategories === undefined || context.stateCategories.has('enclave');
  const nearestPassable = (start: readonly number[]): number | undefined => {
    const seen = new Set<number>(start);
    let frontier = [...start].sort((a, b) => a - b);
    while (frontier.length > 0) {
      const found = new Map<number, number>();
      const next: number[] = [];
      for (const id of frontier)
        for (const other of [...neighbors[id]!].sort((a, b) => a - b)) {
          const state = stateOfProvince.get(other);
          if (state !== undefined && state.impassable !== true)
            found.set(state.id, (found.get(state.id) ?? 0) + 1);
          if (seen.has(other)) continue;
          seen.add(other);
          next.push(other);
        }
      if (found.size > 0)
        return [...found].sort(([a, left], [b, right]) => right - left || a - b)[0]![0];
      frontier = next;
    }
    return undefined;
  };
  for (const state of states) {
    if (state.impassable !== true) continue;
    const link = nearestPassable(state.provinces);
    if (link === undefined) {
      delete state.link;
      delete state.owner;
    } else {
      state.link = link;
      const owner = states[link - 1]!.owner;
      if (owner === undefined) delete state.owner;
      else state.owner = owner;
    }
    if (enclave) state.category = 'enclave';
    state.infrastructure = 0;
    state.civilian = 0;
    state.military = 0;
    state.dockyard = 0;
    state.airBase = 0;
    state.resources = new Map();
    state.victoryPoints = new Map();
    state.navalBases = new Map();
    state.forts = new Map();
  }
}

export function generateWorld(
  spec: WorldSpec,
  context: WorldContext,
  options: WorldGenerationOptions = {},
): GeneratedWorld {
  const { width, height } = spec;
  if (width % 256 !== 0 || height % 256 !== 0)
    throw new ServiceError(
      'MAP_WORLD_DIMENSIONS_INVALID',
      'Both map dimensions must be multiples of 256',
      { width, height },
    );
  if (width * height > 13_238_272)
    throw new ServiceError(
      'MAP_WORLD_DIMENSIONS_INVALID',
      'The game draws at most 13,238,272 province pixels; choose a smaller width or height',
      { width, height },
    );
  const tags = new Set<string>();
  for (const country of spec.countries) {
    if (!/^[A-Z][A-Z0-9]{2}$/u.test(country.tag) || tags.has(country.tag))
      throw new ServiceError(
        'MAP_WORLD_COUNTRY_TAG_INVALID',
        `Country tags must be three unique characters, uppercase letter first: ${country.tag}`,
      );
    tags.add(country.tag);
  }
  const random = new Random(spec.seed);
  // The game warns about provinces wider or taller than an eighth of the map; keep cells well
  // inside that.
  const cellLimit = Math.floor(Math.min(width, height) / 14) ** 2;
  spec = {
    ...spec,
    landProvincePixels: Math.min(spec.landProvincePixels, cellLimit),
    seaProvincePixels: Math.min(spec.seaProvincePixels, cellLimit),
  };
  const reference = spec.referenceSurface;
  if (reference !== undefined && (reference.width !== width || reference.height !== height))
    throw new ServiceError(
      'MAP_WORLD_REFERENCE_DIMENSIONS',
      'Reference raster dimensions do not match the world',
    );
  const geography = spec.geography;
  if (spec.paintedRelief !== undefined && (reference === undefined || geography === undefined))
    throw new ServiceError(
      'MAP_RELIEF_PAINTED_INPUTS',
      'relief.painted raises the relief from the classes of a reference picture onto a geography model; give both reference and geography',
      { reference: reference !== undefined, geography: geography !== undefined },
    );

  if (
    geography !== undefined &&
    (geography.frame.width !== width || geography.frame.height !== height)
  )
    throw new ServiceError(
      'MAP_GEOGRAPHY_FRAME_MISMATCH',
      'The geography model was resolved for a different map size than the world being created',
      {
        model: { width: geography.frame.width, height: geography.frame.height },
        world: { width, height },
      },
    );
  const surface: Surface =
    geography !== undefined
      ? geographySurface(spec, geography, reference)
      : reference === undefined
        ? generateSurface(spec, random)
        : {
            kind: new Uint8Array(reference.kind),
            elevation: new Float32Array(reference.elevation),
            moisture: new Float32Array(reference.moisture),
          };
  const notes: WorldNote[] = [];
  const edge: EdgeSpec = spec.edge ?? { mode: 'none', bandPx: 0, polarPx: 0, rimPx: 0 };
  let wallMask: Uint8Array | undefined;
  // Land no army may enter: painted `impassable_mountain` of the reference picture and the
  // impassable regions of the geography model (ZR-28).
  const impassableMask = impassableLand(reference?.impassable, geography, width, height);
  // Impassable land is the highest ground even without relief.painted: then only it is raised.
  // permanentSnow.paintedHeight keeps the painted snow line at or above its height.
  const snowFloor = permanentSnowRule(spec.permanentSnow).paintedHeight;
  const painted =
    geography === undefined
      ? undefined
      : spec.paintedRelief !== undefined && reference !== undefined
        ? {
            classes: reference.terrain,
            impassable: impassableMask,
            settings: spec.paintedRelief,
            seed: spec.seed,
            snowFloor,
          }
        : impassableMask !== undefined
          ? {
              classes: new Uint8Array(width * height),
              impassable: impassableMask,
              settings: DEFAULT_PAINTED_RELIEF,
              seed: spec.seed,
              snowFloor,
            }
          : undefined;
  if (edge.mode !== 'none') {
    assertFeaturesOutsideBand(
      edge,
      width,
      height,
      (spec.referenceCities ?? []).map(({ name, x, y }) => ({ name, x, y, kind: 'city' })),
    );
    const applied = applyEdgePolicy(
      surface.kind,
      surface.elevation,
      width,
      height,
      edge,
      spec.seed,
      Math.max(40, Math.round(spec.landProvincePixels / 4)),
    );
    notes.push(...applied.notes.map((note: EdgeNote): WorldNote => note));
    wallMask = applied.wall;
  }
  // Lakes need a minimum size and may not touch the open sea (ADR 0053).
  for (const note of normalizeLakes(surface.kind, surface.elevation, width, height))
    notes.push({
      code: note.code,
      severity: 'warning',
      message: `${note.message} near (${note.x}, ${note.y})`,
      details: { pixels: note.pixels, x: note.x, y: note.y },
    });
  // A coast that touches itself only at corners cannot be cut into valid provinces, so the
  // feature-aware partition smooths it when it builds its own fields. A geography world smooths
  // before the synthesis, so its heights, rivers and fields follow the smoothed mask; any other
  // world smooths after its drainage and patches those rasters, as it always has.
  const smoothMask =
    spec.partition?.mode === 'feature-aware' && spec.partition.fields === undefined;
  let smoothed =
    smoothMask && geography !== undefined
      ? smoothDiagonalContacts(surface.kind, width, height)
      : [];
  // A coast crossing the east-west seam is repaired in every world, before the synthesis of a
  // geography world and after the drainage of any other, like the smoothing.
  let seamRepaired = geography !== undefined ? repairSeamCorners(surface.kind, width, height) : [];
  // A geography model gets its relief and rivers from the synthesis of ADR 0056; every other world
  // keeps the original elevation classes and drainage, byte for byte.
  // Every capital and seed is checked against the generated surface before anything else runs, and
  // all problems are reported together (ADR 0073).
  const pointProblems =
    spec.realms === undefined
      ? []
      : checkRealmPoints(spec.realms, {
          width,
          height,
          land: (pixel) => surface.kind[pixel] === LAND,
        });
  // Cities and capitals on impassable land are known from the impassable mask alone, so they are
  // found before the synthesis, not after the partition.
  const onImpassable = ({ x, y }: { x: number; y: number }): boolean => {
    const px = Math.floor(x);
    const py = Math.floor(y);
    return (
      px >= 0 && py >= 0 && px < width && py < height && impassableMask?.[py * width + px] === 1
    );
  };
  const offendingCities = (spec.referenceCities ?? []).filter(onImpassable);
  const cityError =
    offendingCities.length === 0
      ? undefined
      : new ServiceError(
          'MAP_FEATURE_IN_IMPASSABLE',
          `${offendingCities.length} city or cities stand on impassable land: ${offendingCities
            .slice(0, 5)
            .map(({ name, x, y }) => `${name} (${Math.round(x)}, ${Math.round(y)})`)
            .join('; ')}. Move them or repaint the land.`,
          { cities: offendingCities.slice(0, 20) },
        );
  if (options.riverCheck !== true) {
    if (pointProblems.length > 0) throw realmPointsError(pointProblems);
    if (cityError !== undefined) throw cityError;
  }
  if (options.riverCheck === true && geography !== undefined) {
    // The check reports every blocking problem it can find without a partition in one answer:
    // realm points, cities and capitals on impassable land, unreachable rivers and filled passes.
    const blocking: ServiceError[] = [];
    if (pointProblems.length > 0) blocking.push(realmPointsError(pointProblems));
    if (cityError !== undefined) blocking.push(cityError);
    const walledCapitals = (spec.realms?.list ?? []).filter(({ capital }) => onImpassable(capital));
    if (walledCapitals.length > 0)
      blocking.push(
        new ServiceError(
          'MAP_FEATURE_IN_IMPASSABLE',
          `${walledCapitals.length} capital(s) stand on impassable land: ${walledCapitals
            .slice(0, 5)
            .map(
              ({ tag, capital }) => `${tag} (${Math.round(capital.x)}, ${Math.round(capital.y)})`,
            )
            .join('; ')}. Move them onto passable land.`,
          {
            capitals: walledCapitals
              .slice(0, 20)
              .map(({ tag, capital }) => ({ tag, x: capital.x, y: capital.y })),
          },
        ),
      );
    try {
      const { notes: checked, relief } = checkTerrainRiversWithRelief({
        geography,
        width,
        height,
        seed: spec.seed,
        kind: surface.kind,
        relief: spec.relief,
        rivers: { density: spec.riverDensity, count: spec.riverCount },
        adjustHeight: hasRimRange(edge)
          ? (x, _y, value) => rimHeight(value, rimStrength(edge, width, x))
          : undefined,
        painted,
        signal: options.signal,
      });
      for (const note of checked)
        notes.push({
          code: note.code,
          severity: note.severity,
          message: note.message,
          ...(note.details === undefined ? {} : { details: note.details }),
        });
      // The share the write's MAP_PERMANENT_SNOW_SHARE will report, so the permanentSnow
      // thresholds can be tuned without a write.
      const snow = estimatePermanentSnow({
        width,
        height,
        kind: surface.kind,
        drawnSnow: (pixel) => reference?.terrain[pixel] === REFERENCE_SNOW,
        edgePixel: (pixel) =>
          wallMask !== undefined
            ? wallMask[pixel] === 1
            : rimStrength(edge, width, pixel % width) > 0.35,
        relief,
        permanentSnow: spec.permanentSnow,
        climate: spec.climate,
        signal: options.signal,
      });
      if (snow.permanent > 0 || snow.painted > 0)
        notes.push(permanentSnowNote(snow, spec.permanentSnow, true));
    } catch (error) {
      if (!(error instanceof ServiceError)) throw error;
      blocking.push(error);
    }
    for (const error of blocking)
      notes.push({
        code: error.code,
        severity: 'error',
        message: error.message,
        details: error.details,
      });
    return {
      files: [],
      warnings: [],
      notes,
      summary: {
        width,
        height,
        landProvinces: 0,
        seaProvinces: 0,
        lakeProvinces: 0,
        states: 0,
        landRegions: 0,
        seaRegions: 0,
        countries: spec.countries.length,
        rivers: 0,
      },
    };
  }
  const synthesized =
    geography === undefined
      ? undefined
      : synthesizeTerrain({
          geography,
          width,
          height,
          seed: spec.seed,
          kind: surface.kind,
          relief: spec.relief,
          rivers: { density: spec.riverDensity, count: spec.riverCount },
          adjustHeight: hasRimRange(edge)
            ? (x, _y, value) => rimHeight(value, rimStrength(edge, width, x))
            : undefined,
          painted,
          signal: options.signal,
        });
  if (synthesized !== undefined) {
    for (const note of synthesized.notes) {
      if (note.severity === 'error') throw new ServiceError(note.code, note.message, note.details);
      notes.push({
        code: note.code,
        severity: note.severity,
        message: note.message,
        ...(note.details === undefined ? {} : { details: note.details }),
      });
    }
    notes.push(terrainSummaryNote(synthesized, geography!));
  }
  // A lake the model calls an inland sea becomes navigable water (ADR 0062).
  const inland =
    geography === undefined || synthesized === undefined
      ? undefined
      : convertInlandSeas(surface.kind, surface.elevation, width, height, geography);
  if (inland !== undefined && geography !== undefined) {
    for (const { lake, pixels } of inland.converted)
      notes.push({
        code: 'MAP_INLAND_SEA_CREATED',
        severity: 'info',
        message: `Lake ${geography.lakes[lake]!.id} is an inland sea: its ${pixels} water pixels are written as sea provinces so ships and ports can use them`,
        details: { lakeId: geography.lakes[lake]!.id, pixels },
      });
    for (const lake of inland.missing)
      notes.push({
        code: 'MAP_INLAND_SEA_NO_WATER',
        severity: 'info',
        message: `Lake ${geography.lakes[lake]!.id} is an inland sea but has no separate water body: it joined the open sea or was too small to keep`,
        details: { lakeId: geography.lakes[lake]!.id },
      });
  }
  const drainage =
    synthesized === undefined
      ? generateWorldDrainage({
          width,
          height,
          kind: surface.kind,
          elevation: surface.elevation,
          seed: spec.seed,
          count: spec.rivers,
          ...(reference === undefined ? {} : { referenceRivers: reference.rivers }),
        })
      : {
          riverPixels: synthesized.riverBitmap,
          elevation: synthesized.elevation,
          count: synthesized.riverStatistics.count,
          warnings: [] as string[],
        };
  surface.elevation = drainage.elevation;
  if (smoothMask && geography === undefined) {
    smoothed = smoothDiagonalContacts(surface.kind, width, height);
    for (const pixel of smoothed) {
      const isLand = surface.kind[pixel] === LAND;
      surface.elevation[pixel] = isLand ? 0.02 : -0.02;
      drainage.riverPixels[pixel] = isLand ? 255 : 254;
    }
  }
  if (geography === undefined) {
    seamRepaired = repairSeamCorners(surface.kind, width, height);
    for (const pixel of seamRepaired) {
      const isLand = surface.kind[pixel] === LAND;
      surface.elevation[pixel] = isLand ? 0.02 : -0.02;
      drainage.riverPixels[pixel] = isLand ? 255 : 254;
    }
  }
  if (seamRepaired.length > 0)
    notes.push({
      code: 'MAP_WORLD_SEAM_CORNER_REPAIRED',
      severity: 'info',
      message: `Changed ${seamRepaired.length} pixel(s) at the east-west seam where a coast crosses it, because province parts cannot join across the seam`,
      details: { pixels: seamRepaired.length },
    });
  if (smoothed.length > 0)
    notes.push({
      code: 'MAP_PARTITION_MASK_SMOOTHED',
      severity: 'info',
      message: `Changed ${smoothed.length} coast pixel(s) that touched their own kind only at a corner, which no province partition can represent`,
      details: { pixels: smoothed.length },
    });
  const sizes = provinceBudget(spec, surface.kind);
  if (sizes.note !== undefined) notes.push(sizes.note);
  let featurePartition: WorldPartition | undefined;
  let provinces: WorldProvinces;
  if (spec.partition?.mode === 'feature-aware') {
    const surfaceInput: SurfacePartitionInput = {
      width,
      height,
      kind: surface.kind,
      elevation: surface.elevation,
      moisture: surface.moisture,
      riverPixels: drainage.riverPixels,
      ...(reference === undefined ? {} : { referenceTerrain: reference.terrain }),
      ...(spec.climate === undefined ? {} : { climate: spec.climate }),
    };
    // A geography world hands the partition its regions, densities and walls, the synthesised
    // heights and the model-drawn lines of the synthesis (ADR 0058).
    featurePartition = partitionWorldFromRequest(
      spec.partition.fields ??
        (synthesized === undefined || geography === undefined
          ? surfacePartitionFields(surfaceInput)
          : geographyPartitionFields(
              { ...surfaceInput, heights: synthesized.heights },
              geography,
              synthesized.fields,
            )),
      spec.seed,
      spec.partition.tuning,
      {
        landProvincePixels: sizes.landProvincePixels,
        seaProvincePixels: sizes.seaProvincePixels,
        provincesPerState: spec.provincesPerState,
        landProvincesPerRegion: spec.landProvincesPerRegion,
        seaProvincesPerRegion: spec.seaProvincesPerRegion,
      },
      options.signal,
      realmPins(spec.realms, width, height, surface.kind),
    );
    provinces = featurePartition.provinces;
    for (const note of featurePartition.notes) notes.push(note);
    const areaByRow = featurePartition.tuning.areaByRow;
    if (areaByRow !== undefined) notes.push(areaByRowNote(provinces, areaByRow, height));
  } else
    provinces = generateWorldProvinces({
      width,
      height,
      seed: spec.seed,
      kind: surface.kind,
      elevation: surface.elevation,
      moisture: surface.moisture,
      landProvincePixels: sizes.landProvincePixels,
      seaProvincePixels: sizes.seaProvincePixels,
    });
  const count = provinces.kind.length;
  const countNote = provinceCountNote(
    count,
    featurePartition === undefined ? 'legacy' : 'feature-aware',
  );
  if (countNote !== undefined) notes.push(countNote);
  // Crossings, passes and walls of a geography world (ADR 0062).
  const gameplay: GameplayBase | undefined =
    geography === undefined || synthesized === undefined
      ? undefined
      : prepareGameplay({
          width,
          height,
          geography,
          provinces,
          heights: synthesized.heights,
          riverBitmap: drainage.riverPixels,
          fields: synthesized.fields,
          riverPaths: synthesized.riverPaths,
          autoStraits: spec.autoStraits,
          impassableLimit: spec.impassableRowLimit,
          inlandSeas: inland?.converted.map(({ lake }) => lake) ?? [],
        });
  if (gameplay !== undefined) for (const note of gameplay.notes) notes.push(note);
  const center = (id: number) => ({
    x: provinces.sumX[id]! / provinces.size[id]!,
    y: provinces.sumY[id]! / provinces.size[id]!,
  });
  const landIds = [...Array(count).keys()].filter((id) => provinces.kind[id] === LAND);
  const seaIds = [...Array(count).keys()].filter((id) => provinces.kind[id] === SEA);
  const lakeIds = [...Array(count).keys()].filter((id) => provinces.kind[id] === LAKE);
  // A land province with most of its pixels in the wall, or in land painted impassable (ZR-28),
  // belongs to impassable states.
  const majorityIn = (mask: Uint8Array | undefined): Set<number> => {
    const found = new Set<number>();
    if (mask === undefined) return found;
    const inside = new Uint32Array(count);
    for (let pixel = 0; pixel < mask.length; pixel += 1)
      if (mask[pixel] === 1) inside[provinces.pixel[pixel]!]! += 1;
    for (const id of landIds) if (inside[id]! * 2 > provinces.size[id]!) found.add(id);
    return found;
  };
  const wallProvinces = majorityIn(wallMask);
  // `rim` and `wall` close the seam with impassable land, never with adjacency rows: the engine
  // does not wrap adjacencies and draws a row between the two edges as a line across the whole
  // map. Every land province on the first or last column is therefore impassable.
  if (hasRimRange(edge))
    for (let y = 0; y < height; y += 1)
      for (const pixel of [y * width, y * width + width - 1]) {
        const id = provinces.pixel[pixel]!;
        if (provinces.kind[id] === LAND) wallProvinces.add(id);
      }
  const impassableProvinces = new Set([...wallProvinces, ...majorityIn(impassableMask)]);
  if (landIds.length < spec.countries.length)
    throw new ServiceError(
      'MAP_WORLD_LAND_TOO_SMALL',
      'The generated land has fewer provinces than countries; raise landCoverage or lower landProvincePixels',
      { landProvinces: landIds.length, countries: spec.countries.length },
    );
  const coastal = (id: number) =>
    [...provinces.neighbors[id]!].some((other) =>
      provinces.kind[id] === SEA
        ? provinces.kind[other] === LAND
        : provinces.kind[other] === SEA && provinces.kind[id] === LAND,
    );
  // Province mean elevation, moisture and latitude decide terrain.
  const meanElevation = new Float64Array(count);
  const meanMoisture = new Float64Array(count);
  for (let pixel = 0; pixel < width * height; pixel += 1) {
    const id = provinces.pixel[pixel]!;
    meanElevation[id]! += surface.elevation[pixel]!;
    meanMoisture[id]! += surface.moisture[pixel]!;
  }
  const latitude = (id: number) =>
    spec.climate === undefined
      ? Math.abs(center(id).y / height - 0.5) * 2
      : climateLatitude(spec.climate, center(id).y / height);
  const terrain = new Map<number, string>();
  const elevations = landIds
    .map((id) => meanElevation[id]! / provinces.size[id]!)
    .sort((a, b) => a - b);
  const quantile = (q: number) => elevations[Math.floor(q * (elevations.length - 1))] ?? 0;
  const mountainLevel = quantile(0.88);
  const hillLevel = quantile(0.72);
  for (const id of landIds) {
    const elevation = meanElevation[id]! / provinces.size[id]!;
    const wet = meanMoisture[id]! / provinces.size[id]!;
    const lat = latitude(id);
    terrain.set(
      id,
      elevation >= mountainLevel
        ? 'mountain'
        : elevation >= hillLevel
          ? 'hills'
          : lat < 0.3 && wet > 0.55
            ? 'jungle'
            : lat > 0.25 && lat < 0.55 && wet < 0.42
              ? 'desert'
              : wet > 0.62 && elevation < quantile(0.2)
                ? 'marsh'
                : wet > 0.5
                  ? 'forest'
                  : 'plains',
    );
  }
  for (const id of seaIds) terrain.set(id, 'ocean');
  for (const id of lakeIds) terrain.set(id, 'lakes');
  const referenceTerrainNames = [
    'plains',
    'forest',
    'desert',
    'mountain',
    'plains',
    'mountain',
    'hills',
    'marsh',
    'jungle',
  ] as const;
  // Provinces drawn as snow: plains in play, with cold weather for their strategic regions.
  const snowProvinces = new Set<number>();
  if (reference !== undefined) {
    const votes = new Uint32Array(count * referenceTerrainNames.length);
    for (let pixel = 0; pixel < width * height; pixel += 1)
      if (surface.kind[pixel] === LAND)
        votes[
          provinces.pixel[pixel]! * referenceTerrainNames.length + reference.terrain[pixel]!
        ]! += 1;
    for (const id of landIds) {
      let selected = 0;
      for (let type = 1; type < referenceTerrainNames.length; type += 1)
        if (
          votes[id * referenceTerrainNames.length + type]! >
          votes[id * referenceTerrainNames.length + selected]!
        )
          selected = type;
      terrain.set(id, referenceTerrainNames[selected]!);
      if (selected === REFERENCE_SNOW) snowProvinces.add(id);
    }
  }
  // Impassable land (the `wall` at the seam, painted or regional impassable land) joins no
  // landmasses or strategic regions: no army crosses it, and the wall's two halves meet only
  // across the seam. Its connected pieces, never joined across the seam, follow the passable
  // land they border. A world without passable land keeps the plain land connectivity.
  const separateImpassable =
    impassableProvinces.size > 0 && landIds.some((id) => !impassableProvinces.has(id));
  const acrossSeam = (left: number, right: number) =>
    Math.abs(
      provinces.sumX[left]! / provinces.size[left]! -
        provinces.sumX[right]! / provinces.size[right]!,
    ) >
    width / 2;
  const impassableComponents: number[][] = [];
  if (separateImpassable) {
    const seen = new Set<number>();
    for (const start of landIds) {
      if (!impassableProvinces.has(start) || seen.has(start)) continue;
      const component = [start];
      seen.add(start);
      // The array iterator also visits the provinces pushed while it runs.
      for (const current of component) {
        for (const next of provinces.neighbors[current]!)
          if (impassableProvinces.has(next) && !seen.has(next) && !acrossSeam(current, next)) {
            seen.add(next);
            component.push(next);
          }
      }
      impassableComponents.push(component);
    }
  }
  const joinsLand = (id: number) =>
    provinces.kind[id] === LAND && !(separateImpassable && impassableProvinces.has(id));
  const passableLandIds = separateImpassable
    ? landIds.filter((id) => !impassableProvinces.has(id))
    : landIds;
  // Continents: the largest land masses, with islands joining the nearest one.
  const landParts = new Map<number, number>();
  {
    let part = 0;
    for (const start of landIds) {
      if (landParts.has(start) || !joinsLand(start)) continue;
      const queue = [start];
      landParts.set(start, part);
      while (queue.length > 0) {
        const current = queue.pop()!;
        for (const next of provinces.neighbors[current]!)
          if (joinsLand(next) && !landParts.has(next)) {
            landParts.set(next, part);
            queue.push(next);
          }
      }
      part += 1;
    }
  }
  const partSizes = new Map<number, number>();
  for (const [id, part] of landParts)
    partSizes.set(part, (partSizes.get(part) ?? 0) + provinces.size[id]!);
  const majorParts = [...partSizes]
    .sort((left, right) => right[1] - left[1] || left[0] - right[0])
    .slice(0, Math.max(1, spec.continents))
    .map(([part]) => part);
  const partCenter = (part: number) => {
    let sx = 0;
    let sy = 0;
    let n = 0;
    for (const [id, p] of landParts)
      if (p === part) {
        sx += provinces.sumX[id]!;
        sy += provinces.sumY[id]!;
        n += provinces.size[id]!;
      }
    return { x: sx / n, y: sy / n };
  };
  const majorCenters = majorParts.map(partCenter);
  const continentOfPart = new Map<number, number>();
  for (const part of partSizes.keys()) {
    const index = majorParts.indexOf(part);
    if (index >= 0) {
      continentOfPart.set(part, index + 1);
      continue;
    }
    const c = partCenter(part);
    let best = 0;
    for (const [position, majorCenter] of majorCenters.entries())
      if (
        Math.hypot(majorCenter.x - c.x, majorCenter.y - c.y) <
        Math.hypot(majorCenters[best]!.x - c.x, majorCenters[best]!.y - c.y)
      )
        best = position;
    continentOfPart.set(part, best + 1);
  }
  // Each impassable piece takes the landmass of its largest passable neighbour, or, when it
  // borders only water (as the wall usually does), the landmass of the nearest passable province.
  for (const component of impassableComponents) {
    let chosen = -1;
    for (const id of component)
      for (const next of provinces.neighbors[id]!) {
        const part = landParts.get(next);
        if (part === undefined || impassableProvinces.has(next) || acrossSeam(id, next)) continue;
        if (
          chosen < 0 ||
          partSizes.get(part)! > partSizes.get(chosen)! ||
          (partSizes.get(part) === partSizes.get(chosen) && part < chosen)
        )
          chosen = part;
      }
    if (chosen < 0) {
      let sx = 0;
      let sy = 0;
      let n = 0;
      for (const id of component) {
        sx += provinces.sumX[id]!;
        sy += provinces.sumY[id]!;
        n += provinces.size[id]!;
      }
      let nearest = Number.POSITIVE_INFINITY;
      for (const id of landIds) {
        if (impassableProvinces.has(id)) continue;
        const c = center(id);
        const distance = Math.hypot(c.x - sx / n, c.y - sy / n);
        if (distance < nearest) {
          nearest = distance;
          chosen = landParts.get(id)!;
        }
      }
    }
    for (const id of component) landParts.set(id, chosen);
  }
  const generatedContinentKeys = majorParts.map((_, index) => `world_continent_${index + 1}`);
  const continentNames = majorParts.map(
    (_, index) =>
      spec.continentNames?.[index] ?? `Continent ${String.fromCharCode(65 + (index % 26))}`,
  );
  // Countries: grow territories from spread-out capitals in proportion to their shares.
  const owner = new Map<number, number>();
  const countryCount = spec.countries.length;
  const interpretationWarnings: string[] = [];
  const referenceOwners = new Map<number, number>();
  if (
    spec.realms === undefined &&
    reference?.inferredCountries.length === countryCount &&
    countryCount > 1
  ) {
    const indexes = new Map<number, number>();
    const unresolved: number[] = [];
    for (const [index, country] of spec.countries.entries()) {
      const color = country.color;
      const matches =
        color === undefined
          ? []
          : reference.inferredCountries
              .map((region) => ({
                id: region.id,
                distance:
                  (region.color.r - color.r) ** 2 +
                  (region.color.g - color.g) ** 2 +
                  (region.color.b - color.b) ** 2,
              }))
              .sort((a, b) => a.distance - b.distance || a.id - b.id);
      const colorId =
        matches[0] !== undefined &&
        matches[0].distance <= 3 * 24 ** 2 &&
        (matches[1] === undefined || matches[0].distance < matches[1].distance)
          ? matches[0].id
          : undefined;
      const city = spec.referenceCities?.find(({ countryTag }) => countryTag === country.tag);
      const cityId =
        city !== undefined && city.x >= 0 && city.y >= 0 && city.x < width && city.y < height
          ? reference.country[Math.floor(city.y) * width + Math.floor(city.x)]
          : undefined;
      if (colorId !== undefined && cityId !== undefined && cityId > 0 && colorId !== cityId)
        throw new ServiceError(
          'MAP_WORLD_COUNTRY_REFERENCE_CONFLICT',
          'A country color and its capital anchor identify different political regions',
          { countryTag: country.tag },
        );
      const selected = colorId ?? (cityId === 0 ? undefined : cityId);
      if (selected === undefined) {
        unresolved.push(index);
        continue;
      }
      if (indexes.has(selected))
        throw new ServiceError(
          'MAP_WORLD_COUNTRY_REFERENCE_CONFLICT',
          'Two supplied countries identify the same political region',
          { countryTag: country.tag },
        );
      indexes.set(selected, index);
    }
    const remaining = reference.inferredCountries.filter(({ id }) => !indexes.has(id));
    for (const [position, index] of unresolved.entries())
      indexes.set(remaining[position]!.id, index);
    if (unresolved.length > 0)
      interpretationWarnings.push(
        `${unresolved.length} country name(s) had no distinct matching color or capital anchor; remaining political regions were assigned in deterministic reference order.`,
      );
    const votes = new Uint32Array(count * countryCount);
    for (let pixel = 0; pixel < width * height; pixel += 1) {
      const selected = indexes.get(reference.country[pixel]!);
      if (selected !== undefined && surface.kind[pixel] === LAND)
        votes[provinces.pixel[pixel]! * countryCount + selected]! += 1;
    }
    for (const id of landIds) {
      let selected = 0;
      for (let country = 1; country < countryCount; country += 1)
        if (votes[id * countryCount + country]! > votes[id * countryCount + selected]!)
          selected = country;
      if (votes[id * countryCount + selected]! > 0) referenceOwners.set(id, selected);
    }
  }
  const nearestProvince = (point: { x: number; y: number }, candidates: readonly number[]) => {
    let selected = candidates[0]!;
    let distance = Number.POSITIVE_INFINITY;
    for (const id of candidates) {
      const c = center(id);
      const next = (c.x - point.x) ** 2 + (c.y - point.y) ** 2;
      if (next < distance) {
        selected = id;
        distance = next;
      }
    }
    return selected;
  };
  // Sites of the model that anchor a country (its capital) choose that country's capital province.
  const siteAnchors =
    geography === undefined
      ? []
      : geography.sites.flatMap((site) =>
          site.country === undefined || site.onWater
            ? []
            : [
                {
                  name: site.name ?? site.id,
                  x: site.at.x * width,
                  y: site.at.y * height,
                  countryTag: site.country,
                },
              ],
        );
  const namedCities = [...(spec.referenceCities ?? []), ...siteAnchors].map((city) => {
    const pixel =
      city.x >= 0 && city.y >= 0 && city.x < width && city.y < height
        ? Math.floor(city.y) * width + Math.floor(city.x)
        : undefined;
    return {
      ...city,
      province:
        pixel !== undefined && surface.kind[pixel] === LAND
          ? provinces.pixel[pixel]!
          : nearestProvince(city, landIds),
    };
  });
  const capitals: number[] = [];
  const largest = landIds
    .filter((id) => !impassableProvinces.has(id))
    .sort((left, right) => provinces.size[right]! - provinces.size[left]! || left - right);
  const realmRules =
    spec.realms === undefined
      ? undefined
      : resolveRealmRules(spec.realms, {
          width,
          height,
          pixelProvince: provinces.pixel,
          provinceSize: provinces.size,
          isLand: (id) => provinces.kind[id] === LAND,
        });
  if (realmRules !== undefined) {
    const walled = realmRules.capitals.flatMap((id, index) =>
      impassableProvinces.has(id)
        ? [{ tag: spec.countries[index]?.tag, wall: wallProvinces.has(id), ...center(id) }]
        : [],
    );
    if (walled.length > 0) {
      const atSeam = walled.some(({ wall }) => wall);
      throw new ServiceError(
        atSeam ? 'MAP_EDGE_FEATURE_IN_BAND' : 'MAP_FEATURE_IN_IMPASSABLE',
        `${walled.length} capital(s) stand on impassable land${atSeam ? ' (the wall at the seam)' : ''}: ${walled
          .slice(0, 5)
          .map(({ tag, x, y }) => `${tag ?? '?'} (${Math.round(x)}, ${Math.round(y)})`)
          .join(
            '; ',
          )}. Move them${atSeam ? ' inland or narrow edge.rimPx' : ' onto passable land'}.`,
        { mode: edge.mode, rimPx: edge.rimPx, capitals: walled.slice(0, 20) },
      );
    }
    capitals.push(...realmRules.capitals);
  }
  while (capitals.length < countryCount) {
    const countryIndex = capitals.length;
    const regionCandidates = largest.filter(
      (id) => referenceOwners.get(id) === countryIndex && !capitals.includes(id),
    );
    const candidates =
      regionCandidates.length > 0
        ? regionCandidates
        : largest.filter((id) => !capitals.includes(id));
    const named = namedCities.find((city) => city.countryTag === spec.countries[countryIndex]!.tag);
    if (named !== undefined) {
      capitals.push(
        candidates.includes(named.province) ? named.province : nearestProvince(named, candidates),
      );
      continue;
    }
    if (regionCandidates.length > 0) {
      capitals.push(regionCandidates[0]!);
      continue;
    }
    if (capitals.length === 0) {
      capitals.push(candidates[random.int(Math.min(candidates.length, 8))]!);
      continue;
    }
    let best = -1;
    let bestDistance = -1;
    for (const id of landIds) {
      if (capitals.includes(id) || impassableProvinces.has(id)) continue;
      const c = center(id);
      const distance = Math.min(
        ...capitals.map((other) => Math.hypot(center(other).x - c.x, center(other).y - c.y)),
      );
      if (distance > bestDistance) {
        bestDistance = distance;
        best = id;
      }
    }
    capitals.push(best);
  }
  const shares = spec.countries.map((country) => Math.max(0.05, country.share ?? 1));
  const owned = new Array<number>(countryCount).fill(0);
  // Countries grow over passable land only, so none crosses impassable land or the wall from one
  // edge to the other. Impassable provinces stay unowned here; their states take the owner of the
  // passable state they link to (finishImpassableStates).
  for (const [id, country] of realmRules?.forced ?? referenceOwners) {
    if (!joinsLand(id)) continue;
    owner.set(id, country);
    owned[country]! += provinces.size[id]!;
  }
  const unownedLand = realmRules?.unowned ?? new Set<number>();
  const blockedFor = (index: number, id: number) =>
    unownedLand.has(id) || realmRules?.excluded[index]!.has(id) === true;
  const frontiers = capitals.map((capital, index) => {
    if (!owner.has(capital)) owned[index]! += provinces.size[capital]!;
    owner.set(capital, index);
    if (realmRules !== undefined)
      return [...owner]
        .filter(([id, country]) => country === index && joinsLand(id))
        .flatMap(([id]) => [...provinces.neighbors[id]!]);
    return [...provinces.neighbors[capital]!];
  });
  let grownByTerritory = false;
  // The feature-aware partition grows generated countries along its natural lines (ADR 0060).
  // Workspace-owned countries keep the realm growth with its forced and blocked land (ADR 0069).
  if (featurePartition !== undefined && referenceOwners.size === 0 && realmRules === undefined) {
    const atoms = buildTerritoryAtoms(
      territoryGraphFromPartition(featurePartition.graph, provinces.sumX, provinces.sumY),
      passableLandIds.map((id) => [id]),
    );
    const grown = growTerritory(
      atoms,
      spec.countries.map((country, index) => ({
        tag: country.tag,
        weight: shares[index]!,
        seeds: [atoms.atomOfProvince[capitals[index]!]!],
      })),
      { seed: spec.seed },
    );
    for (const [atom, id] of passableLandIds.entries())
      if (grown.owner[atom]! >= 0) owner.set(id, grown.owner[atom]!);
    grownByTerritory = true;
  }
  while (!grownByTerritory) {
    let chosen = -1;
    for (let index = 0; index < countryCount; index += 1) {
      frontiers[index] = frontiers[index]!.filter(
        (id) => joinsLand(id) && !owner.has(id) && !blockedFor(index, id),
      );
      if (frontiers[index]!.length === 0) continue;
      if (chosen < 0 || owned[index]! / shares[index]! < owned[chosen]! / shares[chosen]!)
        chosen = index;
    }
    if (chosen < 0) break;
    const frontier = frontiers[chosen]!;
    const next = frontier.splice(random.int(frontier.length), 1)[0]!;
    owner.set(next, chosen);
    owned[chosen]! += provinces.size[next]!;
    for (const neighbor of provinces.neighbors[next]!)
      if (!owner.has(neighbor)) frontier.push(neighbor);
  }
  // Land no workspace country reached follows the island rule; the rest of the land is unowned.
  if (realmRules !== undefined)
    assignUnreachedRealmLand({
      landIds: passableLandIds,
      owner,
      unowned: unownedLand,
      capitals,
      excluded: realmRules.excluded,
      islands: spec.realms?.islands ?? 'nearest',
      part: (id) => landParts.get(id)!,
      center,
    });
  // Islands no country reached go to the nearest capital's country.
  for (const id of passableLandIds)
    if (!owner.has(id) && !unownedLand.has(id)) {
      const c = center(id);
      let best = 0;
      for (const [index, capital] of capitals.entries())
        if (
          Math.hypot(center(capital).x - c.x, center(capital).y - c.y) <
          Math.hypot(center(capitals[best]!).x - c.x, center(capitals[best]!).y - c.y)
        )
          best = index;
      owner.set(id, best);
    }
  // Strategic regions: land regions over the land graph, sea regions over the sea graph.
  const graph = (id: number) => provinces.neighbors[id]!;
  // Impassable land is clustered apart from passable land, so no region bridges two landmasses
  // over it or spans the seam over the wall.
  const landRegion =
    featurePartition === undefined
      ? growClusters(passableLandIds, graph, spec.landProvincesPerRegion, random)
      : clusterRegions(featurePartition, passableLandIds, 'land');
  if (separateImpassable) {
    const regionTarget = featurePartition?.tuning.regions.target ?? spec.landProvincesPerRegion;
    let nextRegion = Math.max(-1, ...landRegion.values()) + 1;
    for (const component of impassableComponents) {
      // A piece no larger than a region joins the passable region it borders most; a larger
      // piece, or one that borders only water, forms regions of its own.
      const contacts = new Map<number, number>();
      for (const id of component)
        for (const next of provinces.neighbors[id]!) {
          const region = landRegion.get(next);
          if (region === undefined || impassableProvinces.has(next) || acrossSeam(id, next))
            continue;
          contacts.set(region, (contacts.get(region) ?? 0) + 1);
        }
      if (contacts.size > 0 && component.length <= regionTarget) {
        const [joined] = [...contacts].sort(
          (left, right) => right[1] - left[1] || left[0] - right[0],
        )[0]!;
        for (const id of component) landRegion.set(id, joined);
        continue;
      }
      const clusters = growClusters(
        component,
        (id) => [...provinces.neighbors[id]!].filter((next) => !acrossSeam(id, next)),
        regionTarget,
        random,
      );
      let largest = -1;
      for (const [id, cluster] of clusters) {
        landRegion.set(id, nextRegion + cluster);
        largest = Math.max(largest, cluster);
      }
      nextRegion += largest + 1;
    }
  }
  const seaRegion =
    featurePartition === undefined
      ? growClusters(seaIds, graph, spec.seaProvincesPerRegion, random)
      : clusterRegions(featurePartition, seaIds, 'sea');
  const regionOf = new Map<number, number>();
  const landRegionCount = Math.max(-1, ...landRegion.values()) + 1;
  for (const [id, region] of landRegion) regionOf.set(id, region + 1);
  for (const [id, region] of seaRegion) regionOf.set(id, landRegionCount + region + 1);
  for (const id of lakeIds) {
    const land = [...provinces.neighbors[id]!].find((other) => landRegion.has(other));
    const sea = [...provinces.neighbors[id]!].find((other) => seaRegion.has(other));
    regionOf.set(
      id,
      land !== undefined
        ? landRegion.get(land)! + 1
        : sea !== undefined
          ? landRegionCount + seaRegion.get(sea)! + 1
          : 1,
    );
  }
  const seaRegionCount = Math.max(-1, ...seaRegion.values()) + 1;
  // States: within each region and country, clusters of about provincesPerState.
  const groups = new Map<string, number[]>();
  for (const id of landIds) {
    const key = `${regionOf.get(id)}:${owner.get(id) ?? -1}${impassableProvinces.has(id) ? ':impassable' : ''}`;
    const list = groups.get(key) ?? [];
    list.push(id);
    groups.set(key, list);
  }
  const states: StateDraft[] = [];
  const stateOf = new Map<number, StateDraft>();
  for (const key of [...groups.keys()].sort()) {
    const members = groups.get(key)!;
    const clusters =
      featurePartition === undefined
        ? growClusters(members, graph, spec.provincesPerState, random)
        : clusterStates(featurePartition, members);
    const byCluster = new Map<number, number[]>();
    for (const [id, cluster] of clusters) {
      const list = byCluster.get(cluster) ?? [];
      list.push(id);
      byCluster.set(cluster, list);
    }
    for (const memberIds of [...byCluster.values()].sort(
      (left, right) => Math.min(...left) - Math.min(...right),
    )) {
      const [region, countryIndex] = key.split(':').map(Number) as [number, number];
      const sorted = memberIds.sort(
        (left, right) => provinces.size[right]! - provinces.size[left]! || left - right,
      );
      const draft: StateDraft = {
        id: states.length + 1,
        provinces: sorted,
        ...(countryIndex < 0 ? {} : { owner: spec.countries[countryIndex]!.tag }),
        region,
        capital: sorted[0]!,
        manpower: 0,
        category: 'rural',
        infrastructure: 1,
        civilian: 0,
        military: 0,
        dockyard: 0,
        airBase: 0,
        resources: new Map(),
        victoryPoints: new Map(),
        navalBases: new Map(),
        forts: new Map(),
        ...(key.endsWith(':impassable') ? { impassable: true } : {}),
      };
      states.push(draft);
      for (const id of sorted) stateOf.set(id, draft);
    }
  }
  // Names from reference labels (the nearest province to each label), which win over any other.
  const stateNames = new Map<number, string>();
  const regionNames = new Map<number, string>();
  for (const label of spec.referenceLabels ?? []) {
    if (label.kind === 'state') {
      const nearby = nearestProvince(label, landIds);
      const state = stateOf.get(nearby)!;
      const previous = stateNames.get(state.id);
      stateNames.set(state.id, previous === undefined ? label.name : `${previous} / ${label.name}`);
    } else if (label.kind === 'sea' || label.kind === 'region') {
      const members = label.kind === 'sea' ? seaIds : landIds;
      if (members.length === 0) continue;
      const region = regionOf.get(nearestProvince(label, members))!;
      const previous = regionNames.get(region);
      regionNames.set(region, previous === undefined ? label.name : `${previous} / ${label.name}`);
    }
  }
  const lakeNames = new Map<number, string>();
  // State values from size, terrain and development, with the country capital boosted.
  const categories = [
    'wasteland',
    'pastoral',
    'rural',
    'town',
    'large_town',
    'city',
    'large_city',
    'metropolis',
  ];
  const slotsFor: Record<string, number> = {
    wasteland: 0,
    pastoral: 1,
    rural: 2,
    town: 4,
    large_town: 5,
    city: 6,
    large_city: 8,
    metropolis: 10,
  };
  const countryCapitalState = new Map<string, StateDraft>();
  for (const [index, capital] of capitals.entries()) {
    const state = stateOf.get(capital)!;
    state.capital = capital;
    countryCapitalState.set(spec.countries[index]!.tag, state);
  }
  const cityNames = new Map<number, string>();
  // A geography world gets its economy, ports, names and railway costs from the model (ADR 0063);
  // every other world keeps the random economy below, byte for byte.
  const economy: EconomyPlan | undefined =
    gameplay === undefined || spec.developmentModel === 'legacy'
      ? undefined
      : planEconomy(gameplay, {
          states: states.map((state) => ({
            id: state.id,
            provinces: state.provinces,
            owner: state.owner,
            isCapital: state.owner !== undefined && countryCapitalState.get(state.owner) === state,
          })),
          terrain,
          options: {
            categories,
            slotsFor,
            allowedCategories: context.stateCategories,
            capitalProvinces: new Set(capitals),
          },
          regionOf,
          fixedStateNames: stateNames,
          fixedRegionNames: regionNames,
          countryNames: new Map(spec.countries.map(({ tag, name }) => [tag, name])),
        });
  if (economy !== undefined) {
    for (const state of states) {
      const plan = economy.development.states.get(state.id)!;
      state.manpower = plan.manpower;
      state.category = plan.category;
      state.infrastructure = plan.infrastructure;
      state.civilian = plan.civilian;
      state.military = plan.military;
      state.dockyard = plan.dockyard;
      state.airBase = plan.airBase;
      state.resources = plan.resources;
      state.victoryPoints = plan.victoryPoints;
      for (const id of state.provinces) {
        const port = economy.ports.ports.get(id);
        if (port !== undefined) state.navalBases.set(id, port.level);
        const fort = economy.forts.get(id);
        if (fort !== undefined) state.forts.set(id, fort);
      }
    }
    for (const id of economy.development.urban) terrain.set(id, 'urban');
    for (const [id, name] of economy.names.victory) cityNames.set(id, name);
    for (const [id, name] of economy.names.states) stateNames.set(id, name);
    for (const [id, name] of economy.names.regions) regionNames.set(id, name);
    for (const [id, name] of economy.names.lakes) lakeNames.set(id, name);
    for (const note of economy.notes) notes.push(note);
  }
  if (economy === undefined) {
    for (const state of states) {
      const pixels = state.provinces.reduce((sum, id) => sum + provinces.size[id]!, 0);
      const habitability =
        state.provinces.reduce((sum, id) => {
          const value =
            {
              plains: 1,
              forest: 0.8,
              hills: 0.6,
              jungle: 0.5,
              marsh: 0.4,
              desert: 0.25,
              mountain: 0.3,
              urban: 1.5,
            }[terrain.get(id) ?? 'plains'] ?? 0.5;
          return sum + value * provinces.size[id]!;
        }, 0) / pixels;
      const isCapital = state.owner !== undefined && countryCapitalState.get(state.owner) === state;
      const development = Math.min(1, habitability * (0.5 + random.next()) * (isCapital ? 1.8 : 1));
      state.manpower = Math.max(1_000, Math.round((pixels * 180 * development) / 1_000) * 1_000);
      const categoryIndex = Math.max(
        0,
        Math.min(categories.length - 1, Math.round(development * 5.2 + (isCapital ? 1 : 0))),
      );
      state.category = categories[categoryIndex]!;
      if (context.stateCategories !== undefined && !context.stateCategories.has(state.category))
        state.category = context.stateCategories.has('rural')
          ? 'rural'
          : ([...context.stateCategories][0] ?? 'rural');
      const slots = slotsFor[state.category] ?? 2;
      state.infrastructure = Math.max(
        1,
        Math.min(5, Math.round(1 + development * 3 + (isCapital ? 1 : 0))),
      );
      state.civilian = Math.round(slots * (0.25 + random.next() * 0.3));
      state.military = Math.min(slots - state.civilian, Math.round(slots * random.next() * 0.3));
      if (isCapital) {
        terrain.set(state.capital, 'urban');
        state.airBase = 2;
      }
      const coastalProvinces = state.provinces.filter(coastal);
      if (coastalProvinces.length > 0 && (isCapital || random.next() < 0.35)) {
        state.navalBases.set(coastalProvinces[0]!, isCapital ? 3 : 1);
        if (slots - state.civilian - state.military > 0 && random.next() < 0.5) state.dockyard = 1;
      }
      for (const id of state.provinces) {
        const kindOfLand = terrain.get(id);
        const roll = random.next();
        const add = (resource: string, amount: number) =>
          state.resources.set(resource, (state.resources.get(resource) ?? 0) + amount);
        if (kindOfLand === 'desert' && roll < 0.3) add('oil', 2 + random.int(6));
        if ((kindOfLand === 'mountain' || kindOfLand === 'hills') && roll < 0.35)
          add('steel', 2 + random.int(8));
        if (kindOfLand === 'mountain' && roll < 0.15) add('tungsten', 1 + random.int(4));
        if (kindOfLand === 'hills' && roll > 0.85) add('chromium', 1 + random.int(4));
        if (kindOfLand === 'jungle' && roll < 0.35) add('rubber', 1 + random.int(5));
        if (kindOfLand === 'plains' && roll < 0.05) add('aluminium', 1 + random.int(4));
      }
      state.victoryPoints.set(
        state.capital,
        isCapital ? 25 : Math.max(1, Math.round(development * 8)),
      );
    }
    for (const city of namedCities) {
      const state = stateOf.get(city.province)!;
      cityNames.set(city.province, city.name);
      state.victoryPoints.set(
        city.province,
        Math.max(5, state.victoryPoints.get(city.province) ?? 0),
      );
      terrain.set(city.province, 'urban');
    }
    // Each coastal territory needs a port even when its capital lies inland or on another island.
    const portChecked = new Set<number>();
    for (const start of landIds) {
      if (portChecked.has(start)) continue;
      const queue = [start];
      portChecked.add(start);
      let bestCoast: number | undefined;
      let hasPort = false;
      for (const id of queue) {
        if (stateOf.get(id)!.navalBases.has(id)) hasPort = true;
        if (
          coastal(id) &&
          !impassableProvinces.has(id) &&
          (bestCoast === undefined || provinces.size[id]! > provinces.size[bestCoast]!)
        )
          bestCoast = id;
        for (const next of provinces.neighbors[id]!)
          if (
            !portChecked.has(next) &&
            provinces.kind[next] === LAND &&
            owner.get(next) === owner.get(start)
          ) {
            portChecked.add(next);
            queue.push(next);
          }
      }
      if (!hasPort && bestCoast !== undefined) stateOf.get(bestCoast)!.navalBases.set(bestCoast, 1);
    }
  }
  if (impassableProvinces.size > 0) finishImpassableStates(states, provinces.neighbors, context);
  // Province IDs: 1-based in reading order of the province's first pixel; 0 is the null row.
  const provinceId = (index: number) => index + 1;
  // Unique colours, never black.
  const colors: RgbColor[] = [];
  const usedColors = new Set<number>([0]);
  for (let index = 0; index < count; index += 1) {
    let value: number;
    do value = 1 + random.int(0xfffffe);
    while (usedColors.has(value));
    usedColors.add(value);
    colors.push({ r: (value >> 16) & 255, g: (value >> 8) & 255, b: value & 255 });
  }
  const files: WorldFile[] = [];
  const add = (relativePath: string, content: Buffer, mediaType = 'text/plain') =>
    files.push({ relativePath, content, mediaType });
  const countryNames = new Map(spec.countries.map(({ tag, name }) => [tag, name]));
  const ownerName = (state: StateDraft) =>
    state.owner === undefined ? 'Free Land' : (countryNames.get(state.owner) ?? state.owner);
  const map = context.mapRoot;
  // provinces.bmp
  const rgb = new Array<RgbColor>(width * height);
  for (let pixel = 0; pixel < width * height; pixel += 1)
    rgb[pixel] = colors[provinces.pixel[pixel]!]!;
  add(
    `${map}/provinces.bmp`,
    createBmp({ width, height, bitsPerPixel: 24, rgbPixels: rgb }),
    'image/bmp',
  );
  // definition.csv: CRLF line endings, as the game expects.
  const continentOf = (id: number) =>
    provinces.kind[id] === LAND ? (continentOfPart.get(landParts.get(id)!) ?? 1) : 0;
  const definitionRows = ['0;0;0;0;land;false;unknown;0'];
  for (let index = 0; index < count; index += 1) {
    const color = colors[index]!;
    const type =
      provinces.kind[index] === LAND ? 'land' : provinces.kind[index] === SEA ? 'sea' : 'lake';
    definitionRows.push(
      `${provinceId(index)};${color.r};${color.g};${color.b};${type};${coastal(index) ? 'true' : 'false'};${terrain.get(index)};${continentOf(index)}`,
    );
  }
  add(`${map}/definition.csv`, text(`${definitionRows.join('\r\n')}\r\n`));
  add(
    `${map}/default.map`,
    text(
      [
        'definitions = "definition.csv"',
        'provinces = "provinces.bmp"',
        'positions = "positions.txt"',
        'terrain = "terrain.bmp"',
        'rivers = "rivers.bmp"',
        'heightmap = "heightmap.bmp"',
        'tree_definition = "trees.bmp"',
        'continent = "continent.txt"',
        'adjacency_rules = "adjacency_rules.txt"',
        'adjacencies = "adjacencies.csv"',
        'ambient_object = "ambient_object.txt"',
        'seasons = "seasons.txt"',
        '',
        '# Indices in the trees.bmp palette that count as trees for automatic terrain assignment',
        'tree = { 3 4 7 10 }',
        '',
      ].join('\n'),
    ),
  );
  add(
    `${map}/continent.txt`,
    text(
      `continents = {\n${[...new Set([...generatedContinentKeys, ...(spec.inheritedContinents === 'drop' ? [] : (context.continentKeys ?? []))])].map((key) => `\t${key}`).join('\n')}\n}\n`,
    ),
  );
  const crossingRows = (gameplay?.crossings.rows ?? []).map(adjacencyRowText);
  // Impassable land and rows must not cut a realm apart or box it in by accident (ZR-28).
  if (impassableProvinces.size > 0 || (gameplay?.crossings.blocked.length ?? 0) > 0)
    for (const note of realmReachNotes({
      kind: provinces.kind,
      neighbors: provinces.neighbors,
      impassable: impassableProvinces,
      blocked: [...(gameplay?.crossings.blocked ?? [])],
      crossings: (gameplay?.crossings.rows ?? [])
        .filter(({ type }) => type === 'sea')
        .map(({ from, to }) => [from - 1, to - 1] as const),
      owner,
      capitals,
      tags: spec.countries.map(({ tag }) => tag),
    }))
      notes.push(note);
  add(
    `${map}/adjacencies.csv`,
    text(
      `From;To;Type;Through;start_x;start_y;stop_x;stop_y;adjacency_rule_name;Comment\r\n${crossingRows.map((row) => `${row}\r\n`).join('')}-1;-1;;-1;-1;-1;-1;-1;-1\r\n`,
    ),
  );
  add(
    `${map}/adjacency_rules.txt`,
    text(
      gameplay === undefined
        ? '# No straits or canals in this world yet.\n'
        : adjacencyRulesText(gameplay.crossings.rules),
    ),
  );
  add(`${map}/positions.txt`, text(''));
  add(
    `${map}/ambient_object.txt`,
    text(
      spec.ambientFrame === true
        ? ambientObjectText(width, height)
        : '# No ambient objects: the base-game map frame does not fit this map.\n',
    ),
  );
  // City groups use palette 15 only for urban footprints. Water and undeveloped land stay 0.
  const cityPixels = new Uint8Array(width * height);
  const nearestCenter = new Int32Array(count).fill(-1);
  const centerDistance = new Float64Array(count).fill(Number.POSITIVE_INFINITY);
  for (let pixel = 0; pixel < width * height; pixel += 1) {
    if (surface.kind[pixel] !== LAND) continue;
    const id = provinces.pixel[pixel]!;
    const x = pixel % width,
      y = Math.floor(pixel / width);
    const distance =
      (x - provinces.sumX[id]! / provinces.size[id]!) ** 2 +
      (y - provinces.sumY[id]! / provinces.size[id]!) ** 2;
    if (distance < centerDistance[id]!) {
      nearestCenter[id] = pixel;
      centerDistance[id] = distance;
    }
  }
  for (const state of states)
    for (const [id, value] of state.victoryPoints) {
      const pixel = nearestCenter[id]!;
      const cx = pixel % width,
        cy = Math.floor(pixel / width);
      const radius = value >= 20 ? 6 : value >= 5 ? 4 : 2;
      for (let dy = -radius; dy <= radius; dy += 1)
        for (let dx = -radius; dx <= radius; dx += 1) {
          const x = cx + dx,
            y = cy + dy;
          if (x < 0 || x >= width || y < 0 || y >= height || dx * dx + dy * dy > radius * radius)
            continue;
          const target = y * width + x;
          if (provinces.pixel[target] === id && surface.kind[target] === LAND)
            cityPixels[target] = 15;
        }
    }
  const visualTerrain = (pixel: number): string => {
    if (cityPixels[pixel] === 15) return 'urban';
    if (surface.kind[pixel] !== LAND) return surface.kind[pixel] === LAKE ? 'lakes' : 'ocean';
    if (reference !== undefined)
      return referenceTerrainNames[reference.terrain[pixel]!] ?? 'plains';
    const type = terrain.get(provinces.pixel[pixel]!) ?? 'plains';
    return type === 'urban' ? 'plains' : type;
  };
  // heightmap.bmp: sea below 95, land from 96 up. Lakes sit at the sea's interior height with a
  // one to two pixel translucent bank, so the water layer draws them opaque (ADR 0053).
  const landDistance = landDistanceField(surface.kind, width, height);
  const heights = synthesized?.heights ?? new Uint8Array(width * height);
  if (synthesized === undefined)
    for (let pixel = 0; pixel < width * height; pixel += 1) {
      const value = surface.elevation[pixel]!;
      heights[pixel] =
        surface.kind[pixel] === LAND
          ? rimHeight(
              Math.min(255, Math.round(96 + value * 110)),
              rimStrength(edge, width, pixel % width),
            )
          : surface.kind[pixel] === LAKE
            ? lakeHeight(landDistance[pixel]!)
            : Math.max(60, Math.round(94 + value * 30));
    }
  const grey = Array.from({ length: 256 }, (_, index) => ({ r: index, g: index, b: index }));
  add(
    `${map}/heightmap.bmp`,
    createBmp({ width, height, bitsPerPixel: 8, palette: grey, indexedPixels: heights }),
    'image/bmp',
  );
  // terrain.bmp from province terrain, with snow on high-latitude mountains.
  const terrainIndex = context.terrainIndex ?? DEFAULT_TERRAIN_INDEX;
  // Lake pixels use the ocean's graphical terrain: the lake entry names no atlas tile.
  const lakeIndex = terrainIndex.get('lakes') ?? terrainIndex.get('ocean') ?? 15;
  const calibrated = spec.colormapProfile === 'calibrated';
  const farmlandIndex = calibrated ? terrainVariant(context, 5, 'plains') : undefined;
  const sparseForestIndex = calibrated ? terrainVariant(context, 4, 'forest') : undefined;
  const mountainGrassIndex = calibrated ? terrainVariant(context, 20, 'mountain') : undefined;
  const terrainPixels = new Uint8Array(width * height);
  const colourClasses = calibrated ? new Uint8Array(width * height) : undefined;
  const classCode = (name: ColourClass): number => COLOUR_CLASSES.indexOf(name);
  const flatSlope = (x: number, y: number): boolean =>
    Math.abs(
      heights[y * width + Math.min(width - 1, x + 1)]! - heights[y * width + Math.max(0, x - 1)]!,
    ) +
      Math.abs(
        heights[Math.min(height - 1, y + 1) * width + x]! -
          heights[Math.max(0, y - 1) * width + x]!,
      ) <=
    2;
  // Drawn snow is ordinary land with seasonal snow, as the base game's northern lands are; only
  // ice caps near the poles and high ground keep permanent snow. Snow lines are always permanent.
  const snowRule = permanentSnowRule(spec.permanentSnow);
  const paintedSnow = (pixel: number): boolean =>
    reference?.terrain[pixel] === REFERENCE_SNOW && surface.kind[pixel] === LAND;
  const iceCapOrPeak = (pixel: number): boolean =>
    pixelLatitude(Math.floor(pixel / width), height, spec.climate) >= snowRule.iceCapLatitude ||
    heights[pixel]! >= snowRule.peakHeight;
  const snowAt = (pixel: number, type: string): boolean =>
    surface.kind[pixel] !== LAND
      ? false
      : synthesized?.snow[pixel] === 1 ||
        (reference !== undefined
          ? paintedSnow(pixel) && iceCapOrPeak(pixel)
          : synthesized === undefined &&
            type === 'mountain' &&
            latitude(provinces.pixel[pixel]!) > 0.7);
  // The base game draws snowy high ground with its mountain entry (16) and flat ice caps with its
  // plains entry (19), both `perm_snow = yes`.
  const snowIndex = (pixel: number): number =>
    reference === undefined ||
    synthesized?.snow[pixel] === 1 ||
    heights[pixel]! >= snowRule.peakHeight
      ? 16
      : 19;
  const snowCount = emptySnowCount();
  // A wall takes the look of the land it meets, row by row on each side.
  const wallLook =
    wallMask === undefined
      ? undefined
      : wallRowKinds({
          edge,
          width,
          height,
          wall: wallMask,
          landKind: (pixel) => {
            if (surface.kind[pixel] !== LAND) return undefined;
            const type = visualTerrain(pixel);
            if (snowAt(pixel, type)) return 'snow';
            return (WALL_TERRAIN_KINDS as readonly string[]).includes(type)
              ? (type as WallTerrainKind)
              : 'plains';
          },
        });
  for (let pixel = 0; pixel < width * height; pixel += 1) {
    const type = visualTerrain(pixel);
    const snowy = snowAt(pixel, type);
    const x = pixel % width;
    const walled =
      wallLook === undefined || wallMask![pixel] !== 1 || surface.kind[pixel] !== LAND
        ? undefined
        : (x < width / 2 ? wallLook.west : wallLook.east)[(pixel - x) / width]!;
    const rimmed =
      walled === undefined &&
      wallLook === undefined &&
      rimStrength(edge, width, x) > 0.35 &&
      surface.kind[pixel] === LAND;
    let index =
      walled !== undefined
        ? walled === 'snow'
          ? 16
          : (terrainIndex.get(walled) ?? DEFAULT_TERRAIN_INDEX.get(walled) ?? 0)
        : snowy
          ? snowIndex(pixel)
          : rimmed
            ? 16
            : type === 'lakes'
              ? lakeIndex
              : (terrainIndex.get(type) ?? DEFAULT_TERRAIN_INDEX.get(type) ?? 0);
    let colour: ColourClass =
      walled ??
      (type === 'lakes' || type === 'ocean' || type === 'urban'
        ? type
        : snowy || rimmed
          ? 'snow'
          : (type as ColourClass));
    if (surface.kind[pixel] === LAND) {
      if (walled !== undefined || rimmed) snowCount.edge += 1;
      else {
        snowCount.land += 1;
        if (snowy) {
          snowCount.permanent += 1;
          if (synthesized?.snow[pixel] !== 1) snowCount.drawnSnow += 1;
          else if (synthesized.paintedSnow[pixel] === 1) snowCount.paintedSnowLines += 1;
          else snowCount.rangeSnowLines += 1;
        }
        if (paintedSnow(pixel)) {
          snowCount.painted += 1;
          if (!snowy) snowCount.seasonal += 1;
        }
      }
    }
    if (calibrated && walled === undefined && !snowy && !rimmed && surface.kind[pixel] === LAND) {
      // Variant graphical terrains by rule, so one class is not one flat texture.
      const y = (pixel - x) / width;
      if (
        type === 'plains' &&
        farmlandIndex !== undefined &&
        surface.moisture[pixel]! >= 0.6 &&
        flatSlope(x, y)
      ) {
        index = farmlandIndex;
        colour = 'farmland';
      } else if (
        type === 'forest' &&
        sparseForestIndex !== undefined &&
        fractal(spec.seed + 7001, x, y, Math.max(16, width / 30), 3) < 0.42
      )
        index = sparseForestIndex;
      else if (
        type === 'mountain' &&
        mountainGrassIndex !== undefined &&
        surface.moisture[pixel]! > 0.45 &&
        fractal(spec.seed + 7919, x, y, Math.max(16, width / 20), 3) > 0.5
      )
        index = mountainGrassIndex;
    }
    terrainPixels[pixel] = index;
    if (colourClasses !== undefined) {
      if (!COLOUR_CLASSES.includes(colour)) colour = 'plains';
      colourClasses[pixel] = classCode(colour);
    }
  }
  if (snowCount.permanent > 0 || snowCount.painted > 0)
    notes.push(permanentSnowNote(snowCount, spec.permanentSnow));
  add(
    `${map}/terrain.bmp`,
    createBmp({
      width,
      height,
      bitsPerPixel: 8,
      palette: bmpPalette(context.palettes.terrain, (index) => ({
        r: index,
        g: 128,
        b: 255 - index,
      })),
      indexedPixels: terrainPixels,
    }),
    'image/bmp',
  );
  // rivers.bmp: 255 on land, 254 at sea, rivers flowing downhill to the coast.
  const riverPixels = drainage.riverPixels;
  const riverCount = drainage.count;
  const riverPalette = bmpPalette(context.palettes.rivers, (index) =>
    index === 0
      ? { r: 0, g: 255, b: 0 }
      : index === 1
        ? { r: 255, g: 0, b: 0 }
        : index === 2
          ? { r: 255, g: 252, b: 0 }
          : index <= 11
            ? { r: 0, g: Math.max(0, 255 - index * 20), b: 255 }
            : index === 254
              ? { r: 122, g: 122, b: 122 }
              : { r: 255, g: 255, b: 255 },
  );
  add(
    `${map}/rivers.bmp`,
    createBmp({
      width,
      height,
      bitsPerPixel: 8,
      palette: riverPalette,
      indexedPixels: riverPixels,
      colorsUsed: 0,
    }),
    'image/bmp',
  );
  // trees.bmp: 75/256 of the map size. Trees grow by climate, as the base game's do (issue 382):
  // the type from the annual mean temperature of the row (5 and 6 in the cold and temperate
  // north, 28 and 29 in the tropics, 2 and 3 in the warm dry belt, 11 in marshes), the density
  // from the terrain, the moisture and the nearness of a river. Deserts, mountains, towns, ice and
  // high ground stay bare.
  const treeWidth = Math.round((width * 75) / 256);
  const treeHeight = Math.round((height * 75) / 256);
  const treePixels = new Uint8Array(treeWidth * treeHeight);
  const riverCell = new Uint8Array(treeWidth * treeHeight);
  for (let pixel = 0; pixel < width * height; pixel += 1)
    if (riverPixels[pixel]! <= 11) {
      const x = pixel % width;
      const y = (pixel - x) / width;
      riverCell[
        Math.min(treeHeight - 1, Math.floor((y * treeHeight) / height)) * treeWidth +
          Math.min(treeWidth - 1, Math.floor((x * treeWidth) / width))
      ] = 1;
    }
  const nearRiver = (x: number, y: number): boolean => {
    for (let dy = -2; dy <= 2; dy += 1)
      for (let dx = -2; dx <= 2; dx += 1) {
        const cx = x + dx;
        const cy = y + dy;
        if (
          cx >= 0 &&
          cy >= 0 &&
          cx < treeWidth &&
          cy < treeHeight &&
          riverCell[cy * treeWidth + cx] === 1
        )
          return true;
      }
    return false;
  };
  const treeDensity: Record<string, number> = {
    forest: 0.9,
    jungle: 0.9,
    marsh: 0.55,
    hills: 0.3,
    plains: 0.22,
  };
  // Trees grow in stands, as the base game's do: a noise field, not chance per pixel, decides where
  // a wood stands, so woods are solid with ragged edges and clearings. A broad field and a mixed
  // band of a few degrees blur the borders between the climate types.
  const standScale = Math.max(6, treeWidth * 0.012);
  const borderScale = Math.max(16, treeWidth * 0.05);
  for (let y = 0; y < treeHeight; y += 1) {
    const row = Math.floor((y * height) / treeHeight);
    const rowTemperature = 30 - 45 * pixelLatitude(row, height, spec.climate);
    for (let x = 0; x < treeWidth; x += 1) {
      const temperature =
        rowTemperature +
        (fractal2(spec.seed + 104729, x, y, borderScale, 3) - 0.5) * 18 +
        (lattice(spec.seed + 15485863, x, y) - 0.5) * 8;
      const source = row * width + Math.floor((x * width) / treeWidth);
      if (surface.kind[source] !== LAND) continue;
      const type = visualTerrain(source);
      const base = treeDensity[type];
      if (base === undefined || snowAt(source, type) || iceCapOrPeak(source)) continue;
      if (heights[source]! >= 160 || temperature < -8) continue;
      const river = nearRiver(x, y);
      const moisture = Math.min(1, surface.moisture[source]! + (river ? 0.3 : 0));
      // Open land needs water; forests and jungles are drawn as wooded already.
      const wooded = type === 'forest' || type === 'jungle';
      // Fine noise on the stand field gives the woods ragged edges without speckling their inside.
      const field =
        fractal2(spec.seed + 7919, x, y, standScale, 4) +
        (lattice(spec.seed + 32452843, x, y) - 0.5) * 0.06;
      const cover = wooded
        ? base
        : Math.min(0.6, base * 1.6 * Math.max(0, (moisture - 0.25) / 0.5));
      // The share of land a fractal field leaves above a threshold falls steeply around its mean.
      if (field < 0.5 + (0.5 - cover) * 0.45) continue;
      const dense = wooded && moisture > 0.55;
      treePixels[y * treeWidth + x] =
        type === 'marsh'
          ? 11
          : temperature >= 22 && (wooded || moisture > 0.5)
            ? dense
              ? 29
              : 28
            : temperature <= 14 || wooded
              ? dense
                ? 6
                : 5
              : moisture < 0.5
                ? 2
                : 3;
    }
  }
  add(
    `${map}/trees.bmp`,
    createBmp({
      width: treeWidth,
      height: treeHeight,
      bitsPerPixel: 8,
      palette: bmpPalette(context.palettes.trees, (index) => ({
        r: (index * 7) % 256,
        g: 120,
        b: 40,
      })),
      indexedPixels: treePixels,
    }),
    'image/bmp',
  );
  // cities.bmp: sparse city footprints agree with the terrain and light maps.
  add(
    `${map}/cities.bmp`,
    createBmp({
      width,
      height,
      bitsPerPixel: 8,
      palette: bmpPalette(context.palettes.cities, (index) => ({ r: index, g: index, b: index })),
      indexedPixels: cityPixels,
    }),
    'image/bmp',
  );
  // world_normal.bmp at half size. Geography worlds shade from the float height field at the
  // base game's response; every other world from the quantised heights.
  const halfWidth = width / 2;
  const halfHeight = height / 2;
  if (synthesized !== undefined)
    add(
      `${map}/world_normal.bmp`,
      createBmp({
        width: halfWidth,
        height: halfHeight,
        bitsPerPixel: 24,
        rgbBytes: synthesized.normals,
      }),
      'image/bmp',
    );
  else {
    const normals = new Array<RgbColor>(halfWidth * halfHeight);
    const heightAt = (x: number, y: number) =>
      heights[Math.min(height - 1, Math.max(0, y)) * width + Math.min(width - 1, Math.max(0, x))]!;
    for (let y = 0; y < halfHeight; y += 1)
      for (let x = 0; x < halfWidth; x += 1) {
        const dx = (heightAt(x * 2 + 2, y * 2) - heightAt(x * 2 - 2, y * 2)) / 4;
        const dy = (heightAt(x * 2, y * 2 - 2) - heightAt(x * 2, y * 2 + 2)) / 4;
        const length = Math.hypot(dx, dy, 8);
        normals[y * halfWidth + x] = {
          r: Math.round(128 - (dx / length) * 127),
          g: Math.round(128 + (dy / length) * 127),
          b: Math.round(128 + (8 / length) * 127),
        };
      }
    add(
      `${map}/world_normal.bmp`,
      createBmp({ width: halfWidth, height: halfHeight, bitsPerPixel: 24, rgbPixels: normals }),
      'image/bmp',
    );
  }
  // Colour maps: land tint and city lights at half size; water at half, quarter and eighth.
  const tint: Record<string, RgbColor> = {
    plains: { r: 121, g: 133, b: 76 },
    forest: { r: 72, g: 96, b: 54 },
    hills: { r: 128, g: 117, b: 80 },
    mountain: { r: 132, g: 124, b: 112 },
    desert: { r: 196, g: 170, b: 116 },
    jungle: { r: 56, g: 92, b: 48 },
    marsh: { r: 92, g: 104, b: 74 },
    urban: { r: 128, g: 120, b: 104 },
    lakes: { r: 70, g: 96, b: 110 },
    ocean: { r: 50, g: 70, b: 92 },
  };
  let colormap: Uint8Array;
  if (colourClasses !== undefined) {
    const lights = new Uint8Array(width * height);
    for (let pixel = 0; pixel < lights.length; pixel += 1)
      if (cityPixels[pixel] === 15) lights[pixel] = 200;
    colormap = calibratedColourMap({
      width,
      height,
      seed: spec.seed,
      classes: colourClasses,
      moisture: surface.moisture,
      heights,
      lights,
      look: spec.look ?? 'vanilla-temperate',
      ...(spec.colormapPalette === undefined ? {} : { overrides: spec.colormapPalette }),
    });
  } else {
    colormap = new Uint8Array(halfWidth * halfHeight * 4);
    for (let y = 0; y < halfHeight; y += 1)
      for (let x = 0; x < halfWidth; x += 1) {
        // DDS rows run top to bottom, like the bitmaps' top-left coordinates used here.
        const source = y * 2 * width + x * 2;
        const color = tint[visualTerrain(source)]!;
        const shade = 0.85 + surface.moisture[source]! * 0.3;
        const offset = (y * halfWidth + x) * 4;
        colormap[offset] = Math.min(255, Math.round(color.b * shade));
        colormap[offset + 1] = Math.min(255, Math.round(color.g * shade));
        colormap[offset + 2] = Math.min(255, Math.round(color.r * shade));
        colormap[offset + 3] = cityPixels[source] === 15 ? 200 : 0;
      }
  }
  if (hasRimRange(edge))
    for (let y = 0; y < halfHeight; y += 1)
      for (let x = 0; x < halfWidth; x += 1) {
        const strength = rimStrength(edge, width, x * 2);
        if (strength === 0 || surface.kind[y * 2 * width + x * 2] !== LAND) continue;
        const factor = 1 - (1 - RIM_COLOUR_FACTOR) * strength;
        const offset = (y * halfWidth + x) * 4;
        colormap[offset] = Math.round(colormap[offset]! * factor);
        colormap[offset + 1] = Math.round(colormap[offset + 1]! * factor);
        colormap[offset + 2] = Math.round(colormap[offset + 2]! * factor);
      }
  add(
    `${map}/terrain/colormap_rgb_cityemissivemask_a.dds`,
    encodeDds(halfWidth, halfHeight, colormap),
    'image/vnd-ms.dds',
  );
  // Water colour maps: sea tint by distance from land, lake tint with a shore gradient, and the
  // darkest tint at the world edge (ADR 0053, 0061).
  for (const level of [0, 1, 2])
    add(
      `${map}/terrain/colormap_water_${level}.dds`,
      encodeDds(
        width / 2 ** (level + 1),
        height / 2 ** (level + 1),
        waterColourLevel(
          {
            width,
            height,
            kind: surface.kind,
            landDistance,
            seed: spec.seed,
            ...(edge.mode === 'none'
              ? {}
              : { darken: (x, y) => edgeWaterDarkness(edge, width, height, x, y) }),
          },
          level,
        ),
      ),
      'image/vnd-ms.dds',
    );
  // Strategic regions with weather by latitude.
  const regionMembers = new Map<number, number[]>();
  for (const [id, region] of regionOf) {
    const list = regionMembers.get(region) ?? [];
    list.push(provinceId(id));
    regionMembers.set(region, list);
  }
  for (const [region, members] of [...regionMembers].sort((left, right) => left[0] - right[0])) {
    const indexes = members.map((member) => member - 1);
    const meanLatitude =
      indexes.reduce(
        (sum, id) =>
          sum +
          (spec.climate === undefined
            ? 1 - (2 * center(id).y) / height
            : climateLatitude(spec.climate, center(id).y / height)),
        0,
      ) / indexes.length;
    const desert = indexes.filter((id) => terrain.get(id) === 'desert').length > indexes.length / 2;
    const naval = indexes.every((id) => provinces.kind[id] !== LAND);
    // A region drawn mostly as snow gets winters cold enough for seasonal snow.
    const snowy = indexes.filter((id) => snowProvinces.has(id)).length > indexes.length / 2;
    const weatherLatitude =
      snowy && Math.abs(meanLatitude) < SNOW_REGION_LATITUDE
        ? (meanLatitude < 0 ? -1 : 1) * SNOW_REGION_LATITUDE
        : meanLatitude;
    add(
      `${map}/strategicregions/${region}-${slug(regionNames.get(region) ?? `World region ${region}`).slice(0, 80)}.txt`,
      text(
        [
          'strategic_region={',
          `\tid=${region}`,
          `\tname="STRATEGICREGION_${region}"`,
          '\tprovinces={',
          `\t\t${members.sort((a, b) => a - b).join(' ')} `,
          '\t}',
          ...(naval ? ['\tnaval_terrain=water_deep_ocean'] : []),
          weatherBlock(weatherLatitude, desert),
          '}',
          '',
        ].join('\n'),
      ),
    );
  }
  // States.
  for (const state of states) {
    const provinceList = state.provinces.map(provinceId).sort((a, b) => a - b);
    const resources = [...state.resources].sort(([left], [right]) => (left < right ? -1 : 1));
    const buildings = [
      `\t\t\tinfrastructure = ${state.infrastructure}`,
      ...(state.civilian > 0 ? [`\t\t\tindustrial_complex = ${state.civilian}`] : []),
      ...(state.military > 0 ? [`\t\t\tarms_factory = ${state.military}`] : []),
      ...(state.dockyard > 0 ? [`\t\t\tdockyard = ${state.dockyard}`] : []),
      ...(state.airBase > 0 ? [`\t\t\tair_base = ${state.airBase}`] : []),
      ...[
        ...state.navalBases.keys(),
        ...[...state.forts.keys()].filter((id) => !state.navalBases.has(id)).sort((a, b) => a - b),
      ].map((id) => {
        const parts = [
          ...(state.navalBases.has(id) ? [`naval_base = ${state.navalBases.get(id)}`] : []),
          ...(state.forts.has(id) ? [`bunker = ${state.forts.get(id)}`] : []),
        ];
        return `\t\t\t${provinceId(id)} = { ${parts.join(' ')} }`;
      }),
    ];
    add(
      `${context.statesRoot}/${state.id}-${slug(stateNames.get(state.id) ?? `STATE_${state.id}`).slice(0, 80)}.txt`,
      text(
        [
          'state = {',
          `\tid = ${state.id}`,
          `\tname = "STATE_${state.id}"`,
          `\tmanpower = ${state.manpower}`,
          ...(state.impassable === true
            ? [
                '\timpassable = yes',
                ...(state.link === undefined ? [] : [`\tforce_link_ownership_to = ${state.link}`]),
              ]
            : []),
          `\tstate_category = ${state.category}`,
          ...(resources.length === 0
            ? []
            : [
                `\tresources = {\n${resources.map(([resource, amount]) => `\t\t${resource} = ${amount}`).join('\n')}\n\t}`,
              ]),
          '\thistory = {',
          ...(state.owner === undefined
            ? []
            : [`\t\towner = ${state.owner}`, `\t\tadd_core_of = ${state.owner}`]),
          ...[...state.victoryPoints].map(
            ([id, value]) => `\t\tvictory_points = { ${provinceId(id)} ${value} }`,
          ),
          '\t\tbuildings = {',
          ...buildings,
          '\t\t}',
          '\t}',
          `\tprovinces = { ${provinceList.join(' ')} }`,
          '}',
          '',
        ].join('\n'),
      ),
    );
  }
  // Countries.
  const countryLocalisation: Array<readonly [string, string]> = [];
  const countryLines: string[] = [];
  const countryColors: string[] = [];
  // Workspace-owned countries keep their own tags, files, histories, flags and names.
  for (const [index, country] of (spec.realms === undefined ? spec.countries : []).entries()) {
    const color = country.color ?? {
      r: 60 + random.int(170),
      g: 60 + random.int(170),
      b: 60 + random.int(170),
    };
    const fileName = `${country.tag} - ${slug(country.name)}`;
    const ideology = country.ideology ?? 'neutrality';
    countryColors.push(
      `${country.tag} = { color = rgb { ${color.r} ${color.g} ${color.b} } color_ui = rgb { ${color.r} ${color.g} ${color.b} } }`,
    );
    const leaderIdeology = {
      neutrality: 'despotism',
      democratic: 'liberalism',
      communism: 'leninism',
      fascism: 'fascism_ideology',
    }[ideology];
    const capitalState = countryCapitalState.get(country.tag)!;
    countryLines.push(`${country.tag} = "countries/${fileName}.txt"`);
    add(
      `common/countries/${fileName}.txt`,
      text(
        `graphical_culture = western_european_gfx\ngraphical_culture_2d = western_european_2d\n\ncolor = { ${color.r} ${color.g} ${color.b} }\n`,
      ),
    );
    const popularity = { democratic: 10, communism: 10, fascism: 10, neutrality: 10 };
    popularity[ideology] = 70;
    add(
      `history/countries/${country.tag} - ${slug(country.name)}.txt`,
      text(
        [
          `capital = ${capitalState.id}`,
          ...(spec.startingScenario
            ? [
                `oob = "${country.tag}_world"`,
                'add_ideas = { limited_conscription civilian_economy export_focus }',
              ]
            : []),
          '',
          'set_research_slots = 3',
          'set_stability = 0.6',
          'set_war_support = 0.2',
          '',
          'set_technology = {',
          '\tinfantry_weapons = 1',
          ...(spec.startingScenario ? ['\tinfantry_weapons1 = 1', '\tbasic_train = 1'] : []),
          '\ttech_support = 1',
          '\ttech_recon = 1',
          '}',
          '',
          'set_politics = {',
          `\truling_party = ${ideology}`,
          `\tlast_election = "${Number(spec.startDate.split('.')[0]) - 4}.1.1"`,
          '\telection_frequency = 48',
          `\telections_allowed = ${ideology === 'democratic' ? 'yes' : 'no'}`,
          '}',
          'set_popularities = {',
          ...Object.entries(popularity).map(([name, value]) => `\t${name} = ${value}`),
          '}',
          ...(spec.startingScenario
            ? [
                `create_country_leader = { name = "${country.tag}_WORLD_LEADER" picture = "gfx/leaders/leader_unknown.dds" ideology = ${leaderIdeology} expire = "1965.1.1" traits = { } }`,
              ]
            : []),
          '',
        ].join('\n'),
      ),
    );
    if (spec.startingScenario) {
      add(
        `history/units/${country.tag}_world.txt`,
        text(
          [
            '# Minimal map-acceptance scenario; no authored campaign or national content.',
            'division_template = {',
            '\tname = "Infantry Division"',
            '\tregiments = {',
            ...Array.from(
              { length: 6 },
              (_, i) => `\t\tinfantry = { x = ${Math.floor(i / 3)} y = ${i % 3} }`,
            ),
            '\t}',
            '}',
            'units = {',
            ...[1, 2].map(
              (i) =>
                `\tdivision = { name = "${country.tag} Infantry ${i}" location = ${provinceId(capitalState.capital)} division_template = "Infantry Division" start_experience_factor = 0.1 start_equipment_factor = 1 }`,
            ),
            '}',
            'instant_effect = {',
            `\tadd_equipment_to_stockpile = { type = infantry_equipment_1 amount = 3000 producer = ${country.tag} }`,
            `\tadd_equipment_to_stockpile = { type = convoy amount = 100 producer = ${country.tag} }`,
            `\tadd_equipment_to_stockpile = { type = train_equipment_1 amount = 100 producer = ${country.tag} }`,
            `\tadd_equipment_production = { equipment = { type = infantry_equipment_1 creator = ${country.tag} } requested_factories = 1 progress = 0.5 efficiency = 50 }`,
            '}',
            '',
          ].join('\n'),
        ),
      );
    }
    countryLocalisation.push(
      [country.tag, country.name],
      [`${country.tag}_DEF`, country.name],
      [`${country.tag}_ADJ`, country.adjective ?? country.name],
      ...(spec.startingScenario
        ? [[`${country.tag}_WORLD_LEADER`, 'Provisional Council'] as const]
        : []),
    );
    // A three-band flag in the country colour, in the three sizes the game draws.
    const dark = {
      r: Math.round(color.r * 0.55),
      g: Math.round(color.g * 0.55),
      b: Math.round(color.b * 0.55),
    };
    const light = {
      r: Math.min(255, color.r + 80),
      g: Math.min(255, color.g + 80),
      b: Math.min(255, color.b + 80),
    };
    for (const [folder, flagWidth, flagHeight] of [
      ['', 82, 52],
      ['medium/', 41, 26],
      ['small/', 10, 7],
    ] as const)
      add(
        `gfx/flags/${folder}${country.tag}.tga`,
        encodeTga(flagWidth, flagHeight, (_x, y) =>
          y < flagHeight / 3 ? light : y < (flagHeight * 2) / 3 ? color : dark,
        ),
        'image/x-tga',
      );
    void index;
  }
  if (spec.realms === undefined) {
    add('common/country_tags/zz_world_countries.txt', text(`${countryLines.join('\n')}\n`));
    add('common/countries/colors.txt', text(`${countryColors.join('\n')}\n`));
  }
  if (spec.startingScenario) {
    for (const tag of spec.realms === undefined ? (context.inheritedCountryTags ?? []) : [])
      if (!countryNames.has(tag))
        add(
          `history/countries/${tag} - inactive world.txt`,
          text('# Inherited tag has no territory or active starting country in this world.\n'),
        );
    add(
      'common/on_actions/world.txt',
      text('# Old-world startup hooks are replaced for this generated map.\non_actions = { }\n'),
    );
    add(
      'common/ai_strategy_plans/world.txt',
      text('# No country-specific old-world AI plans apply.\n'),
    );
    add(
      'common/ai_areas/world.txt',
      text(
        `areas = { world = { strategic_regions = { ${[...regionMembers.keys()].sort((a, b) => a - b).join(' ')} } } }\n`,
      ),
    );
  }
  // The start bookmark lists the largest countries as majors.
  const ranked = [...spec.countries].sort(
    (left, right) =>
      states
        .filter((state) => state.owner === right.tag)
        .reduce((sum, state) => sum + state.manpower, 0) -
        states
          .filter((state) => state.owner === left.tag)
          .reduce((sum, state) => sum + state.manpower, 0) || (left.tag < right.tag ? -1 : 1),
  );
  const majors = spec.realms === undefined ? ranked.slice(0, Math.min(7, ranked.length)) : [];
  if (spec.realms === undefined)
    add(
      'common/bookmarks/world.txt',
      text(
        [
          'bookmarks = {',
          '\tbookmark = {',
          '\t\tname = "WORLD_BOOKMARK_NAME"',
          '\t\tdesc = "WORLD_BOOKMARK_DESC"',
          `\t\tdate = ${spec.startDate}.12`,
          '\t\tpicture = "GFX_select_date_1936"',
          `\t\tdefault_country = "${majors[0]!.tag}"`,
          '\t\tdefault = yes',
          ...majors.map(
            (country) =>
              `\t\t"${country.tag}" = {\n\t\t\thistory = "${country.tag}_WORLD_DESC"\n\t\t\tideology = ${country.ideology ?? 'neutrality'}\n\t\t}`,
          ),
          '\t\t"---" = {\n\t\t\thistory = "WORLD_OTHER_DESC"\n\t\t}',
          '\t\teffect = {\n\t\t\trandomize_weather = 22345\n\t\t}',
          '\t}',
          '}',
          '',
        ].join('\n'),
      ),
    );
  const realmSummary = () => {
    const landPixels = landIds.reduce((sum, id) => sum + provinces.size[id]!, 0);
    const weights = spec.countries.reduce((sum, country) => sum + (country.share ?? 1), 0);
    return {
      countries: spec.countries.map((country, index) => {
        const ownedStates = states.filter((state) => state.owner === country.tag);
        const pixels = ownedStates.reduce(
          (sum, state) =>
            sum + state.provinces.reduce((inner, id) => inner + provinces.size[id]!, 0),
          0,
        );
        return {
          tag: country.tag,
          capitalState: countryCapitalState.get(country.tag)!.id,
          capitalProvince: provinceId(capitals[index]!),
          states: ownedStates.map(({ id }) => id),
          provinces: ownedStates.reduce((sum, state) => sum + state.provinces.length, 0),
          landShare: Math.round((pixels / landPixels) * 10_000) / 10_000,
          targetShare: Math.round(((country.share ?? 1) / weights) * 10_000) / 10_000,
        };
      }),
      unownedStates: states.filter((state) => state.owner === undefined).map(({ id }) => id),
    };
  };
  // Localisation for everything named above.
  add(
    `${context.localisationRoot}/replace/world_l_english.yml`,
    localisation([
      ...states.map(
        (state) =>
          [
            `STATE_${state.id}`,
            stateNames.get(state.id) ?? `${ownerName(state)} District ${state.id}`,
          ] as const,
      ),
      ...states.flatMap((state) =>
        [...state.victoryPoints.keys()].map(
          (id) =>
            [
              `VICTORY_POINTS_${provinceId(id)}`,
              cityNames.get(id) ?? `${ownerName(state)} Settlement ${provinceId(id)}`,
            ] as const,
        ),
      ),
      ...[...regionMembers.keys()]
        .sort((a, b) => a - b)
        .map(
          (region) =>
            [`STRATEGICREGION_${region}`, regionNames.get(region) ?? `Region ${region}`] as const,
        ),
      ...(spec.referenceLabels ?? []).map(
        (label, index) => [`WORLD_GEOGRAPHY_${index + 1}`, label.name] as const,
      ),
      ...[...lakeNames]
        .sort((a, b) => a[0] - b[0])
        .map(([id, name]) => [`PROV${provinceId(id)}`, name] as const),
      ...continentNames.map((name, index) => [`world_continent_${index + 1}`, name] as const),
      ...countryLocalisation,
      ...(spec.realms === undefined
        ? ([
            ['WORLD_BOOKMARK_NAME', spec.worldName ?? 'A New World'],
            ['WORLD_BOOKMARK_DESC', 'Nations of an unfamiliar map at the dawn of the war.'],
            ['WORLD_OTHER_DESC', 'Any other nation of this world.'],
          ] as const)
        : []),
      ...majors.map(
        (country) =>
          [
            `${country.tag}_WORLD_DESC`,
            `${country.name} begins the game among the strongest nations.`,
          ] as const,
      ),
    ]),
  );
  return {
    files,
    warnings: [...interpretationWarnings, ...drainage.warnings],
    notes,
    ...(synthesized === undefined ? {} : { terrain: synthesized }),
    ...(economy === undefined ? {} : { railCost: economy.railCost }),
    ...(gameplay === undefined ? {} : { gameplay: { crossings: gameplay.crossings, economy } }),
    summary: {
      width,
      height,
      landProvinces: landIds.length,
      seaProvinces: seaIds.length,
      lakeProvinces: lakeIds.length,
      states: states.length,
      landRegions: landRegionCount,
      seaRegions: seaRegionCount,
      countries: spec.countries.length,
      rivers: riverCount,
    },
    ...(spec.realms === undefined ? {} : { realms: realmSummary() }),
    ...(spec.inheritedContinents === 'drop'
      ? {
          droppedContinents: (context.continentKeys ?? []).filter(
            (key) => !generatedContinentKeys.includes(key),
          ),
        }
      : {}),
  };
}
