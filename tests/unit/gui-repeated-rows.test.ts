import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { SymbolIndex } from '../../src/hoi4_agent_tools/core/index.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import {
  buildGuiScene,
  buildGuiSourceGraph,
  parsePreviewScenario,
} from '../../src/hoi4_agent_tools/gui/index.js';

function scanned(relativePath: string, content: string): ScannedFile {
  const bytes = Buffer.from(content, 'utf8');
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

async function slots(rows: Record<string, string | number>[]) {
  const files = [
    scanned(
      'interface/banners.gui',
      `guiTypes = {
        containerWindowType = { name = "select" size = { width = 400 height = 200 }
          gridboxtype = { name = "banners" position = { x = 0 y = 0 } size = { width = 240 height = 100 }
            slotsize = { width = 80 height = 50 } max_slots_horizontal = 3 format = "UPPER_LEFT" } }
        containerWindowType = { name = "banner_entry" size = { width = 76 height = 48 } }
      }`,
    ),
  ];
  const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
  const scene = await buildGuiScene(
    graph,
    files,
    'select',
    parsePreviewScenario({ id: 'rows', lists: { banners: rows } }),
  );
  return scene.elements
    .filter((element) => element.name === 'banner_entry')
    .map(({ unclippedRect }) => [unclippedRect.x, unclippedRect.y]);
}

describe('repeated scenario rows', () => {
  it('fills a run-time grid with N copies of its entry, slot by slot', async () => {
    expect(await slots([{ entryContainer: 'banner_entry', repeat: 4 }])).toEqual([
      [0, 0],
      [80, 0],
      [160, 0],
      [0, 50],
    ]);
  });

  it('draws no entry for a repeat of zero', async () => {
    expect(await slots([{ entryContainer: 'banner_entry', repeat: 0 }])).toEqual([]);
  });
});
