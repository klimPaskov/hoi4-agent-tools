import { execFile } from 'node:child_process';
import { copyFile, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { canonicalJson, sha256Bytes } from '../core/canonical.js';
import { locateEngineBinary } from '../core/engine-client.js';
import type { ScannedFile } from '../core/scanner.js';
import { ServiceError } from '../core/result.js';
import type { MapWorkspaceIndex } from './model.js';
import { resolveRenderTile, type MapRenderBundle, type MapRenderOptions } from './render.js';

/**
 * The look layer of `hoi4.map_inspect`: the chosen box drawn the way the game draws it. The pixel
 * work is the engine's `map-look` command (`engine/crates/map/src/render/look.rs`); this file
 * picks the files (the mod's with the base game's as fallback), builds the province table and the
 * owner colours of the box and reads the PNG back.
 */

export const LOOK_DEFAULT_WIDTH = 1920;
const LOOK_MARGIN = 12;
const LOOK_TIMEOUT_MS = 180_000;
const LOOK_MAX_PIXELS = 40_000_000;

export interface MapLookDetails {
  mode: 'terrain' | 'political';
  scale: number;
  notDrawn: string[];
  missing: string[];
  files: string[];
}

export interface MapLookBundle extends MapRenderBundle {
  look: MapLookDetails;
}

/** The patterns that find every file the look needs, for each map root. */
export function lookFilePatterns(mapRoots: readonly string[]): string[] {
  const patterns = new Set<string>(['common/terrain/*.txt', 'common/countries/colors.txt']);
  for (const root of mapRoots) {
    const base = root.replaceAll('\\', '/').replace(/\/+$/u, '');
    for (const name of ['terrain.bmp', 'heightmap.bmp', 'rivers.bmp', 'world_normal.bmp'])
      patterns.add(`${base}/${name}`);
    patterns.add(`${base}/terrain/*.dds`);
  }
  return [...patterns].sort();
}

function activeBySuffix(files: readonly ScannedFile[], suffix: string): ScannedFile | undefined {
  const wanted = suffix.toLowerCase();
  return files.find(
    (file) =>
      file.shadowedBy === undefined &&
      file.relativePath.replaceAll('\\', '/').toLowerCase().endsWith(`/${wanted}`),
  );
}

/** `[terrain.bmp index, atlas texture]` of every `terrain = { ... }` entry, later files win. */
export function parseTerrainTextures(files: readonly ScannedFile[]): [number, number][] {
  const table = new Map<number, number>();
  const sorted = files
    .filter(
      (file) =>
        file.shadowedBy === undefined &&
        /^common\/terrain\/[^/]+\.txt$/iu.test(file.relativePath.replaceAll('\\', '/')),
    )
    .sort((left, right) => left.loadOrder - right.loadOrder);
  for (const file of sorted) {
    const text = file.bytes.toString('utf8').replace(/#[^\n]*/gu, '');
    const block = /(^|\n)\s*terrain\s*=\s*\{/u.exec(text);
    if (block === null) continue;
    const body = text.slice(block.index + block[0].length);
    const entry = /[\w-]+\s*=\s*\{([^{}]*?)color\s*=\s*\{\s*(\d+)\s*\}([^{}]*)\}/gu;
    for (const match of body.matchAll(entry)) {
      const texture = /texture\s*=\s*(\d+)/u.exec(`${match[1] ?? ''} ${match[3] ?? ''}`);
      if (texture !== null) table.set(Number(match[2]), Number(texture[1]));
    }
  }
  return [...table];
}

function hsvToRgb(h: number, s: number, v: number): [number, number, number] {
  const f = (n: number): number => {
    const k = (n + h * 6) % 6;
    return v - v * s * Math.max(0, Math.min(k, 4 - k, 1));
  };
  return [Math.round(f(5) * 255), Math.round(f(3) * 255), Math.round(f(1) * 255)];
}

/** The map colour of each country tag from `common/countries/colors.txt`. */
export function parseCountryColors(
  files: readonly ScannedFile[],
): Map<string, [number, number, number]> {
  const colors = new Map<string, [number, number, number]>();
  const sorted = files
    .filter(
      (file) =>
        file.shadowedBy === undefined &&
        file.relativePath.replaceAll('\\', '/').toLowerCase() === 'common/countries/colors.txt',
    )
    .sort((left, right) => left.loadOrder - right.loadOrder);
  for (const file of sorted) {
    const text = file.bytes.toString('utf8').replace(/#[^\n]*/gu, '');
    const entry =
      /([A-Za-z0-9_]{3})\s*=\s*\{[^{}]*?\bcolor\s*=\s*(rgb|hsv)?\s*\{\s*([\d.]+)\s+([\d.]+)\s+([\d.]+)\s*\}/giu;
    for (const match of text.matchAll(entry)) {
      const [a, b, c] = [Number(match[3]), Number(match[4]), Number(match[5])];
      const tag = match[1] ?? '';
      if (match[2]?.toLowerCase() === 'hsv') colors.set(tag, hsvToRgb(a, b, c));
      else if (a <= 1 && b <= 1 && c <= 1 && match[3]?.includes('.') === true)
        colors.set(tag, [Math.round(a * 255), Math.round(b * 255), Math.round(c * 255)]);
      else colors.set(tag, [a, b, c]);
    }
  }
  return colors;
}

function fallbackColor(tag: string): [number, number, number] {
  const hash = sha256Bytes(`owner:${tag}`);
  return [
    48 + (Number.parseInt(hash.slice(0, 2), 16) % 176),
    48 + (Number.parseInt(hash.slice(2, 4), 16) % 176),
    48 + (Number.parseInt(hash.slice(4, 6), 16) % 176),
  ];
}

function runEngine(args: string[], signal?: AbortSignal): Promise<string> {
  const located = locateEngineBinary();
  if (!('path' in located))
    throw new ServiceError('ENGINE_UNAVAILABLE', located.message, { reason: located.reason });
  const script = /\.(?:c|m)?js$/iu.test(located.path);
  return new Promise((resolve, reject) => {
    execFile(
      script ? process.execPath : located.path,
      script ? [located.path, ...args] : args,
      {
        timeout: LOOK_TIMEOUT_MS,
        maxBuffer: 16 * 1024 * 1024,
        windowsHide: true,
        ...(signal === undefined ? {} : { signal }),
      },
      (error, stdout, stderr) => {
        if (error !== null) {
          reject(
            new ServiceError(
              'MAP_LOOK_ENGINE_FAILED',
              `hoi4-engine map-look failed: ${(stderr || error.message).slice(-400)}`,
              { reason: 'engine_failed' },
            ),
          );
          return;
        }
        resolve(stdout);
      },
    );
  });
}

export interface LookInput {
  index: MapWorkspaceIndex;
  options: MapRenderOptions;
  mapRoots: readonly string[];
  scan: (patterns: string[]) => Promise<readonly ScannedFile[]>;
  tune?: Record<string, unknown>;
}

export async function renderLook(input: LookInput): Promise<MapLookBundle> {
  const { index, options } = input;
  const raster = index.raster;
  if (raster === undefined)
    throw new ServiceError(
      'MAP_RENDER_RASTER_MISSING',
      'Cannot render without a valid province bitmap and definitions',
    );
  const tile = resolveRenderTile(index, raster, options) ?? {
    x: 0,
    y: 0,
    width: raster.width,
    height: raster.height,
  };
  if (tile.x + tile.width > raster.width || tile.y + tile.height > raster.height)
    throw new ServiceError(
      'MAP_TILE_OUT_OF_BOUNDS',
      'Map tile extends beyond the province raster',
      { tile, rasterWidth: raster.width, rasterHeight: raster.height },
    );
  const outWidth = options.look?.width ?? LOOK_DEFAULT_WIDTH;
  const outHeight = Math.max(1, Math.round((tile.height * outWidth) / tile.width));
  if (outWidth * outHeight > LOOK_MAX_PIXELS)
    throw new ServiceError(
      'MAP_LOOK_TOO_LARGE',
      'The look render would exceed 40 million pixels; choose a smaller box or a smaller width',
      { outWidth, outHeight },
    );
  const mode = options.look?.mode ?? 'terrain';
  const files = await input.scan(lookFilePatterns(input.mapRoots));
  const pick = (name: string): ScannedFile | undefined => activeBySuffix(files, name);
  const missing: string[] = [];
  const used: string[] = [];
  const path_ = (name: string, label = name): string | undefined => {
    const file = pick(name);
    if (file === undefined) {
      missing.push(`${label} was found neither in the mod nor in the base game`);
      return undefined;
    }
    used.push(file.displayPath);
    return file.absolutePath;
  };
  const atlas = ['terrain/atlas0.dds', 'terrain/atlas1.dds', 'terrain/atlas2.dds']
    .map((name) => path_(name))
    .filter((value): value is string => value !== undefined);
  const atlasNormal = [
    'terrain/atlas_normal0.dds',
    'terrain/atlas_normal1.dds',
    'terrain/atlas_normal2.dds',
  ]
    .map((name) => path_(name))
    .filter((value): value is string => value !== undefined);
  const request = {
    schema: 'hoi4-map-look-request/1',
    region: tile,
    outWidth,
    outHeight,
    mode,
    margin: LOOK_MARGIN,
    files: {
      terrain: path_('terrain.bmp'),
      heights: path_('heightmap.bmp'),
      rivers: path_('rivers.bmp'),
      normals: path_('world_normal.bmp'),
      colormap: path_('terrain/colormap_rgb_cityemissivemask_a.dds'),
      water: path_('terrain/colormap_water_0.dds'),
      atlas,
      atlasNormal,
      underwater: path_('terrain/underwater_terrain_0.dds'),
      snow: path_('terrain/snow_normal_rgb_diffuse_a.dds'),
      snowNoise: path_('terrain/citylights_rgb_snowmask_a_0.dds'),
      borderCountry: path_('terrain/border_country_0.dds'),
      borderState: path_('terrain/border_state_0.dds'),
      borderProvince: path_('terrain/border_province_0.dds'),
      borderSea: path_('terrain/border_sea_0.dds'),
      borderSeaRegion: path_('terrain/border_sea_region_0.dds'),
    },
    terrainTextures: parseTerrainTextures(files),
    provinces: [] as number[][],
    owners: [] as number[][],
    idsFile: '',
    ...(input.tune === undefined && options.look?.snow === undefined
      ? {}
      : {
          tune: {
            ...input.tune,
            ...(options.look?.snow === undefined ? {} : { snow: options.look.snow }),
          },
        }),
  };

  // The province ids of the box and its margin, -1 outside the map.
  const gridWidth = tile.width + 2 * LOOK_MARGIN;
  const gridHeight = tile.height + 2 * LOOK_MARGIN;
  const ids = new Int32Array(gridWidth * gridHeight).fill(-1);
  const present = new Set<number>();
  for (let row = 0; row < gridHeight; row += 1) {
    const y = tile.y - LOOK_MARGIN + row;
    if (y < 0 || y >= raster.height) continue;
    for (let column = 0; column < gridWidth; column += 1) {
      const x = tile.x - LOOK_MARGIN + column;
      if (x < 0 || x >= raster.width) continue;
      const id = raster.provinceIds[y * raster.width + x] ?? -1;
      ids[row * gridWidth + column] = id;
      if (id >= 0) present.add(id);
    }
  }
  const colors = parseCountryColors(files);
  const ownerIndex = new Map<string, number>();
  for (const id of [...present].sort((left, right) => left - right)) {
    const definition = index.definitionsById.get(id);
    if (definition === undefined) continue;
    const kind = definition.type === 'land' ? 0 : definition.type === 'lake' ? 2 : 1;
    let stateId = -1;
    let ownerId = -1;
    if (kind === 0) {
      const states = index.stateForProvince(id);
      const state = states.length === 1 ? states[0] : undefined;
      if (state !== undefined) {
        stateId = state.id;
        if (state.owner !== undefined) {
          let slot = ownerIndex.get(state.owner);
          if (slot === undefined) {
            slot = request.owners.length;
            ownerIndex.set(state.owner, slot);
            request.owners.push([...(colors.get(state.owner) ?? fallbackColor(state.owner))]);
          }
          ownerId = slot;
        }
      }
    }
    const regions = kind === 0 ? [] : index.regionForProvince(id);
    request.provinces.push([
      id,
      kind,
      stateId,
      ownerId,
      regions.length === 1 ? (regions[0]?.id ?? -1) : -1,
    ]);
  }
  // Political mode with land and no owner would quietly return the terrain picture. That happens
  // when the state files were not read, for example a history folder reached through a link,
  // which the workspace index does not follow.
  const landProvinces = request.provinces.filter((row) => row[1] === 0).length;
  if (mode === 'political' && landProvinces > 0 && request.owners.length === 0)
    throw new ServiceError(
      'MAP_LOOK_NO_OWNERS',
      `Political mode found no owner for any of the ${landProvinces} land provinces in the box, so it would draw the terrain picture. The state files were not read or name no owner: check history/states in the mod and the base game (a folder reached through a junction or symbolic link is not indexed), or ask for mode "terrain".`,
      { landProvinces, statesIndexed: index.states.length },
    );

  const directory = await mkdtemp(path.join(tmpdir(), 'hoi4-map-look-'));
  try {
    const idsPath = path.join(directory, 'ids.bin');
    await writeFile(idsPath, Buffer.from(ids.buffer, ids.byteOffset, ids.byteLength));
    request.idsFile = idsPath;
    const requestPath = path.join(directory, 'request.json');
    const outputPath = path.join(directory, 'look.png');
    await writeFile(requestPath, JSON.stringify(request));
    // A debugging aid: keep the request and the ids to try other tunings with the engine alone.
    const keep = process.env.HOI4_MAP_LOOK_KEEP;
    if (keep !== undefined && keep !== '') {
      await copyFile(idsPath, path.join(keep, 'ids.bin'));
      await writeFile(
        path.join(keep, 'request.json'),
        JSON.stringify({ ...request, idsFile: path.join(keep, 'ids.bin') }),
      );
    }
    const stdout = await runEngine(
      ['map-look', '--request', requestPath, '--output', outputPath],
      options.signal,
    );
    const report = JSON.parse(stdout) as {
      scale: number;
      missing: string[];
      notDrawn: string[];
    };
    const png = await readFile(outputPath);
    const look: MapLookDetails = {
      mode,
      scale: report.scale,
      notDrawn: report.notDrawn,
      missing: [...missing, ...report.missing],
      files: used,
    };
    const json = `${canonicalJson({
      schemaVersion: 'map-look.v1',
      layer: 'look',
      tile,
      output: { width: outWidth, height: outHeight },
      raster: { width: raster.width, height: raster.height },
      ...look,
    })}\n`;
    const html = '';
    return {
      width: outWidth,
      height: outHeight,
      tile,
      png,
      json,
      html,
      hashes: { png: sha256Bytes(png), json: sha256Bytes(json), html: sha256Bytes(html) },
      look,
    };
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}
