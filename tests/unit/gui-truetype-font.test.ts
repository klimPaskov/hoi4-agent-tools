import { describe, expect, it } from 'vitest';
import { SymbolIndex } from '../../src/hoi4_agent_tools/core/index.js';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import { buildGuiScene } from '../../src/hoi4_agent_tools/gui/layout.js';
import { buildGuiSourceGraph, fontFileSets } from '../../src/hoi4_agent_tools/gui/source-graph.js';
import { parsePreviewScenario } from '../../src/hoi4_agent_tools/gui/scenario.js';

function scanned(displayPath: string, content: string | Buffer, loadOrder = 0): ScannedFile {
  const bytes = typeof content === 'string' ? Buffer.from(content) : content;
  return {
    displayPath,
    absolutePath: `/synthetic/${displayPath}`,
    relativePath: displayPath,
    rootKind: 'fixture',
    loadOrder,
    size: bytes.length,
    modifiedMs: 0,
    sha256: sha256Bytes(bytes),
    bytes,
  };
}

/**
 * A tiny TrueType font, built here so no font file ships with the tests: 1000 units per em,
 * ascent 800, descent -200, every printable ASCII character a square advancing 600 units.
 */
function syntheticTtf(): Buffer {
  const glyphs = 0x7e - 0x20 + 2;
  const be = (values: Array<[number, 2 | 4]>): Buffer => {
    const out = Buffer.alloc(values.reduce((sum, [, size]) => sum + size, 0));
    let offset = 0;
    for (const [value, size] of values) {
      if (size === 2) out.writeUInt16BE(value & 0xffff, offset);
      else out.writeUInt32BE(value >>> 0, offset);
      offset += size;
    }
    return out;
  };
  const square = be([
    [1, 2],
    [100, 2],
    [0, 2],
    [500, 2],
    [700, 2],
    [3, 2],
    [0, 2],
    [0x0101, 2],
    [0x0101, 2],
    [100, 2],
    [400, 2],
    [0, 2],
    [-400, 2],
    [0, 2],
    [0, 2],
    [700, 2],
    [0, 2],
  ]);
  const glyf: Buffer[] = [];
  const loca: number[] = [];
  let length = 0;
  for (let glyph = 0; glyph < glyphs; glyph += 1) {
    loca.push(length);
    if (glyph < 2) continue;
    glyf.push(square);
    length += square.length;
  }
  loca.push(length);
  const head = Buffer.concat([
    be([
      [0x00010000, 4],
      [0x00010000, 4],
      [0, 4],
      [0x5f0f3cf5, 4],
      [0, 2],
      [1000, 2],
    ]),
    Buffer.alloc(16),
    be([
      [0, 2],
      [-200, 2],
      [600, 2],
      [800, 2],
      [0, 2],
      [8, 2],
      [2, 2],
      [1, 2],
      [0, 2],
    ]),
  ]);
  const hhea = be([
    [0x00010000, 4],
    [800, 2],
    [-200, 2],
    [0, 2],
    [600, 2],
    [0, 2],
    [100, 2],
    [500, 2],
    [1, 2],
    [0, 2],
    [0, 2],
    [0, 2],
    [0, 2],
    [0, 2],
    [0, 2],
    [0, 2],
    [glyphs, 2],
  ]);
  const maxp = Buffer.concat([
    be([
      [0x00010000, 4],
      [glyphs, 2],
    ]),
    Buffer.alloc(26),
  ]);
  const hmtx = Buffer.concat(
    Array.from({ length: glyphs }, () =>
      be([
        [600, 2],
        [100, 2],
      ]),
    ),
  );
  const cmap = be([
    [0, 2],
    [1, 2],
    [3, 2],
    [10, 2],
    [12, 4],
    [12, 2],
    [0, 2],
    [28, 4],
    [0, 4],
    [1, 4],
    [0x20, 4],
    [0x7e, 4],
    [1, 4],
  ]);
  const tables: Array<[string, Buffer]> = [
    ['cmap', cmap],
    ['glyf', Buffer.concat(glyf)],
    ['head', head],
    ['hhea', hhea],
    ['hmtx', hmtx],
    ['loca', Buffer.concat(loca.map((value) => be([[value, 4]])))],
    ['maxp', maxp],
  ];
  const directory = [
    be([
      [0x00010000, 4],
      [tables.length, 2],
      [64, 2],
      [2, 2],
      [48, 2],
    ]),
  ];
  const bodies: Buffer[] = [];
  let offset = 12 + 16 * tables.length;
  for (const [tag, data] of tables) {
    const padded = Buffer.concat([data, Buffer.alloc((4 - (data.length % 4)) % 4)]);
    directory.push(
      Buffer.from(tag, 'latin1'),
      be([
        [0, 4],
        [offset, 4],
        [data.length, 4],
      ]),
    );
    bodies.push(padded);
    offset += padded.length;
  }
  return Buffer.concat([...directory, ...bodies]);
}

