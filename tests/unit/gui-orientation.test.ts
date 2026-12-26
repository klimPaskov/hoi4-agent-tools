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

async function child(orientation: string, width: number, height: number) {
  const files = [
    scanned(
      'interface/slot.gui',
      `guiTypes = {
        containerWindowType = { name = "list" size = { width = 300 height = 300 }
          gridboxtype = { name = "slots" position = { x = 0 y = 0 } size = { width = 200 height = 200 }
            slotsize = { width = 102 height = 46 } max_slots_horizontal = 1 } }
        containerWindowType = { name = "entry" size = { width = ${width} height = ${height} }
          containerWindowType = { name = "icon" position = { x = 1 y = 10 } size = { width = 20 height = 20 } orientation = ${orientation} } }
      }`,
    ),
  ];
  const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
  const scene = await buildGuiScene(
    graph,
    files,
    'list',
    parsePreviewScenario({ id: 'slots', lists: { slots: [{ entryContainer: 'entry' }] } }),
  );
  const rect = scene.elements.find(({ name }) => name === 'icon')?.unclippedRect;
  return [rect?.x, rect?.y];
}

describe('orientation names the engine does not know', () => {
  it.each([
    [76, 53],
    [120, 80],
  ])('places CENTER_LOWER from the upper left of a %i x %i entry', async (width, height) => {
    expect(await child('CENTER_LOWER', width, height)).toEqual([1, 10]);
  });

  it('still anchors center_down to the bottom centre', async () => {
    expect(await child('center_down', 76, 53)).toEqual([39, 63]);
  });
});
