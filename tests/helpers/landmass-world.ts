import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { createBmp, type RgbColor } from '../../src/hoi4_agent_tools/map/bmp.js';
import { encodeDds } from '../../src/hoi4_agent_tools/map/world.js';

/**
 * The synthetic world of `engine/crates/map/tests/landmass.rs`, written as mod files: a 512x256
 * map with a continent of 18 land provinces (32-pixel cells, x 24..120, y 48..240) in a sea of 32 sea provinces (64-pixel
 * cells, after a 16-pixel sea strip on the west edge that row 0's region holds; the land starts 16
 * pixels below a cell line; rows 1 and 3 are offset by half a cell, 96 pixels wide at the west edge and 32 at the east,
 * so no four sea provinces meet at a corner: the map rewrite blocks a four-province corner inside
 * an operation's footprint even when the baseline had it), one state pair owned by AAA, a land region and one naval region per sea row,
 * except that sea row 1 is split into region 3 (columns 0-4) and region 7 (columns 5-7). Every
 * byte is written by the test; no game or mod file is used.
 */
export const LANDMASS_WORLD = { width: 512, height: 256 } as const;
const W = 512;
const H = 256;
const LAND = [24, 48, 120, 240] as const;
const CELL = 32;
const SEA_CELL = 64;
const LAND_COLUMNS = (LAND[2] - LAND[0]) / CELL;
const LAND_COUNT = LAND_COLUMNS * ((LAND[3] - LAND[1]) / CELL);
const SEA_COUNT = (W / SEA_CELL) * (H / SEA_CELL);
/** A sea strip along the west edge, so the map's east-west seam never has four provinces at a corner. */
const SEAM = 16;
const SEAM_ID = 1 + LAND_COUNT + SEA_COUNT;

function onLand(x: number, y: number): boolean {
  return x >= LAND[0] && x < LAND[2] && y >= LAND[1] && y < LAND[3];
}

export function landmassProvinceAt(x: number, y: number): number {
  if (onLand(x, y)) {
    // Odd land rows are offset by 12 pixels, so no four land provinces meet at a corner and no land
    // line meets a sea line.
    const row = Math.floor((y - LAND[1]) / CELL);
    const column =
      row % 2 === 1
        ? Math.min(LAND_COLUMNS - 1, Math.max(0, Math.floor((x - LAND[0] - 12) / CELL)))
        : Math.floor((x - LAND[0]) / CELL);
    return 1 + row * LAND_COLUMNS + column;
  }
  if (x < SEAM) return SEAM_ID;
  const row = Math.floor(y / SEA_CELL);
  const column =
    row % 2 === 1
      ? Math.min(W / SEA_CELL - 1, Math.max(0, Math.floor((x - SEA_CELL / 2) / SEA_CELL)))
      : Math.floor(x / SEA_CELL);
  return 1 + LAND_COUNT + row * (W / SEA_CELL) + column;
}

/** The sea province of row 1, column `column` (columns 1-6 span x 32 + 64 * column to 96 + 64 * column). */
export function rowOneCell(column: number): number {
  return landmassProvinceAt(column * SEA_CELL + SEA_CELL, SEA_CELL + SEA_CELL / 2);
}

function colour(id: number): RgbColor {
  return { r: 1 + (id % 250), g: 1 + Math.floor(id / 250), b: 77 };
}

const GREY: RgbColor[] = Array.from({ length: 256 }, (_, v) => ({ r: v, g: v, b: v }));

function indexed(width: number, height: number, value: (x: number, y: number) => number): Buffer {
  const pixels = new Uint8Array(width * height);
  for (let y = 0; y < height; y += 1)
    for (let x = 0; x < width; x += 1) pixels[y * width + x] = value(x, y);
  return createBmp({ width, height, bitsPerPixel: 8, palette: GREY, indexedPixels: pixels });
}

function seaRegion(id: number, provinces: readonly number[]): string {
  return `strategic_region={\n\tid=${id}\n\tname="STRATEGICREGION_${id}"\n\tprovinces={\n\t\t${provinces.join(' ')} \n\t}\n\tnaval_terrain=water_deep_ocean\n\tweather={\n\t\tperiod={\n\t\t\tbetween={ 0.0 30.11 }\n\t\t\ttemperature={ -5.0 10.0 }\n\t\t\tno_phenomenon=0.5\n\t\t\train_light=0.5\n\t\t\train_heavy=0.0\n\t\t\tsnow=0.0\n\t\t\tblizzard=0.0\n\t\t\tarctic_water=0.0\n\t\t\tmud=0.0\n\t\t\tsandstorm=0.0\n\t\t\tmin_snow_level=0.0\n\t\t}\n\t}\n}\n`;
}