const window = `guiTypes = { containerWindowType = { name = "root" size = { width = 300 height = 100 }
  instantTextBoxType = { name = "body" position = { x = 0 y = 0 } font = "hoi_18mbs" text = "ABC" maxWidth = 250 maxHeight = 40 } } }`;

const fontSet = `fontfiles = {
  name = "test_sans"
  group = {
    languages = { "l_japanese" }
    files = { "gfx/fonts/test/missing.otf" }
  }
  group = {
    languages = { "l_english" "l_german" }
    files = { "gfx/fonts/test/TestSans.ttf" }
  }
}`;

describe('TrueType fonts of game 1.20.3', () => {
  it('reads the English files of each fontfiles set, a later file in load order winning', () => {
    const sets = fontFileSets([
      scanned('gfx/fonts/a.font', fontSet),
      scanned(
        'gfx/fonts/b.font',
        'fontfiles = { name = "Other" group = { languages = { "l_korean" } files = { "x.ttf" } } }',
      ),
      scanned(
        'gfx/fonts/z.font',
        'fontfiles = { name = "other" group = { files = { "y.ttf" } } }',
        1,
      ),
      scanned('gfx/fonts/sub/ignored.font', 'fontfiles = { name = "ignored" }'),
    ]);
    expect(sets.get('test_sans')).toEqual(['gfx/fonts/test/TestSans.ttf']);
    expect(sets.get('other')).toEqual(['y.ttf']);
    expect(sets.has('ignored')).toBe(false);
  });

  it('measures text with the font file its set names, at the declared size', async () => {
    const files = [
      scanned('interface/window.gui', window),
      scanned(
        'interface/core.gfx',
        `bitmapfonts = {
          truetypefont = {
            name = "hoi_18mbs"
            fontfiles = "test_sans"
            size = 20
            line_height = 24
            baseline = 18
            border_color = 0xc7000000
            outline = { blur = 0.72 spread = 4.2 }
            color = 0xffffffff
            language_override = { languages = { "l_japanese" } size = 11 }
          }
        }`,
      ),
      scanned('gfx/fonts/test_fonts.font', fontSet),
      scanned('gfx/fonts/test/TestSans.ttf', syntheticTtf()),
    ];
    const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
    const font = graph.fonts.find(({ name }) => name === 'hoi_18mbs')!;
    expect(font).toMatchObject({
      kind: 'truetypefont',
      size: 20,
      assetPaths: ['gfx/fonts/test/TestSans.ttf'],
    });
    const scene = await buildGuiScene(
      graph,
      files,
      'root',
      parsePreviewScenario({ id: 'truetype', resolution: { width: 320, height: 240 } }),
    );
    const text = scene.elements.find(({ name }) => name === 'body')?.text;
    expect(text?.metricSource).toBe('fontkit');
    expect(text?.fontSize).toBe(20);
    // Three characters of 600 units at 20 pixels per em.
    expect(text?.measuredWidth).toBeCloseTo(36, 5);
  });

  it('reports a font whose set is not defined as an approximation, not a crash', async () => {
    const files = [
      scanned('interface/window.gui', window),
      scanned(
        'interface/core.gfx',
        'bitmapfonts = { truetypefont = { name = "hoi_18mbs" fontfiles = "nowhere" size = 14 } }',
      ),
    ];
    const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
    expect(graph.fonts.find(({ name }) => name === 'hoi_18mbs')?.assetPaths).toEqual([]);
    const scene = await buildGuiScene(
      graph,
      files,
      'root',
      parsePreviewScenario({ id: 'truetype-missing', resolution: { width: 320, height: 240 } }),
    );
    expect(scene.elements.find(({ name }) => name === 'body')?.text?.metricSource).toBe(
      'approximation',
    );
  });
});
