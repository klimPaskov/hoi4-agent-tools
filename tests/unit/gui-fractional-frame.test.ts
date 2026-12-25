import path from 'node:path';
import sharp from 'sharp';
import { describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { SymbolIndex } from '../../src/hoi4_agent_tools/core/index.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import { buildGuiSourceGraph, GuiAssetCatalog } from '../../src/hoi4_agent_tools/gui/index.js';

function scanned(relativePath: string, content: Buffer | string): ScannedFile {
  const bytes = typeof content === 'string' ? Buffer.from(content, 'utf8') : content;
  return {
    absolutePath: path.join('C:/fixture', relativePath),
    displayPath: `mod:${relativePath}`,
    relativePath,
    rootKind: 'mod',
    loadOrder: 0,
    size: bytes.length,
    modifiedMs: 0,
    sha256: sha256Bytes(bytes),
    bytes,
  };
}

describe('sprite strips with a fractional frame width', () => {
  it('draws each frame and states the rounding', async () => {
    const files = [
      scanned(
        'interface/wide.gfx',
        `spriteTypes = { spriteType = { name = "GFX_fixture_wide" texturefile = "gfx/interface/wide.png" noOfFrames = 2 } }`,
      ),
      scanned(
        'gfx/interface/wide.png',
        await sharp({
          create: {
            width: 175,
            height: 20,
            channels: 4,
            background: { r: 0, g: 0, b: 0, alpha: 1 },
          },
        })
          .png()
          .toBuffer(),
      ),
    ];
    const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
    const catalog = new GuiAssetCatalog(graph, files);
    for (const frame of [0, 1]) {
      const drawn = await catalog.loadSpriteFrame(graph.sprites[0]!, frame);
      expect(drawn).toMatchObject({ supported: true, width: 87, height: 20 });
      expect(drawn?.rounding).toContain('175/2');
    }
  });
});
