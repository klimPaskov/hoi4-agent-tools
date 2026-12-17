import { describe, expect, it } from 'vitest';
import { BmpImage } from '../../src/hoi4_agent_tools/map/bmp.js';
import { climateLatitude, rampTemperature } from '../../src/hoi4_agent_tools/map/climate.js';
import type { ReferenceWorldRaster } from '../../src/hoi4_agent_tools/map/reference-world.js';
import { generateWorld, type WorldSpec } from '../../src/hoi4_agent_tools/map/world.js';
import { mapOperationSchema } from '../../src/hoi4_agent_tools/schemas/map.js';

const context = {
  palettes: {},
  mapRoot: 'map',
  statesRoot: 'history/states',
  localisationRoot: 'localisation',
};

const SIZE = 256;

/** A tall block of land from near the top edge to near the bottom edge, so regions span the rows. */
function spec(extra: Partial<WorldSpec> = {}): WorldSpec {
  const surface: ReferenceWorldRaster = {
    width: SIZE,
    height: SIZE,
    sourceWidth: SIZE,
    sourceHeight: SIZE,
    referenceBounds: { x: 0, y: 0, width: SIZE, height: SIZE },
    kind: new Uint8Array(SIZE * SIZE),
    terrain: new Uint8Array(SIZE * SIZE),
    elevation: new Float32Array(SIZE * SIZE).fill(-0.1),
    moisture: new Float32Array(SIZE * SIZE).fill(0.5),
    country: new Uint16Array(SIZE * SIZE),
    rivers: [],
    diagnostics: [],
    inferredCountries: [{ id: 1, name: 'Longland', color: { r: 170, g: 80, b: 60 } }],
  };
  for (let y = 8; y < SIZE - 8; y += 1)
    for (let x = 64; x < 192; x += 1) {
      const p = y * SIZE + x;
      surface.kind[p] = 1;
      surface.terrain[p] = 1;
      surface.elevation[p] = 0.1;
      surface.country[p] = 1;
    }
  return {
    width: SIZE,
    height: SIZE,
    seed: 23,
    landCoverage: 0.4,
    continents: 1,
    landProvincePixels: 250,
    seaProvincePixels: 600,
    provincesPerState: 4,
    landProvincesPerRegion: 6,
    seaProvincesPerRegion: 10,
    rivers: 0,
    startDate: '1936.1.1',
    countries: [{ tag: 'AAA', name: 'Longland' }],
    referenceSurface: surface,
    ...extra,
  };
}

/** Each land strategic region's mean row (0 top, 1 bottom) and the annual mean of its weather. */
function regionClimate(input: WorldSpec): Array<{ y: number; annual: number }> {
  const result = generateWorld(input, context);
  const files = new Map(result.files.map((file) => [file.relativePath, file.content]));
  const bitmap = BmpImage.decode(files.get('map/provinces.bmp')!);
  const idOf = new Map<string, number>();
  const land = new Set<number>();
  for (const line of files.get('map/definition.csv')!.toString().split(/\r?\n/u)) {
    const parts = line.split(';');
    if (parts.length < 5 || !/^\d+$/u.test(parts[0]!)) continue;
    idOf.set(parts.slice(1, 4).join(','), Number(parts[0]));
    if (parts[4] === 'land') land.add(Number(parts[0]));
  }
  const rows = new Map<number, { sum: number; count: number }>();
  for (let y = 0; y < SIZE; y += 1)
    for (let x = 0; x < SIZE; x += 1) {
      const c = bitmap.rgbAt(x, y);
      const id = idOf.get(`${c.r},${c.g},${c.b}`);
      if (id === undefined || !land.has(id)) continue;
      const row = rows.get(id) ?? { sum: 0, count: 0 };
      row.sum += (y + 0.5) / SIZE;
      row.count += 1;
      rows.set(id, row);
    }
  const out: Array<{ y: number; annual: number }> = [];
  for (const [path, content] of files) {
    if (!path.startsWith('map/strategicregions/')) continue;
    const text = content.toString();
    const members = /provinces=\{\s*([\d ]+)\s*\}/u
      .exec(text)![1]!
      .trim()
      .split(/\s+/u)
      .map(Number)
      .filter((id) => land.has(id));
    if (members.length === 0) continue;
    const temperatures = [...text.matchAll(/temperature=\{ (-?[\d.]+) (-?[\d.]+) \}/gu)].map(
      (match) => (Number(match[1]) + Number(match[2])) / 2,
    );
    const ys = members.map((id) => rows.get(id)!.sum / rows.get(id)!.count);
    out.push({
      y: ys.reduce((a, b) => a + b, 0) / ys.length,
      annual: temperatures.reduce((a, b) => a + b, 0) / temperatures.length,
    });
  }
  return out;
}

function correlation(a: readonly number[], b: readonly number[]): number {
  const mean = (v: readonly number[]) => v.reduce((s, x) => s + x, 0) / v.length;
  const ma = mean(a);
  const mb = mean(b);
  let num = 0;
  let da = 0;
  let db = 0;
  for (let i = 0; i < a.length; i += 1) {
    num += (a[i]! - ma) * (b[i]! - mb);
    da += (a[i]! - ma) ** 2;
    db += (b[i]! - mb) ** 2;
  }
  return num / Math.sqrt(da * db);
}

