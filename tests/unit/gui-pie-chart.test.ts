import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { SymbolIndex } from '../../src/hoi4_agent_tools/core/index.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import {
  buildGuiScene,
  buildGuiSourceGraph,
  parsePreviewScenario,
  sceneToSvg,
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

async function chart(values: Record<string, string> = {}) {
  const files = [
    scanned(
      'interface/chart.gfx',
      `spriteTypes = { pieChartType = { name = "GFX_fixture_pie" size = 10
        colors = { rgb = { 0 0.7 0 } rgb = { 1.0 1.0 0 } } } }`,
    ),
    scanned(
      'interface/chart.gui',
      `guiTypes = { containerWindowType = { name = "chart_window" size = { width = 100 height = 100 }
        iconType = { name = "chart" position = { x = 17 y = 48 } spriteType = "GFX_fixture_pie" } } }`,
    ),
  ];
  const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
  const scene = await buildGuiScene(
    graph,
    files,
    'chart_window',
    parsePreviewScenario({ id: 'pie', values }),
  );
  return { scene, element: scene.elements.find(({ name }) => name === 'chart') };
}

describe('pie charts', () => {
  it('draws an even placeholder split around the top-centre position', async () => {
    const { scene, element } = await chart();
    expect(element?.unclippedRect).toEqual({ x: 7, y: 48, width: 20, height: 20 });
    expect(element?.pieSlices).toEqual([
      { share: 0.5, colour: '#00b300ff' },
      { share: 0.5, colour: '#ffff00ff' },
    ]);
    expect(sceneToSvg(scene, 'full')).toContain('fill="#00b300ff"');
    expect(scene.diagnostics.map(({ code }) => code)).toContain('GUI_PIE_CHART_PLACEHOLDER');
  });

  it('draws the shares the scenario gives', async () => {
    const { element } = await chart({ 'chart.shares': '3,1' });
    expect(element?.pieSlices?.map(({ share }) => share)).toEqual([0.75, 0.25]);
  });
});
