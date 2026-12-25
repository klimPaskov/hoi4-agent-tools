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

const solid = (width: number, height: number) =>
  sharp({ create: { width, height, channels: 4, background: { r: 200, g: 20, b: 10, alpha: 1 } } })
    .png()
    .toBuffer();

async function fixture(): Promise<ScannedFile[]> {
  const slot = (name: string, sprite: string) =>
    `iconType = { name = "${name}" position = { x = 0 y = 0 } spriteType = "${sprite}" }`;
  return [
    scanned(
      'interface/diplomacy.gui',
      `guiTypes = { containerWindowType = { name = "countrydiplomacyview" size = { width = 600 height = 600 }
        ${slot('diplo_country_flag', 'GFX_fixture_frame')}
        ${slot('leader_portrait', 'GFX_fixture_frame')}
        ${slot('ideology_icon', 'GFX_fixture_frame')}
      } }`,
    ),
    scanned(
      'interface/diplomacy.gfx',
      `spriteTypes = {
        spriteType = { name = "GFX_fixture_frame" texturefile = "gfx/interface/frame.png" }
        spriteType = { name = "GFX_portrait_second" texturefile = "gfx/leaders/TST/second.png" }
        spriteType = { name = "GFX_ideology_democratic_group" texturefile = "gfx/interface/democratic.png" }
      }`,
    ),
    scanned('gfx/interface/frame.png', await solid(10, 10)),
    scanned('gfx/interface/democratic.png', await solid(30, 30)),
    scanned('gfx/leaders/TST/first.png', await solid(40, 50)),
    scanned('gfx/leaders/TST/second.png', await solid(156, 210)),
    scanned('gfx/flags/TST.png', await solid(82, 52)),
    scanned(
      'history/countries/TST - Test.txt',
      `set_politics = { ruling_party = democratic }
       recruit_character = TST_first
       recruit_character = TST_second`,
    ),
    scanned(
      'common/ideologies/00_ideologies.txt',
      `ideologies = { democratic = { types = { liberalism = {} } } }`,
    ),
    scanned(
      'common/characters/TST.txt',
      `characters = {
        TST_first = { portraits = { civilian = { large = "gfx/leaders/TST/first.png" } }
          country_leader = { ideology = despotism } }
        TST_second = { portraits = { civilian = { large = GFX_portrait_second } }
          country_leader = { ideology = liberalism } }
      }`,
    ),
  ];
}

async function render(country?: Record<string, string>) {
  const files = await fixture();
  const graph = buildGuiSourceGraph(files, SymbolIndex.build(files));
  return buildGuiScene(
    graph,
    files,
    'countrydiplomacyview',
    parsePreviewScenario({ id: 'slots', ...(country === undefined ? {} : { country }) }),
  );
}

const size = (scene: Awaited<ReturnType<typeof render>>, name: string) => {
  const sprite = scene.elements.find((element) => element.name === name)?.sprite;
  return [sprite?.width, sprite?.height];
};

describe('country-bound slots', () => {
  it('shows the flag, ruling leader and ideology of the scenario country', async () => {
    const scene = await render({ tag: 'TST' });
    expect(size(scene, 'diplo_country_flag')).toEqual([82, 52]);
    expect(size(scene, 'leader_portrait')).toEqual([156, 210]);
    expect(size(scene, 'ideology_icon')).toEqual([30, 30]);
  });

  it('keeps the source sprites without a country', async () => {
    const scene = await render();
    expect(size(scene, 'leader_portrait')).toEqual([10, 10]);
  });

  it('reports a country without a leader or flag', async () => {
    const scene = await render({ tag: 'NON' });
    expect(size(scene, 'leader_portrait')).toEqual([10, 10]);
    expect(scene.diagnostics.map(({ code }) => code)).toEqual(
      expect.arrayContaining(['GUI_COUNTRY_ASSET_MISSING', 'GUI_COUNTRY_FLAG_MISSING']),
    );
  });
});