describe('the climate of create_world (issue 265)', () => {
  it('interpolates a ramp and turns it into the default world latitude of the same mean', () => {
    const ramp = {
      temperatureRamp: [
        { y: 0.2, temperature: -10 },
        { y: 0.8, temperature: 20 },
      ],
    };
    expect(rampTemperature(ramp, 0)).toBe(-10);
    expect(rampTemperature(ramp, 0.5)).toBeCloseTo(5);
    expect(rampTemperature(ramp, 1)).toBe(20);
    // The default world: 30 C at the equator, 45 C colder at an edge row.
    expect(
      climateLatitude(
        {
          temperatureRamp: [
            { y: 0, temperature: 30 },
            { y: 1, temperature: 30 },
          ],
        },
        0.5,
      ),
    ).toBe(0);
    expect(
      climateLatitude(
        {
          temperatureRamp: [
            { y: 0, temperature: -15 },
            { y: 1, temperature: -15 },
          ],
        },
        0.5,
      ),
    ).toBe(1);
  });

  it('keeps the default world symmetric about the middle row', () => {
    const regions = regionClimate(spec());
    expect(regions.length).toBeGreaterThan(5);
    const fromMiddle = regions.map(({ y }) => Math.abs(y - 0.5));
    expect(
      correlation(
        fromMiddle,
        regions.map(({ annual }) => annual),
      ),
    ).toBeLessThan(-0.8);
  });

  it('follows a one-sided ramp: cold in the north, warm all the way to the south edge', () => {
    const climate = {
      temperatureRamp: [
        { y: 0, temperature: -12 },
        { y: 1, temperature: 26 },
      ],
    };
    const regions = regionClimate(spec({ climate }));
    expect(regions.length).toBeGreaterThan(5);
    const requested = regions.map(({ y }) => rampTemperature(climate, y));
    const written = regions.map(({ annual }) => annual);
    expect(correlation(requested, written)).toBeGreaterThan(0.8);
    // The southernmost region is the warmest, not cold again as past an equator.
    const south = regions.reduce((a, b) => (b.y > a.y ? b : a));
    expect(south.annual).toBeGreaterThan(15);
  });

  it('accepts a ramp in the request and refuses a repeated row', () => {
    const base = { id: 'world', kind: 'create_world' };
    expect(
      mapOperationSchema.safeParse({
        ...base,
        climate: {
          temperatureRamp: [
            { y: 0, temperature: -12 },
            { y: 1, temperature: 26 },
          ],
        },
      }).success,
    ).toBe(true);
    expect(
      mapOperationSchema.safeParse({
        ...base,
        climate: {
          temperatureRamp: [
            { y: 0.5, temperature: -12 },
            { y: 0.5, temperature: 26 },
          ],
        },
      }).success,
    ).toBe(false);
  });
});

describe('the trees of create_world (issue 382)', () => {
  /** Land in three bands from left to right: forest, wet plains, desert. */
  function banded(climate?: WorldSpec['climate']): WorldSpec {
    const base = spec(climate === undefined ? {} : { climate });
    const surface = base.referenceSurface!;
    for (let y = 8; y < SIZE - 8; y += 1)
      for (let x = 64; x < 192; x += 1) {
        const p = y * SIZE + x;
        surface.terrain[p] = x < 106 ? 1 : x < 149 ? 0 : 2;
        surface.moisture[p] = x < 149 ? 0.8 : 0.1;
      }
    return base;
  }

  function trees(input: WorldSpec): { image: BmpImage; at: (x: number, y: number) => number } {
    const result = generateWorld(input, context);
    const image = BmpImage.decode(
      result.files.find(({ relativePath }) => relativePath === 'map/trees.bmp')!.content,
    );
    // Tree pixel at a fraction of the map.
    const at = (x: number, y: number) =>
      image.paletteIndexAt(Math.floor(x * image.width), Math.floor(y * image.height));
    return { image, at };
  }

  function band(
    at: (x: number, y: number) => number,
    x0: number,
    x1: number,
    y0: number,
    y1: number,
  ): number[] {
    const found: number[] = [];
    for (let y = y0; y < y1; y += 0.01) for (let x = x0; x < x1; x += 0.005) found.push(at(x, y));
    return found;
  }

  it('grows trees by climate: cold types in the north, tropical in the south, none on desert', () => {
    const { at } = trees(
      banded({
        temperatureRamp: [
          { y: 0, temperature: -2 },
          { y: 1, temperature: 28 },
        ],
      }),
    );
    // Forest band, x 0.26 to 0.40 of the map.
    const north = band(at, 0.27, 0.4, 0.06, 0.25).filter((index) => index > 0);
    const south = band(at, 0.27, 0.4, 0.87, 0.96).filter((index) => index > 0);
    expect(north.length).toBeGreaterThan(50);
    expect(south.length).toBeGreaterThan(50);
    // The borders between climate types are blurred, so most, not all, trees match their band.
    const share = (found: number[], types: number[]) =>
      found.filter((index) => types.includes(index)).length / found.length;
    expect(share(north, [5, 6])).toBeGreaterThan(0.9);
    expect(share(south, [28, 29])).toBeGreaterThan(0.75);
    // Desert band, x 0.6 to 0.74: bare.
    expect(band(at, 0.6, 0.74, 0.06, 0.95).every((index) => index === 0)).toBe(true);
    // Wet plains carry open woodland, thinner than the forest.
    const plains = band(at, 0.43, 0.57, 0.06, 0.95);
    const plainsShare = plains.filter((index) => index > 0).length / plains.length;
    const forest = band(at, 0.27, 0.4, 0.06, 0.95);
    const forestShare = forest.filter((index) => index > 0).length / forest.length;
    expect(plainsShare).toBeGreaterThan(0.05);
    expect(plainsShare).toBeLessThan(forestShare);
    // At least four tree types across the climates.
    const used = new Set([...forest, ...plains].filter((index) => index > 0));
    expect(used.size).toBeGreaterThanOrEqual(4);
  });
});