/** Writes the world into `modRoot`, with `extra` files (relative path to text) on top. */
export async function writeLandmassWorld(
  modRoot: string,
  extra: Readonly<Record<string, string>> = {},
): Promise<void> {
  const coastal = new Set<number>();
  for (let y = 0; y < H; y += 1)
    for (let x = 0; x < W; x += 1)
      for (const [nx, ny] of [
        [(x + 1) % W, y],
        [x, y + 1],
      ] as const) {
        if (ny >= H || onLand(x, y) === onLand(nx, ny)) continue;
        coastal.add(landmassProvinceAt(x, y));
        coastal.add(landmassProvinceAt(nx, ny));
      }
  let definitions = '0;0;0;0;land;false;unknown;0\r\n';
  for (let id = 1; id <= SEAM_ID; id += 1) {
    const { r, g, b } = colour(id);
    const land = id <= LAND_COUNT;
    definitions += `${id};${r};${g};${b};${land ? 'land' : 'sea'};${coastal.has(id)};${land ? 'plains' : 'ocean'};${land ? 1 : 0}\r\n`;
  }
  const half = LAND_COUNT / 2;
  const range = (from: number, to: number) =>
    Array.from({ length: to - from + 1 }, (_, i) => from + i);
  const state = (id: number, provinces: number[]) =>
    `state = {\n\tid = ${id}\n\tname = "STATE_${id}"\n\tmanpower = 1000\n\tstate_category = rural\n\tprovinces = { ${provinces.join(' ')} }\n\thistory = { owner = AAA add_core_of = AAA buildings = { infrastructure = 1 } }\n}\n`;
  const rgb = new Uint8Array(W * H * 3);
  for (let y = 0; y < H; y += 1)
    for (let x = 0; x < W; x += 1) {
      const { r, g, b } = colour(landmassProvinceAt(x, y));
      rgb.set([r, g, b], (y * W + x) * 3);
    }
  const files: Record<string, Buffer | string> = {
    'map/provinces.bmp': createBmp({ width: W, height: H, bitsPerPixel: 24, rgbBytes: rgb }),
    'map/definition.csv': definitions,
    'map/heightmap.bmp': indexed(W, H, (x, y) => (onLand(x, y) ? 110 : 80)),
    'map/terrain.bmp': indexed(W, H, (x, y) => (onLand(x, y) ? 0 : 15)),
    'map/rivers.bmp': indexed(W, H, (x, y) => (onLand(x, y) ? 255 : 254)),
    'map/trees.bmp': indexed(150, 75, () => 0),
    'map/cities.bmp': indexed(W, H, () => 0),
    'map/world_normal.bmp': createBmp({
      width: W / 2,
      height: H / 2,
      bitsPerPixel: 24,
      rgbPixels: Array.from({ length: (W / 2) * (H / 2) }, () => ({ r: 128, g: 128, b: 255 })),
    }),
    'map/terrain/colormap_rgb_cityemissivemask_a.dds': encodeDds(
      W / 2,
      H / 2,
      new Uint8Array(Array.from({ length: (W * H) / 4 }, () => [60, 110, 90, 0]).flat()),
    ),
    'map/continent.txt': 'continents = {\n\tnorth\n}\n',
    'map/adjacencies.csv':
      'From;To;Type;Through;start_x;start_y;stop_x;stop_y;adjacency_rule_name;Comment\r\n-1;-1;;-1;-1;-1;-1;-1;-1\r\n',
    'map/supply_nodes.txt': '1 1\n',
    'map/railways.txt': '',
    'map/buildings.txt': '',
    'map/unitstacks.txt': '',
    'map/weatherpositions.txt': '',
    'common/country_tags/00_countries.txt': 'AAA = "countries/Alpha.txt"\n',
    'history/states/1-west.txt': state(1, range(1, half)),
    'history/states/2-east.txt': state(2, range(half + 1, LAND_COUNT)),
    'map/strategicregions/1-land.txt': seaRegion(1, range(1, LAND_COUNT)).replace(
      '\tnaval_terrain=water_deep_ocean\n',
      '',
    ),
  };
  for (let row = 0; row < H / SEA_CELL; row += 1) {
    const ids = range(0, W / SEA_CELL - 1).map(
      (column) => 1 + LAND_COUNT + row * (W / SEA_CELL) + column,
    );
    if (row === 1) {
      files['map/strategicregions/3-sea.txt'] = seaRegion(3, ids.slice(0, 5));
      files['map/strategicregions/7-sea.txt'] = seaRegion(7, ids.slice(5));
    } else
      files[`map/strategicregions/${2 + row}-sea.txt`] = seaRegion(
        2 + row,
        row === 0 ? [...ids, SEAM_ID] : ids,
      );
  }
  for (let level = 0; level < 3; level += 1) {
    const [w, h] = [W >> (level + 1), H >> (level + 1)];
    files[`map/terrain/colormap_water_${level}.dds`] = encodeDds(
      w,
      h,
      new Uint8Array(Array.from({ length: w * h }, () => [90, 60, 30, 255]).flat()),
    );
  }
  for (const [relative, content] of Object.entries({ ...files, ...extra })) {
    const target = path.join(modRoot, relative);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, content);
  }
}

/** A disc island of `radius` pixels around map pixel (`cx`, `cy`), as a geography model. */
export function discIsland(cx: number, cy: number, radius: number): Record<string, unknown> {
  const ring = Array.from({ length: 48 }, (_, i) => {
    const angle = (2 * Math.PI * i) / 48;
    return [(cx + radius * Math.cos(angle)) / W, (cy + radius * Math.sin(angle)) / H];
  });
  return {
    version: 1,
    lands: [{ id: 'isle', kind: 'island', coastDetail: 0, polygons: [ring] }],
  };
}
