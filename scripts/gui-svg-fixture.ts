/**
 * Writes the synthetic scene and the SVG the TypeScript renderer produces for it, for the Rust
 * `hoi4-gui` parity test (`engine/crates/gui/tests/svg_parity.rs`). Run from the repository
 * root: `npx tsx scripts/gui-svg-fixture.ts engine/crates/gui/tests/fixtures`.
 *
 * Only variants that draw no tool-font text are written (the tool font is injected into the Rust
 * renderer), so the scene has no clickable elements and every text line has bitmap or outline
 * glyphs.
 */
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { canonicalJson } from '../src/hoi4_agent_tools/core/canonical.js';
import { parsePreviewScenario } from '../src/hoi4_agent_tools/gui/scenario.js';
import { renderGuiScene, sceneToSvg } from '../src/hoi4_agent_tools/gui/renderer.js';
import type {
  GuiScene,
  GuiSceneElement,
  GuiTextureFrame,
} from '../src/hoi4_agent_tools/gui/types.js';
import { emptyFidelityReport } from '../src/hoi4_agent_tools/gui/types.js';

const PIXEL =
  'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
const OTHER =
  'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

function frame(name: string, uri: string | undefined, supported = true): GuiTextureFrame {
  return {
    spriteName: name,
    texturePath: `gfx/${name}.dds`,
    frame: 0,
    frameCount: 1,
    width: 8,
    height: 8,
    ...(uri === undefined ? {} : { dataUri: uri }),
    format: 'DXT5',
    supported,
    ...(supported ? {} : { reason: 'missing texture' }),
  };
}

let order = 0;
type Extra = { [Key in keyof GuiSceneElement]?: GuiSceneElement[Key] | undefined };

function element(id: string, rect: GuiSceneElement['rect'], extra: Extra): GuiSceneElement {
  order += 1;
  const made: Extra = {
    id,
    sourceId: `src_${id}`,
    name: id,
    elementType: 'iconType',
    depth: 0,
    zIndex: order,
    visible: true,
    clickable: false,
    clickThrough: false,
    rect,
    unclippedRect: rect,
    clipped: false,
    scale: 1,
    state: 'normal',
    sourcePath: 'mod:interface/fixture.gui',
    unsupportedAttributes: [],
    ...extra,
  };
  return made as GuiSceneElement;
}

const bitmapLine = {
  source: 'bmfont-atlas' as const,
  sourceHash: 'a'.repeat(64),
  width: 40,
  baseline: 10,
  baselineModelled: true,
  glyphs: [
    {
      kind: 'bitmap' as const,
      key: 'font:65',
      dataUri: PIXEL,
      borderDataUri: OTHER,
      x: 0,
      y: 0,
      width: 8,
      height: 12,
    },
    { kind: 'bitmap' as const, key: 'font:66', dataUri: OTHER, x: 9, y: 0, width: 8, height: 12 },
  ],
  missingGlyphs: [],
};

const outlineLine = {
  source: 'fontkit-path' as const,
  sourceHash: 'b'.repeat(64),
  width: 30,
  baseline: 12,
  baselineModelled: true,
  glyphs: [
    {
      kind: 'outline' as const,
      key: 'outline:1',
      path: 'M0 0L10 0L10 10Z',
      x: 0,
      y: 0,
      scale: 0.01,
    },
  ],
  missingGlyphs: [],
};

function text(overrides: Record<string, unknown>) {
  return {
    text: 'AB',
    lines: ['AB'],
    lineWidths: [40],
    lineHeight: 14,
    fontSize: 12,
    measuredWidth: 40,
    measuredHeight: 14,
    metricSource: 'bmfont' as const,
    horizontalAlignment: 'left' as const,
    verticalAlignment: 'top' as const,
    glyphLines: [bitmapLine],
    overflowX: false,
    overflowY: false,
    fixedSize: false,
    unresolvedTokens: [],
    ...overrides,
  } as GuiSceneElement['text'];
}

