import { describe, expect, it } from 'vitest';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import { parseCountryColors, parseTerrainTextures } from '../../src/hoi4_agent_tools/map/look.js';

function file(relativePath: string, text: string, loadOrder = 0, shadowedBy?: string): ScannedFile {
  const bytes = Buffer.from(text, 'utf8');
  return {
    absolutePath: `/invented/${relativePath}`,
    displayPath: relativePath,
    relativePath,
    rootKind: 'game',
    loadOrder,
    size: bytes.length,
    modifiedMs: 0,
    sha256: '0'.repeat(64),
    bytes,
    ...(shadowedBy === undefined ? {} : { shadowedBy }),
  } as ScannedFile;
}

describe('look inputs', () => {
  it('maps terrain.bmp palette indices to atlas textures and lets later files win', () => {
    const base = file(
      'common/terrain/00_terrain.txt',
      `categories = { }
terrain = {
  meadow = { type = plains color = { 3 } texture = 7 } # comment
  rock = { texture = 2 color = { 5 } }
}`,
    );
    const mod = file(
      'common/terrain/10_terrain.txt',
      'terrain = { meadow = { color = { 3 } texture = 9 } }',
      1,
    );
    const shadowed = file(
      'common/terrain/05_terrain.txt',
      'terrain = { x = { color = { 8 } texture = 1 } }',
      0,
      'mod',
    );
    const table = new Map(parseTerrainTextures([base, mod, shadowed]));
    expect(table.get(3)).toBe(9);
    expect(table.get(5)).toBe(2);
    expect(table.has(8)).toBe(false);
  });

  it('reads rgb, hsv and unit-range country colours', () => {
    const colors = parseCountryColors([
      file(
        'common/countries/colors.txt',
        `AAA = { color = rgb { 10 20 30 } color_ui = rgb { 1 2 3 } }
BBB = { color = HSV { 0.0 1.0 1.0 } }
CCC = { color = { 0.5 0.0 1.0 } }`,
      ),
    ]);
    expect(colors.get('AAA')).toEqual([10, 20, 30]);
    expect(colors.get('BBB')).toEqual([255, 0, 0]);
    expect(colors.get('CCC')).toEqual([128, 0, 255]);
  });
});
