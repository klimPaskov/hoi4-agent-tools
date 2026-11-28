/**
 * Relief parity fixtures (packet T4): runs the TypeScript terrain synthesis (`synthesizeTerrain`,
 * the relief of `create_world`) on project-owned geographies and writes, per case, the resolved
 * geography and the SHA-256 of every output raster to
 * `engine/crates/map/tests/fixtures/relief-parity/<case>.json`. The Rust test
 * `engine/crates/map/tests/relief_parity.rs` runs the Rust port on the same input and must
 * reproduce every hash. Run it again whenever the TypeScript relief changes:
 *
 *   npx tsx scripts/relief-parity.ts
 */
import { createHash } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { resolveGeography } from '../src/hoi4_agent_tools/map/geography/resolve.js';
import { rasterizeGeographyKind } from '../src/hoi4_agent_tools/map/relief/land.js';
import { synthesizeTerrain } from '../src/hoi4_agent_tools/map/relief/terrain-synthesis.js';
import type { GeographyModelInput } from '../src/hoi4_agent_tools/schemas/geography.js';
import { reliefGeography } from '../tests/helpers/relief-fixture.js';

interface ParityCase {
  name: string;
  model: GeographyModelInput;
  width: number;
  height: number;
  seed: number;
  relief?: { scale?: 'vanilla' | 'low' | 'dramatic'; detail?: number };
  rivers?: { density?: number; count?: number };
}

/** A small invented island with a ridge, a volcano and a lake, in a sea. */
function islandModel(): GeographyModelInput {
  return {
    version: 1,
    seas: [
      {
        id: 'sea',
        polygons: [
          [
            [0, 0],
            [1, 0],
            [1, 1],
            [0, 1],
          ],
        ],
      },
    ],
    lands: [
      {
        id: 'isle',
        kind: 'island',
        elevationBase: 0.2,
        coastDetail: 0.5,
        polygons: [
          [
            [0.3, 0.25],
            [0.62, 0.2],
            [0.74, 0.5],
            [0.6, 0.8],
            [0.32, 0.74],
            [0.24, 0.5],
          ],
        ],
      },
    ],
    ranges: [
      {
        id: 'spine',
        path: [
          [0.36, 0.4],
          [0.5, 0.5],
          [0.62, 0.42],
        ],
        peak: 0.6,
        halfWidth: 0.03,
      },
    ],
    volcanoes: [{ id: 'cone', at: [0.45, 0.65], peak: 0.7 }],
    lakes: [
      {
        id: 'tarn',
        polygons: [
          [
            [0.52, 0.6],
            [0.56, 0.6],
            [0.56, 0.66],
            [0.52, 0.66],
          ],
        ],
      },
    ],
  } as unknown as GeographyModelInput;
}

const cases: ParityCase[] = [
  { name: 'island', model: islandModel(), width: 512, height: 256, seed: 11 },
  {
    name: 'relief-world',
    model: reliefGeography(),
    width: 2048,
    height: 1024,
    seed: 5,
    relief: { scale: 'vanilla', detail: 0.6 },
    rivers: { density: 0.015 },
  },
];

function sha(data: ArrayBufferView): string {
  return createHash('sha256')
    .update(new Uint8Array(data.buffer, data.byteOffset, data.byteLength))
    .digest('hex');
}

function plain(value: unknown): unknown {
  return JSON.parse(
    JSON.stringify(value, (_key, item: unknown) =>
      ArrayBuffer.isView(item) && !(item instanceof DataView)
        ? Array.from(item as unknown as ArrayLike<number>)
        : item instanceof Map
          ? undefined
          : item,
    ),
  );
}

const directory = path.resolve('engine', 'crates', 'map', 'tests', 'fixtures', 'relief-parity');
await mkdir(directory, { recursive: true });
for (const parity of cases) {
  const frame = { width: parity.width, height: parity.height };
  const resolution = resolveGeography(parity.model, {
    frame,
    hasReference: false,
    operationId: parity.name,
  });
  if (!resolution.valid)
    throw new Error(
      `${parity.name}: ${resolution.diagnostics.map(({ message }) => message).join('; ')}`,
    );
  const geography = resolution.geography;
  const kind = rasterizeGeographyKind(geography, {
    width: parity.width,
    height: parity.height,
    seed: parity.seed,
  });
  const terrain = synthesizeTerrain({
    geography,
    width: parity.width,
    height: parity.height,
    seed: parity.seed,
    kind,
    relief: parity.relief,
    rivers: parity.rivers,
  });
  const fixture = {
    name: parity.name,
    width: parity.width,
    height: parity.height,
    seed: parity.seed,
    relief: parity.relief ?? null,
    rivers: parity.rivers ?? null,
    geography: plain(geography),
    hashes: {
      kind: sha(kind),
      heights: sha(terrain.heights),
      normals: sha(terrain.normals),
      riverBitmap: sha(terrain.riverBitmap),
      riverOrder: sha(terrain.riverOrder),
      elevation: sha(terrain.elevation),
      snow: sha(terrain.snow),
      paintedSnow: sha(terrain.paintedSnow),
      barrierStrength: sha(terrain.fields.barrier.strength),
      barrierSources: sha(terrain.fields.barrier.sources),
      valley: sha(terrain.fields.valley.data),
      crestDistance: sha(terrain.fields.crestDistance.data),
      mountain: sha(terrain.fields.mountain.data),
    },
    riverCount: terrain.rivers.length,
    notes: terrain.notes.map(({ code }) => code),
  };
  await writeFile(path.join(directory, `${parity.name}.json`), `${JSON.stringify(fixture)}\n`);
  console.log(`${parity.name}: ${terrain.rivers.length} rivers, ${terrain.notes.length} notes`);
}