const elements: GuiSceneElement[] = [
  element(
    'window',
    { x: 100, y: 80, width: 300, height: 200 },
    {
      elementType: 'windowType',
      sprite: frame('frame', PIXEL),
      spriteRenderMode: 'cornered-tile',
      spriteBorderSize: { width: 2, height: 2 },
      spriteTilingCenter: true,
    },
  ),
  element('plain', { x: 110, y: 90, width: 40, height: 30 }, { sprite: frame('plain', OTHER) }),
  element(
    'missing',
    { x: 160, y: 90, width: 20, height: 20 },
    {
      sprite: frame('gone', undefined, false),
    },
  ),
  element(
    'bar',
    { x: 110, y: 130, width: 120, height: 12 },
    {
      sprite: frame('bar', PIXEL),
      secondarySprite: frame('bar_back', OTHER),
      spriteRenderMode: 'progressbar',
      progressRatio: 0.4,
      progressHorizontal: true,
      progressShader: {
        sourcePath: 'game:gfx/fx/progress.shader',
        sourceHash: 'c'.repeat(64),
        effect: 'Texture',
        entryPoint: 'main',
        composition: 'threshold',
        textureFiltering: { magnification: 'nearest', minification: 'linear' },
      },
    },
  ),
  element(
    'bar_colour',
    { x: 110, y: 150, width: 120, height: 12 },
    {
      spriteRenderMode: 'progressbar',
      progressRatio: 0.75,
      progressHorizontal: false,
      progressColours: { first: '#5ecf8d', second: '#223344' },
    },
  ),
  element(
    'shield',
    { x: 240, y: 90, width: 32, height: 32 },
    {
      sprite: frame('flag', PIXEL),
      secondarySprite: frame('mask', OTHER),
      spriteRenderMode: 'masked-shield',
    },
  ),
  element(
    'shaded',
    { x: 280, y: 90, width: 16, height: 16 },
    {
      sprite: frame('shaded', PIXEL),
      spriteShader: {
        sourcePath: 'game:gfx/fx/button.shader',
        sourceHash: 'd'.repeat(64),
        effect: 'Over',
        entryPoint: 'main',
        textureFiltering: { magnification: 'linear', minification: 'nearest' },
        colourMatrix: [1.1, 0, 0, 0, 0.0000000004, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0],
      },
    },
  ),
  element('plain_progress', { x: 300, y: 110, width: 50, height: 6 }, { progressRatio: 0.5 }),
  element(
    'label',
    { x: 110, y: 170, width: 100, height: 20 },
    {
      elementType: 'instantTextBoxType',
      text: text({ colour: '#ffcc00ff', borderColour: '#000000ff' }),
    },
  ),
  element(
    'label_plain',
    { x: 110, y: 192, width: 100, height: 20 },
    {
      elementType: 'instantTextBoxType',
      text: text({}),
    },
  ),
  element(
    'label_centered',
    { x: 110, y: 214, width: 120, height: 20 },
    {
      elementType: 'instantTextBoxType',
      text: text({
        horizontalAlignment: 'center',
        verticalAlignment: 'center',
        lineWidths: [60],
        fixedSize: true,
        inlineIcons: [
          {
            token: '£gold',
            spriteName: 'gold',
            lineIndex: 0,
            offsetX: 42,
            width: 12,
            height: 12,
            sprite: frame('gold', PIXEL),
          },
          { token: '£lost', spriteName: 'lost', lineIndex: 0, offsetX: 56, width: 12, height: 12 },
        ],
      }),
    },
  ),
  element(
    'label_runs',
    { x: 110, y: 236, width: 120, height: 20 },
    {
      elementType: 'instantTextBoxType',
      text: text({
        colourRuns: [
          [
            { text: 'A', colour: '#ff0000ff', offsetX: 0, width: 8 },
            { text: 'B', colour: '#00ff00', offsetX: 9, width: 8 },
          ],
        ],
      }),
    },
  ),
  element(
    'label_outline',
    { x: 240, y: 170, width: 100, height: 20 },
    {
      elementType: 'instantTextBoxType',
      text: text({
        metricSource: 'fontkit',
        lineWidths: [45],
        glyphLines: [outlineLine],
        colour: '#112233',
        colourRuns: [[{ text: 'AB', colour: '#abcdef', offsetX: 0, width: 30 }]],
      }),
    },
  ),
  element(
    'clipped',
    { x: 250, y: 200, width: 100, height: 50 },
    {
      sprite: frame('clip', OTHER),
      clipRect: { x: 250, y: 200, width: 60, height: 30 },
      clipped: true,
      visibilityReason: 'outside_clip',
    },
  ),
  element(
    'hidden',
    { x: 0, y: 0, width: 10, height: 10 },
    {
      visible: false,
      sprite: frame('hidden', PIXEL),
    },
  ),
];

const tooltipText = element(
  'tooltip_text',
  { x: 20, y: 20, width: 60, height: 14 },
  {
    elementType: 'instantTextBoxType',
    text: text({ colour: '#ffffffff' }),
  },
);
const scene: GuiScene = {
  windowName: 'fixture_window',
  scenario: parsePreviewScenario({ id: 'normal' }),
  resolution: { width: 640, height: 360 },
  elements,
  tooltipPreview: {
    targetId: 'plain',
    localisationKey: 'TIP',
    placement: 'caller-declared',
    element: element(
      'tooltip_bg',
      { x: 16, y: 16, width: 70, height: 22 },
      {
        sprite: frame('tip', PIXEL),
      },
    ),
    textElement: tooltipText,
  },
  bounds: { x: 100, y: 80, width: 300, height: 200 },
  fidelity: {
    ...emptyFidelityReport(),
    modelled: [{ field: 'position', detail: 'native', elementId: 'window' }],
    unresolved: [{ field: 'a<b', detail: 'x & "y"' }],
  },
  diagnostics: [],
  sourceRevision: 'f'.repeat(64),
};

const transparent: GuiScene = {
  ...scene,
  scenario: parsePreviewScenario({ id: 'clear', background: 'transparent' }),
};

const directory = process.argv[2];
if (directory === undefined) throw new Error('usage: gui-svg-fixture.ts <output directory>');
mkdirSync(directory, { recursive: true });
const write = (name: string, content: string): void =>
  writeFileSync(join(directory, name), content, { encoding: 'utf8' });
write('scene.json', `${canonicalJson(scene)}\n`);
write('scene-transparent.json', `${canonicalJson(transparent)}\n`);
for (const variant of ['full', 'cropped', 'source-map'] as const)
  write(`scene.${variant}.svg`, sceneToSvg(scene, variant));
write('scene-transparent.full.svg', sceneToSvg(transparent, 'full'));
const rendered = await renderGuiScene(scene, ['full', 'cropped', 'source-map']);
write('scene.layout.json', rendered.layoutJson);
write('scene.scenario.json', rendered.scenarioJson);
writeFileSync(join(directory, 'scene.full.png'), rendered.images[0]!.png);
writeFileSync(join(directory, 'scene.cropped.png'), rendered.images[1]!.png);
writeFileSync(join(directory, 'scene.source-map.png'), rendered.images[2]!.png);
console.log(`wrote the gui svg fixture to ${directory}`);
