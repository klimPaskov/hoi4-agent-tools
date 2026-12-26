import path from 'node:path';
import sharp from 'sharp';
import { describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { SymbolIndex } from '../../src/hoi4_agent_tools/core/index.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import {
  buildGuiScene,
  buildGuiSourceGraph,
  parsePreviewScenario,
} from '../../src/hoi4_agent_tools/gui/index.js';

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

async function button(spriteType: string) {
  const files = [
    scanned(
      'interface/button.gfx',
      `spriteTypes = { ${spriteType} = { name = "GFX_fixture_arrow" texturefile = "gfx/interface/arrow.png" } }`,
    ),
    scanned(
      'interface/button.gui',
      `guiTypes = { containerWindowType = { name = "list" size = { width = 300 height = 100 }
        buttonType = { name = "expand" position = { x = 0 y = 0 } size = { x = 200 y = 30 } spriteType = "GFX_fixture_arrow" } } }`,
    ),
    scanned(
      'gfx/interface/arrow.png',
      await sharp({
        create: { width: 19, height: 19, channels: 4, background: { r: 0, g: 0, b: 0, alpha: 1 } },
      })
        .png()
        .toBuffer(),
    ),
  ];
  const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
  const scene = await buildGuiScene(graph, files, 'list', parsePreviewScenario({ id: 'button' }));
  return scene.elements.find(({ name }) => name === 'expand');
}

describe('plain sprite on a button', () => {
  it('is drawn at its frame size while size stays the click area', async () => {
    const element = await button('spriteType');
    expect(element?.unclippedRect).toMatchObject({ width: 200, height: 30 });
    expect(element?.spriteRect).toMatchObject({ width: 19, height: 19 });
  });

  it('leaves a cornered tile sprite at the button size', async () => {
    const element = await button('corneredTileSpriteType');
    expect(element?.spriteRect).toBeUndefined();
  });
});
