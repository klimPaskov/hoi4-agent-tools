import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { SymbolIndex } from '../../src/hoi4_agent_tools/core/index.js';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import { GuiAssetCatalog } from '../../src/hoi4_agent_tools/gui/assets.js';
import { buildGuiSourceGraph } from '../../src/hoi4_agent_tools/gui/source-graph.js';

/**
 * The font cases the Rust focus preview passes too (`engine/fixtures/fonts/catalog-cases.json`,
 * `engine/crates/preview/tests/font_catalog.rs`): both font forms, languages, overrides and mods
 * that override either form resolve to the same entries and measure to the same widths.
 */

const fixtures = path.resolve(import.meta.dirname, '..', '..', 'engine', 'fixtures', 'fonts');

interface FontCase {
  name: string;
  layers: Array<{ name: string; files: Record<string, string> }>;
  expect: Array<{ font: string; language: string; resolved: Record<string, unknown> | null }>;
  measure?: Array<{ font: string; language: string; text: string; width: number }>;
  missing?: Array<{ font: string; language: string; text: string; missing: string[] }>;
}

const cases = (
  JSON.parse(readFileSync(path.join(fixtures, 'catalog-cases.json'), 'utf8')) as {
    cases: FontCase[];
  }
).cases;

function files(fontCase: FontCase): ScannedFile[] {
  return fontCase.layers.flatMap((layer, loadOrder) =>
    Object.entries(layer.files).map(([relativePath, content]): ScannedFile => {
      const bytes = content.startsWith('@')
        ? readFileSync(path.join(fixtures, content.slice(1)))
        : Buffer.from(content, 'utf8');
      return {
        absolutePath: `/synthetic/${layer.name}/${relativePath}`,
        displayPath: `${layer.name}:${relativePath}`,
        relativePath,
        rootKind: loadOrder === 0 ? 'game' : 'mod',
        loadOrder,
        size: bytes.length,
        modifiedMs: 0,
        sha256: sha256Bytes(bytes),
        bytes,
      };
    }),
  );
}

/** Effects the window renderer does not draw are not part of its catalog. */
const rendererFields = new Set([
  'kind',
  'files',
  'fontfiles',
  'size',
  'lineHeight',
  'baseline',
  'colour',
  'borderColour',
  'textColours',
  'antialias',
]);

describe('shared font cases', () => {
  it('has the cases', () => {
    expect(cases.length).toBeGreaterThanOrEqual(4);
  });

  for (const fontCase of cases) {
    it(fontCase.name, () => {
      const scanned = files(fontCase);
      const graph = buildGuiSourceGraph(scanned, SymbolIndex.build(scanned));
      const catalogs = new Map<string, GuiAssetCatalog>();
      const catalog = (language: string): GuiAssetCatalog => {
        let found = catalogs.get(language);
        if (found === undefined) {
          found = new GuiAssetCatalog(graph, scanned, undefined, language);
          catalogs.set(language, found);
        }
        return found;
      };
      for (const expected of fontCase.expect) {
        const got = catalog(expected.language).normalizedFont(expected.font);
        if (expected.resolved === null) {
          expect(got, `${expected.font} ${expected.language}`).toBeUndefined();
          continue;
        }
        const wanted = Object.fromEntries(
          Object.entries(expected.resolved).filter(([key]) => rendererFields.has(key)),
        );
        expect(got, `${expected.font} ${expected.language}`).toEqual(wanted);
      }
      for (const measure of fontCase.measure ?? []) {
        const current = catalog(measure.language);
        const size = current.normalizedFont(measure.font)?.size ?? 16;
        const measured = current.measureText(measure.font, measure.text, size);
        expect(measured.source).toBe('fontkit');
        expect(Math.abs(measured.width - measure.width), measure.text).toBeLessThanOrEqual(1);
      }
      for (const missing of fontCase.missing ?? []) {
        const current = catalog(missing.language);
        const size = current.normalizedFont(missing.font)?.size ?? 16;
        const measured = current.measureText(missing.font, missing.text, size);
        expect(
          measured.missingGlyphs.map((codePoint) => String.fromCodePoint(codePoint)),
          `${missing.text} ${missing.language}`,
        ).toEqual(missing.missing);
      }
    });
  }

  it('scales the declared line height and baseline with the element font size', async () => {
    const fontCase = cases[0]!;
    const scanned = files(fontCase);
    const graph = buildGuiSourceGraph(scanned, SymbolIndex.build(scanned));
    const catalog = new GuiAssetCatalog(graph, scanned, undefined, 'l_japanese');
    // l_japanese: size 22, line height 28, baseline 21.
    expect(catalog.measureText('fixture_title', 'A', 22).lineHeight).toBeCloseTo(28, 5);
    expect(catalog.measureText('fixture_title', 'A', 44).lineHeight).toBeCloseTo(56, 5);
    const shaped = await catalog.shapeText('fixture_title', '一A', 22);
    expect(shaped.source).toBe('fontkit-path');
    expect(shaped.baseline).toBeCloseTo(21, 5);
    // 一 from the CJK file, then A from the Latin fallback file.
    expect(shaped.glyphs).toHaveLength(2);
    expect(shaped.glyphs[1]!.x).toBeCloseTo(22, 5);
    expect(shaped.missingGlyphs).toEqual([]);
    expect(catalog.resolvedFontMetrics('fixture_title')).toMatchObject({
      source: 'fontkit',
      nativeSize: 22,
      nativeLineHeight: 28,
      nativeBaseline: 21,
    });
  });
});
