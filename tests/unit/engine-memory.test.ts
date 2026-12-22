import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { engineProvinceRaster } from '../../src/hoi4_agent_tools/map/engine-raster.js';
import { BmpImage, createBmp } from '../../src/hoi4_agent_tools/map/bmp.js';

afterEach(() => vi.unstubAllEnvs());

describe('an engine process that ends without an answer', () => {
  it.each([
    [
      'memory allocation of 11534336 bytes failed',
      'ENGINE_OUT_OF_MEMORY',
      /too little free memory/u,
    ],
    ['thread main panicked', 'ENGINE_UNAVAILABLE', /gave no answer.*panicked/u],
  ])('reports "%s" as %s', async (stderr, code, message) => {
    const root = await mkdtemp(path.join(tmpdir(), 'hoi4-engine-memory-'));
    try {
      const engine = path.join(root, 'engine.cjs');
      await writeFile(
        engine,
        `process.stderr.write(${JSON.stringify(stderr)}); process.exitCode = 3;`,
      );
      vi.stubEnv('HOI4_ENGINE', engine);
      const bitmap = BmpImage.decode(
        createBmp({
          width: 4,
          height: 2,
          bitsPerPixel: 8,
          palette: [{ r: 1, g: 2, b: 3 }],
          indexedPixels: new Uint8Array(8),
        }),
      );
      expect(() => engineProvinceRaster(bitmap, new Map(), new Map())).toThrowError(
        expect.objectContaining({ code, message: expect.stringMatching(message) }),
      );
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
