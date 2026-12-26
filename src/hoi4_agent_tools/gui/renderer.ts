import sharp from '../core/lazy-native.js';
import { compareCodeUnits, canonicalJson, sha256Bytes } from '../core/canonical.js';
import { comparePngImages } from '../core/image-diff.js';
import {
  assertRenderDimensions,
  RenderBudget,
  RENDER_MAX_DIMENSION,
  RENDER_MAX_PIXELS,
} from '../core/render-budget.js';
import { ServiceError } from '../core/result.js';
import { DeterministicSvgTextRenderer } from '../core/svg-text.js';
import { GUI_SCENE_MAX_ELEMENTS } from './limits.js';
import type {
  GuiComparisonResult,
  GuiRect,
  GuiRenderedImage,
  GuiRenderResult,
  GuiRenderVariant,
  GuiScene,
  GuiSceneElement,
  GuiTextGlyphLine,
  GuiTextureFrame,
} from './types.js';

const defaultVariants: readonly GuiRenderVariant[] = [
  'full',
  'cropped',
  'annotated',
  'click-regions',
  'source-map',
];

function escapeXml(value: string): string {
  return value
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&apos;');
}

function finite(value: number): number {
  return Number.isFinite(value) ? Math.round(value * 1000) / 1000 : 0;
}

function rectAttributes(rect: GuiRect): string {
  return `x="${finite(rect.x)}" y="${finite(rect.y)}" width="${finite(rect.width)}" height="${finite(rect.height)}"`;
}

function colourFor(value: string): string {
  const digest = sha256Bytes(value);
  return `#${digest.slice(0, 6)}`;
}

function outlineDefinitionId(key: string): string {
  return `gui-font-outline-${sha256Bytes(key).slice(0, 20)}`;
}

function bitmapDefinitionId(key: string, layer: 'face' | 'border' = 'face'): string {
  return `gui-font-bitmap-${layer === 'face' ? '' : 'border-'}${sha256Bytes(key).slice(0, 20)}`;
}

/**
 * The textures of one SVG. Each texture's bytes are written once, as a unit-square symbol in
 * `<defs>`, and every draw is a `<use>` that stretches it over its rectangle. Writing the bytes
 * at every use made one nine-slice texture shared by many elements fill the artifact ceiling.
 */
class TextureDefinitions {
  private readonly ids = new Map<string, string>();

  private id(dataUri: string): string {
    let id = this.ids.get(dataUri);
    if (id === undefined) {
      id = `gui-texture-${sha256Bytes(dataUri).slice(0, 20)}`;
      this.ids.set(dataUri, id);
    }
    return id;
  }

  /** The texture stretched over `rect`, like `<image preserveAspectRatio="none">`. */
  use(dataUri: string, rect: GuiRect, attributes = ''): string {
    return `<use${attributes} href="#${this.id(dataUri)}" ${rectAttributes(rect)}/>`;
  }

  definitions(): string {
    return [...this.ids.entries()]
      .sort(([, left], [, right]) => compareCodeUnits(left, right))
      .map(
        ([dataUri, id]) =>
          `<symbol id="${id}" viewBox="0 0 1 1" preserveAspectRatio="none"><image width="1" height="1" href="${dataUri}" preserveAspectRatio="none"/></symbol>`,
      )
      .join('');
  }
}

function sceneGlyphDefinitions(scene: GuiScene): string {
  const outlines = new Map<string, string>();
  const bitmaps = new Map<
    string,
    { dataUri: string; borderDataUri?: string; width: number; height: number }
  >();
  for (const element of [
    ...scene.elements,
    ...(scene.tooltipPreview === undefined ? [] : [scene.tooltipPreview.textElement]),
  ]) {
    for (const line of element.text?.glyphLines ?? []) {
      for (const glyph of line.glyphs) {
        if (glyph.kind === 'outline') outlines.set(glyph.key, glyph.path);
        else
          bitmaps.set(glyph.key, {
            dataUri: glyph.dataUri,
            ...(glyph.borderDataUri === undefined ? {} : { borderDataUri: glyph.borderDataUri }),
            width: glyph.width,
            height: glyph.height,
          });
      }
    }
  }
  return [
    ...[...outlines.entries()]
      .sort(([left], [right]) => compareCodeUnits(left, right))
      .map(([key, glyphPath]) => `<path id="${outlineDefinitionId(key)}" d="${glyphPath}"/>`),
    ...[...bitmaps.entries()]
      .sort(([left], [right]) => compareCodeUnits(left, right))
      .map(
        ([key, glyph]) =>
          `<image id="${bitmapDefinitionId(key)}" width="${finite(glyph.width)}" height="${finite(glyph.height)}" href="${glyph.dataUri}" preserveAspectRatio="none" image-rendering="optimizeSpeed" style="image-rendering:pixelated"/>${glyph.borderDataUri === undefined ? '' : `<image id="${bitmapDefinitionId(key, 'border')}" width="${finite(glyph.width)}" height="${finite(glyph.height)}" href="${glyph.borderDataUri}" preserveAspectRatio="none" image-rendering="optimizeSpeed" style="image-rendering:pixelated"/>`}`,
      ),
  ].join('');
}

function bitmapTintMarkup(id: string, colour: string, glyphs: string, rect: GuiRect): string {
  const match = /^#([0-9a-f]{6})([0-9a-f]{2})?$/iu.exec(colour);
  const rgb = match?.[1] ?? 'ffffff';
  const alpha = match?.[2] ?? 'ff';
  const opacity = finite(Number.parseInt(alpha, 16) / 255);
  return `<defs><mask id="${id}" maskUnits="userSpaceOnUse" maskContentUnits="userSpaceOnUse" ${rectAttributes(rect)} style="mask-type:alpha"><g>${glyphs}</g></mask></defs><rect ${rectAttributes(rect)} fill="#${rgb}"${opacity >= 1 ? '' : ` fill-opacity="${opacity}"`} mask="url(#${id})"/>`;
}

function actualGlyphMarkup(
  glyphLine: GuiTextGlyphLine,
  originX: number,
  baseline: number,
  horizontalScale: number,
  bitmapLayer: 'face' | 'border' = 'face',
): string {
  if (glyphLine.source === 'fontkit-path')
    return glyphLine.glyphs
      .filter((glyph) => glyph.kind === 'outline')
      .map(
        (glyph) =>
          `<use href="#${outlineDefinitionId(glyph.key)}" transform="translate(${finite(originX + glyph.x * horizontalScale)} ${finite(baseline + glyph.y)}) scale(${finite(glyph.scale * horizontalScale)} ${finite(-glyph.scale)})"/>`,
      )
      .join('');
  if (glyphLine.source === 'bmfont-atlas')
    return glyphLine.glyphs
      .filter((glyph) => glyph.kind === 'bitmap')
      .filter((glyph) => bitmapLayer === 'face' || glyph.borderDataUri !== undefined)
      .map((glyph) => {
        const nativePixelGrid = Math.abs(horizontalScale - 1) < 0.000_001;
        const x = originX + glyph.x * horizontalScale;
        const y = baseline + glyph.y - glyphLine.baseline;
        return `<use href="#${bitmapDefinitionId(glyph.key, bitmapLayer)}" transform="translate(${finite(nativePixelGrid ? Math.round(x) : x)} ${finite(nativePixelGrid ? Math.round(y) : y)}) scale(${finite(horizontalScale)} 1)" image-rendering="optimizeSpeed" style="image-rendering:pixelated"/>`;
      })
      .join('');
  return '';
}

function renderText(
  element: GuiSceneElement,
  toolText: DeterministicSvgTextRenderer,
  textures: TextureDefinitions,
): string {
  const text = element.text;
  if (text === undefined || text.lines.length === 0) return '';
  const rect = element.unclippedRect;
  const totalHeight = text.lines.length * text.lineHeight;
  const firstTop =
    text.verticalAlignment === 'center'
      ? rect.y + (rect.height - totalHeight) / 2
      : text.verticalAlignment === 'bottom'
        ? rect.y + rect.height - totalHeight
        : rect.y;
  const lines = text.lines.map((line, index) => {
    const width = text.lineWidths[index] ?? 0;
    const originX =
      text.horizontalAlignment === 'center'
        ? rect.x + (rect.width - width) / 2
        : text.horizontalAlignment === 'right'
          ? rect.x + rect.width - width
          : rect.x;
    const glyphLine = text.glyphLines[index];
    const lineTop = firstTop + index * text.lineHeight;
    const baseline =
      lineTop +
      (glyphLine === undefined || glyphLine.source === 'deterministic-fallback'
        ? text.lineHeight * 0.8
        : glyphLine.baseline);
    const horizontalScale =
      glyphLine !== undefined && glyphLine.width > 0 && width > 0 ? width / glyphLine.width : 1;
    const inlineIconMarkup = (text.inlineIcons ?? [])
      .filter((icon) => icon.lineIndex === index)
      .map((icon) => {
        const iconRect = {
          x: originX + icon.offsetX * horizontalScale,
          y: lineTop + (text.lineHeight - icon.height) / 2,
          width: icon.width * horizontalScale,
          height: icon.height,
        };
        if (icon.sprite?.supported === true && icon.sprite.dataUri !== undefined)
          return textures.use(
            icon.sprite.dataUri,
            containedRect(iconRect, icon.sprite.width, icon.sprite.height),
            ` data-inline-icon="${escapeXml(icon.token)}"`,
          );
        return `<g data-inline-icon-missing="${escapeXml(icon.token)}"><rect ${rectAttributes(iconRect)} fill="#331f3f" stroke="#ff42d0" stroke-width="1"/><path d="M ${finite(iconRect.x)} ${finite(iconRect.y)} L ${finite(iconRect.x + iconRect.width)} ${finite(iconRect.y + iconRect.height)} M ${finite(iconRect.x + iconRect.width)} ${finite(iconRect.y)} L ${finite(iconRect.x)} ${finite(iconRect.y + iconRect.height)}" stroke="#ff42d0"/></g>`;
      })
      .join('');
    const colourRuns = text.colourRuns?.[index] ?? [];
    if (
      colourRuns.length > 0 &&
      glyphLine !== undefined &&
      glyphLine.source !== 'deterministic-fallback'
    ) {
      const definitions: string[] = [];
      const renderedRuns = colourRuns.map((run, runIndex) => {
        const key = `${element.id}:${index}:${runIndex}:${run.colour}`;
        const clipId = `gui-font-run-clip-${sha256Bytes(key).slice(0, 20)}`;
        const runX = originX + run.offsetX * horizontalScale;
        definitions.push(
          `<clipPath id="${clipId}"><rect x="${finite(runX - 0.25)}" y="${finite(lineTop - text.lineHeight)}" width="${finite(run.width * horizontalScale + 0.5)}" height="${finite(text.lineHeight * 3)}"/></clipPath>`,
        );
        const glyphs = actualGlyphMarkup(glyphLine, originX, baseline, horizontalScale);
        if (glyphLine.source === 'bmfont-atlas') {
          const faceFilterId = `gui-font-face-${sha256Bytes(key).slice(0, 20)}`;
          const borderFilterId = `gui-font-border-${sha256Bytes(key).slice(0, 20)}`;
          const runRect = {
            x: runX - 0.25,
            y: lineTop - text.lineHeight,
            width: run.width * horizontalScale + 0.5,
            height: text.lineHeight * 3,
          };
          const borderGlyphs = actualGlyphMarkup(
            glyphLine,
            originX,
            baseline,
            horizontalScale,
            'border',
          );
          const border =
            borderGlyphs.length === 0
              ? ''
              : bitmapTintMarkup(
                  borderFilterId,
                  text.borderColour ?? '#000000ff',
                  borderGlyphs,
                  runRect,
                );
          return `<g clip-path="url(#${clipId})" data-font-colour="${run.colour}">${border}${bitmapTintMarkup(faceFilterId, run.colour, glyphs, runRect)}</g>`;
        }
        return `<g clip-path="url(#${clipId})" fill="${run.colour}" stroke="${text.borderColour ?? '#12151a'}" data-font-colour="${run.colour}">${glyphs}</g>`;
      });
      return `<g data-hoi4-colour-runs="true" data-font-sha256="${glyphLine.sourceHash}"><defs>${definitions.join('')}</defs>${renderedRuns.join('')}${inlineIconMarkup}</g>`;
    }
    if (colourRuns.length > 0) {
      return `<g data-hoi4-colour-runs="true">${colourRuns
        .map((run) =>
          toolText.render(run.text, {
            x: originX + run.offsetX * horizontalScale,
            y: baseline,
            fontSize: text.fontSize,
            fill: run.colour,
            stroke: text.borderColour ?? '#12151a',
            strokeWidth: 0.6,
            ...(run.width > 0 ? { targetWidth: run.width * horizontalScale } : {}),
          }),
        )
        .join('')}${inlineIconMarkup}</g>`;
    }
    if (glyphLine?.source === 'fontkit-path') {
      return `<g data-font-sha256="${glyphLine.sourceHash}" fill="${text.colour ?? '#f5f2e8'}" stroke="${text.borderColour ?? '#12151a'}" data-font-colour="${text.colour ?? '#f5f2e8'}">${actualGlyphMarkup(glyphLine, originX, baseline, horizontalScale)}${inlineIconMarkup}</g>`;
    }
    if (glyphLine?.source === 'bmfont-atlas') {
      const glyphs = actualGlyphMarkup(glyphLine, originX, baseline, horizontalScale);
      const borderGlyphs = actualGlyphMarkup(
        glyphLine,
        originX,
        baseline,
        horizontalScale,
        'border',
      );
      if (text.colour === undefined && borderGlyphs.length === 0)
        return `<g data-font-sha256="${glyphLine.sourceHash}">${glyphs}${inlineIconMarkup}</g>`;
      const colour = text.colour ?? '#ffffffff';
      const faceFilterId = `gui-font-face-${sha256Bytes(`${element.id}:${index}:${colour}`).slice(0, 20)}`;
      const borderFilterId = `gui-font-border-${sha256Bytes(`${element.id}:${index}:${text.borderColour ?? '#000000ff'}`).slice(0, 20)}`;
      const lineRect = { x: originX, y: lineTop, width, height: text.lineHeight };
      const border =
        borderGlyphs.length === 0
          ? ''
          : bitmapTintMarkup(
              borderFilterId,
              text.borderColour ?? '#000000ff',
              borderGlyphs,
              lineRect,
            );
      return `<g data-font-sha256="${glyphLine.sourceHash}" data-font-colour="${colour}">${border}${bitmapTintMarkup(faceFilterId, colour, glyphs, lineRect)}${inlineIconMarkup}</g>`;
    }
    const visibleLine = line.replace(/[\uE000-\uF8FF]/gu, ' ');
    return `<g>${toolText.render(visibleLine, {
      x: originX,
      y: baseline,
      fontSize: text.fontSize,
      fill: text.colour ?? '#f5f2e8',
      stroke: text.borderColour ?? '#12151a',
      strokeWidth: 0.6,
      ...(width > 0 ? { targetWidth: width } : {}),
    })}${inlineIconMarkup}</g>`;
  });
  const textClipId = `gui-text-clip-${sha256Bytes(element.id).slice(0, 20)}`;
  const clipDefinition = text.fixedSize
    ? `<defs><clipPath id="${textClipId}"><rect ${rectAttributes(rect)}/></clipPath></defs>`
    : '';
  const clip = text.fixedSize ? ` clip-path="url(#${textClipId})"` : '';
  return `${clipDefinition}<g data-source-id="${escapeXml(element.sourceId)}" fill="#f5f2e8" stroke="#12151a" stroke-width="0.6" paint-order="stroke"${clip}>${lines.join('')}</g>`;
}

/** `rect` shrunk to the texture's aspect ratio and centred, like `xMidYMid meet`. */
function containedRect(rect: GuiRect, width: number, height: number): GuiRect {
  if (!(width > 0) || !(height > 0) || rect.width <= 0 || rect.height <= 0) return rect;
  const scale = Math.min(rect.width / width, rect.height / height);
  return {
    x: rect.x + (rect.width - width * scale) / 2,
    y: rect.y + (rect.height - height * scale) / 2,
    width: width * scale,
    height: height * scale,
  };
}

function renderSpriteImage(
  sprite: NonNullable<GuiSceneElement['sprite']>,
  rect: GuiRect,
  textures: TextureDefinitions,
): string {
  if (!sprite.supported || sprite.dataUri === undefined) return '';
  return textures.use(sprite.dataUri, rect);
}

function renderSpriteSlice(
  sprite: NonNullable<GuiSceneElement['sprite']>,
  source: GuiRect,
  destination: GuiRect,
  textures: TextureDefinitions,
): string {
  if (
    !sprite.supported ||
    sprite.dataUri === undefined ||
    source.width <= 0 ||
    source.height <= 0 ||
    destination.width <= 0 ||
    destination.height <= 0
  )
    return '';
  return `<svg ${rectAttributes(destination)} viewBox="${finite(source.x)} ${finite(source.y)} ${finite(source.width)} ${finite(source.height)}" preserveAspectRatio="none" overflow="hidden">${textures.use(sprite.dataUri, { x: 0, y: 0, width: sprite.width, height: sprite.height })}</svg>`;
}

function renderTiledSpriteSlice(
  element: GuiSceneElement,
  sprite: NonNullable<GuiSceneElement['sprite']>,
  source: GuiRect,
  destination: GuiRect,
  textures: TextureDefinitions,
): string {
  if (
    !sprite.supported ||
    sprite.dataUri === undefined ||
    source.width <= 0 ||
    source.height <= 0 ||
    destination.width <= 0 ||
    destination.height <= 0
  )
    return '';
  const tileWidth = Math.max(1, source.width * element.scale);
  const tileHeight = Math.max(1, source.height * element.scale);
  const id = `gui-tile-${sha256Bytes(`${element.id}:${source.x}:${source.y}:${source.width}:${source.height}`).slice(0, 20)}`;
  return `<defs><pattern id="${id}" patternUnits="userSpaceOnUse" x="${finite(destination.x)}" y="${finite(destination.y)}" width="${finite(tileWidth)}" height="${finite(tileHeight)}"><svg width="${finite(tileWidth)}" height="${finite(tileHeight)}" viewBox="${finite(source.x)} ${finite(source.y)} ${finite(source.width)} ${finite(source.height)}" preserveAspectRatio="none" overflow="hidden">${textures.use(sprite.dataUri, { x: 0, y: 0, width: sprite.width, height: sprite.height })}</svg></pattern></defs><rect ${rectAttributes(destination)} fill="url(#${id})"/>`;
}

function renderCorneredTile(element: GuiSceneElement, textures: TextureDefinitions): string {
  const sprite = element.sprite;
  const rect = element.unclippedRect;
  const border = element.spriteBorderSize;
  if (
    sprite?.supported !== true ||
    sprite.dataUri === undefined ||
    border === undefined ||
    border.width < 0 ||
    border.height < 0
  )
    return sprite === undefined ? '' : renderSpriteImage(sprite, rect, textures);
  const sourceBorderX = Math.min(border.width, sprite.width / 2);
  const sourceBorderY = Math.min(border.height, sprite.height / 2);
  const destinationBorderX = Math.min(sourceBorderX * element.scale, rect.width / 2);
  const destinationBorderY = Math.min(sourceBorderY * element.scale, rect.height / 2);
  const sourceWidths = [sourceBorderX, sprite.width - sourceBorderX * 2, sourceBorderX];
  const sourceHeights = [sourceBorderY, sprite.height - sourceBorderY * 2, sourceBorderY];
  const destinationWidths = [
    destinationBorderX,
    rect.width - destinationBorderX * 2,
    destinationBorderX,
  ];
  const destinationHeights = [
    destinationBorderY,
    rect.height - destinationBorderY * 2,
    destinationBorderY,
  ];
  const sourceXs = [0, sourceBorderX, sprite.width - sourceBorderX];
  const sourceYs = [0, sourceBorderY, sprite.height - sourceBorderY];
  const destinationXs = [
    rect.x,
    rect.x + destinationBorderX,
    rect.x + rect.width - destinationBorderX,
  ];
  const destinationYs = [
    rect.y,
    rect.y + destinationBorderY,
    rect.y + rect.height - destinationBorderY,
  ];
  const parts: string[] = [];
  for (let row = 0; row < 3; row += 1) {
    for (let column = 0; column < 3; column += 1) {
      const source = {
        x: sourceXs[column] ?? 0,
        y: sourceYs[row] ?? 0,
        width: sourceWidths[column] ?? 0,
        height: sourceHeights[row] ?? 0,
      };
      const destination = {
        x: destinationXs[column] ?? rect.x,
        y: destinationYs[row] ?? rect.y,
        width: destinationWidths[column] ?? 0,
        height: destinationHeights[row] ?? 0,
      };
      parts.push(
        row === 1 && column === 1 && element.spriteTilingCenter === true
          ? renderTiledSpriteSlice(element, sprite, source, destination, textures)
          : renderSpriteSlice(sprite, source, destination, textures),
      );
    }
  }
  return parts.join('');
}

function renderProgressbar(element: GuiSceneElement, textures: TextureDefinitions): string {
  const rect = element.unclippedRect;
  const sprite = element.sprite;
  const secondary = element.secondarySprite;
  const ratio = Math.max(0, Math.min(1, element.progressRatio ?? 1));
  const horizontal = element.progressHorizontal !== false;
  const filled = horizontal
    ? { x: rect.x, y: rect.y, width: rect.width * ratio, height: rect.height }
    : {
        x: rect.x,
        y: rect.y + rect.height * (1 - ratio),
        width: rect.width,
        height: rect.height * ratio,
      };
  const remainder = horizontal
    ? { x: rect.x + filled.width, y: rect.y, width: rect.width - filled.width, height: rect.height }
    : { x: rect.x, y: rect.y, width: rect.width, height: rect.height - filled.height };
  // A threshold shader selects a texture once per pixel. Painting the filled region
  // over a complete secondary layer would incorrectly blend both sources at partial alpha.
  const layer = (
    texture: GuiTextureFrame | undefined,
    region: GuiRect,
    colour: string | undefined,
  ) => {
    if (region.width <= 0 || region.height <= 0) return '';
    if (colour !== undefined)
      return `<rect ${rectAttributes(region)} fill="${escapeXml(colour)}"/>`;
    if (
      texture?.supported !== true ||
      texture.dataUri === undefined ||
      rect.width <= 0 ||
      rect.height <= 0
    )
      return '';
    const source = {
      x: ((region.x - rect.x) / rect.width) * texture.width,
      y: ((region.y - rect.y) / rect.height) * texture.height,
      width: (region.width / rect.width) * texture.width,
      height: (region.height / rect.height) * texture.height,
    };
    return renderSpriteSlice(texture, source, region, textures);
  };
  const content = `${layer(secondary, remainder, element.progressColours?.second)}${layer(sprite, filled, element.progressColours?.first)}`;
  const filtering = element.progressShader?.textureFiltering;
  if (filtering === undefined) return content;
  const shrinking = [sprite, secondary].some(
    (texture) =>
      texture !== undefined && (rect.width < texture.width || rect.height < texture.height),
  );
  const mode = filtering[shrinking ? 'minification' : 'magnification'];
  return `<g image-rendering="${mode === 'nearest' ? 'optimizeSpeed' : 'optimizeQuality'}">${content}</g>`;
}

function renderMaskedShield(element: GuiSceneElement, textures: TextureDefinitions): string {
  const rect = element.unclippedRect;
  const sprite = element.sprite;
  const mask = element.secondarySprite;
  if (sprite?.supported !== true || sprite.dataUri === undefined) return '';
  if (mask?.supported !== true || mask.dataUri === undefined)
    return renderSpriteImage(sprite, rect, textures);
  const id = `gui-mask-${sha256Bytes(element.id).slice(0, 20)}`;
  // Alpha, not luminance: the game's masked shader keeps only the mask's alpha.
  return `<defs><mask id="${id}" maskUnits="userSpaceOnUse" style="mask-type:alpha" ${rectAttributes(rect)}>${textures.use(mask.dataUri, rect)}</mask></defs>${textures.use(sprite.dataUri, rect, ` mask="url(#${id})"`)}`;
}

function renderPieChart(element: GuiSceneElement): string {
  const rect = element.unclippedRect;
  const radius = rect.width / 2;
  const centreX = rect.x + radius;
  const centreY = rect.y + radius;
  const point = (turn: number): string =>
    `${finite(centreX + radius * Math.sin(turn * 2 * Math.PI))} ${finite(centreY - radius * Math.cos(turn * 2 * Math.PI))}`;
  let start = 0;
  return (element.pieSlices ?? [])
    .map(({ share, colour }) => {
      const from = start;
      start += share;
      if (share <= 0) return '';
      // An arc from a point to itself draws nothing, so a whole chart is a circle.
      if (share >= 0.999999)
        return `<circle cx="${finite(centreX)}" cy="${finite(centreY)}" r="${finite(radius)}" fill="${colour}"/>`;
      return `<path d="M ${finite(centreX)} ${finite(centreY)} L ${point(from)} A ${finite(radius)} ${finite(radius)} 0 ${share > 0.5 ? 1 : 0} 1 ${point(start)} Z" fill="${colour}"/>`;
    })
    .join('');
}

function renderElementSprite(element: GuiSceneElement, textures: TextureDefinitions): string {
  if (element.sprite?.supported !== true || element.sprite.dataUri === undefined) return '';
  if (element.spriteRenderMode === 'cornered-tile') return renderCorneredTile(element, textures);
  if (element.spriteRenderMode === 'progressbar') return renderProgressbar(element, textures);
  if (element.spriteRenderMode === 'masked-shield') return renderMaskedShield(element, textures);
  return renderSpriteImage(element.sprite, element.spriteRect ?? element.unclippedRect, textures);
}

function renderBaseElement(
  element: GuiSceneElement,
  clipId: string | undefined,
  toolText: DeterministicSvgTextRenderer,
  textures: TextureDefinitions,
): string {
  if (!element.visible) return '';
  const rect = element.unclippedRect;
  const clip = clipId === undefined ? '' : ` clip-path="url(#${clipId})"`;
  const content: string[] = [];
  if (element.spriteRenderMode === 'piechart') {
    content.push(renderPieChart(element));
  } else if (element.spriteRenderMode === 'progressbar' && element.progressColours !== undefined) {
    content.push(renderProgressbar(element, textures));
  } else if (element.sprite?.supported === true && element.sprite.dataUri !== undefined) {
    const sprite = renderElementSprite(element, textures);
    if (element.spriteShader === undefined) content.push(sprite);
    else {
      const id = `gui-shader-${sha256Bytes(element.id).slice(0, 20)}`;
      const matrix = element.spriteShader.colourMatrix
        .map((coefficient) => Number(coefficient.toFixed(9)))
        .join(' ');
      const drawn = element.spriteRect ?? rect;
      const shrinking = drawn.width < element.sprite.width || drawn.height < element.sprite.height;
      const sampling =
        element.spriteShader.textureFiltering[shrinking ? 'minification' : 'magnification'];
      content.push(
        `<defs><filter id="${id}" filterUnits="userSpaceOnUse" ${rectAttributes(drawn)} color-interpolation-filters="sRGB"><feColorMatrix type="matrix" values="${matrix}"/></filter></defs><g filter="url(#${id})" image-rendering="${sampling === 'nearest' ? 'optimizeSpeed' : 'optimizeQuality'}">${sprite}</g>`,
      );
    }
  } else if (element.sprite !== undefined) {
    content.push(
      `<rect ${rectAttributes(rect)} fill="#331f3f" stroke="#ff42d0" stroke-width="1"/><path d="M ${finite(rect.x)} ${finite(rect.y)} L ${finite(rect.x + rect.width)} ${finite(rect.y + rect.height)} M ${finite(rect.x + rect.width)} ${finite(rect.y)} L ${finite(rect.x)} ${finite(rect.y + rect.height)}" stroke="#ff42d0"/>`,
    );
  }
  if (element.progressRatio !== undefined && element.spriteRenderMode !== 'progressbar') {
    content.push(
      `<rect x="${finite(rect.x)}" y="${finite(rect.y)}" width="${finite(rect.width * element.progressRatio)}" height="${finite(rect.height)}" fill="#5ecf8d" fill-opacity="0.65"/>`,
    );
  }
  content.push(renderText(element, toolText, textures));
  return `<g id="${escapeXml(element.id)}" data-source="${escapeXml(element.sourcePath)}" data-source-id="${escapeXml(element.sourceId)}"${clip}>${content.join('')}</g>`;
}

function renderOverlay(
  element: GuiSceneElement,
  variant: GuiRenderVariant,
  toolText: DeterministicSvgTextRenderer,
): string {
  if (!element.visible) return '';
  const rect = element.rect;
  if (rect.width <= 0 || rect.height <= 0) return '';
  if (variant === 'click-regions') {
    if (element.enablement === 'unresolved')
      return `<g><rect ${rectAttributes(rect)} fill="#ffb84d" fill-opacity="0.12" stroke="#ffb84d" stroke-width="2" stroke-dasharray="5 3"/><title>${escapeXml(`Potential click region: ${element.enablementReason ?? element.visibilityStatusReason ?? element.name}`)}</title>${toolText.render(`${element.name} (?)`, { x: rect.x + 3, y: rect.y + 13, fontSize: 11, fill: '#ffb84d' })}</g>`;
    if (!element.clickable) return '';
    return `<g><rect ${rectAttributes(rect)} fill="#00d4ff" fill-opacity="0.2" stroke="#00d4ff" stroke-width="2"/>${toolText.render(element.name, { x: rect.x + 3, y: rect.y + 13, fontSize: 11, fill: '#00d4ff' })}</g>`;
  }
  if (variant === 'source-map') {
    const colour = colourFor(element.sourcePath);
    return `<g><rect ${rectAttributes(rect)} fill="${colour}" fill-opacity="0.28" stroke="${colour}" stroke-width="1"/><title>${escapeXml(`${element.sourcePath} :: ${element.name}`)}</title></g>`;
  }
  if (variant === 'annotated') {
    const colour = element.clipped
      ? '#ff9f1c'
      : element.text?.overflowX === true || element.text?.overflowY === true
        ? '#ff4d6d'
        : '#55d6be';
    return `<g><rect ${rectAttributes(rect)} fill="none" stroke="${colour}" stroke-width="1" stroke-dasharray="4 2"/><rect x="${finite(rect.x)}" y="${finite(rect.y)}" width="${Math.max(30, finite(toolText.measure(element.name, 10) + 8))}" height="14" fill="#090d12" fill-opacity="0.82"/>${toolText.render(element.name, { x: rect.x + 3, y: rect.y + 11, fontSize: 10, fill: colour })}</g>`;
  }
  return '';
}

function renderTooltipPreview(
  scene: GuiScene,
  toolText: DeterministicSvgTextRenderer,
  textures: TextureDefinitions,
): string {
  const tooltip = scene.tooltipPreview;
  if (tooltip === undefined) return '';
  return (
    renderBaseElement(tooltip.element, undefined, toolText, textures) +
    renderBaseElement(tooltip.textElement, undefined, toolText, textures)
  );
}

function viewFor(
  scene: GuiScene,
  variant: GuiRenderVariant,
): { viewBox: GuiRect; width: number; height: number } {
  if (variant !== 'cropped' || scene.bounds.width <= 0 || scene.bounds.height <= 0) {
    return {
      viewBox: { x: 0, y: 0, width: scene.resolution.width, height: scene.resolution.height },
      width: scene.resolution.width,
      height: scene.resolution.height,
    };
  }
  const padding = 16;
  const x = Math.floor(Math.max(0, scene.bounds.x - padding));
  const y = Math.floor(Math.max(0, scene.bounds.y - padding));
  const right = Math.ceil(
    Math.min(scene.resolution.width, scene.bounds.x + scene.bounds.width + padding),
  );
  const bottom = Math.ceil(
    Math.min(scene.resolution.height, scene.bounds.y + scene.bounds.height + padding),
  );
  return {
    viewBox: { x, y, width: Math.max(1, right - x), height: Math.max(1, bottom - y) },
    width: Math.max(1, Math.ceil(right - x)),
    height: Math.max(1, Math.ceil(bottom - y)),
  };
}

function overlayToSvg(scene: GuiScene, variant: GuiRenderVariant): string {
  const toolText = new DeterministicSvgTextRenderer();
  const overlays = scene.elements
    .map((element) => renderOverlay(element, variant, toolText))
    .join('');
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${scene.resolution.width}" height="${scene.resolution.height}" viewBox="0 0 ${scene.resolution.width} ${scene.resolution.height}"><defs>${toolText.definitions()}</defs>${overlays}</svg>`;
}

/** The preview backdrop; a transparent scenario leaves uncovered pixels fully transparent. */
function backdrop(scene: GuiScene, viewBox: GuiRect): string {
  return scene.scenario.background === 'transparent'
    ? ''
    : `<rect ${rectAttributes(viewBox)} fill="#17202a"/>`;
}

export function sceneToSvg(scene: GuiScene, variant: GuiRenderVariant): string {
  const view = viewFor(scene, variant);
  assertRenderDimensions(view.width, view.height, `GUI ${variant} SVG`);
  const toolText = new DeterministicSvgTextRenderer();
  const textures = new TextureDefinitions();
  const clipDefinitions = scene.elements.flatMap((element, index) =>
    element.clipRect === undefined
      ? []
      : [`<clipPath id="clip-${index}"><rect ${rectAttributes(element.clipRect)}/></clipPath>`],
  );
  const body =
    scene.elements
      .map((element, index) =>
        renderBaseElement(
          element,
          element.clipRect === undefined ? undefined : `clip-${index}`,
          toolText,
          textures,
        ),
      )
      .join('') + renderTooltipPreview(scene, toolText, textures);
  const overlays = scene.elements
    .map((element) => renderOverlay(element, variant, toolText))
    .join('');
  const fidelity = escapeXml(canonicalJson(scene.fidelity));
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${view.width}" height="${view.height}" viewBox="${finite(view.viewBox.x)} ${finite(view.viewBox.y)} ${finite(view.viewBox.width)} ${finite(view.viewBox.height)}"><metadata data-renderer="hoi4-agent-tools" data-mode="offline">${fidelity}</metadata><defs>${clipDefinitions.join('')}${textures.definitions()}${sceneGlyphDefinitions(scene)}${toolText.definitions()}</defs>${backdrop(scene, view.viewBox)}${body}${overlays}</svg>`;
}

async function cooperativeParts<T>(
  values: readonly T[],
  render: (value: T, index: number) => string,
  signal: AbortSignal,
): Promise<string> {
  const output: string[] = [];
  for (const [index, value] of values.entries()) {
    if (index % 64 === 0) {
      signal.throwIfAborted();
      await new Promise<void>((resolve) => setImmediate(resolve));
      signal.throwIfAborted();
    }
    output.push(render(value, index));
  }
  return output.join('');
}

async function sceneToSvgCooperative(
  scene: GuiScene,
  variant: GuiRenderVariant,
  signal: AbortSignal,
): Promise<string> {
  const view = viewFor(scene, variant);
  assertRenderDimensions(view.width, view.height, `GUI ${variant} SVG`);
  const toolText = new DeterministicSvgTextRenderer();
  const textures = new TextureDefinitions();
  const clipDefinitions = await cooperativeParts(
    scene.elements,
    (element, index) =>
      element.clipRect === undefined
        ? ''
        : `<clipPath id="clip-${index}"><rect ${rectAttributes(element.clipRect)}/></clipPath>`,
    signal,
  );
  const body =
    (await cooperativeParts(
      scene.elements,
      (element, index) =>
        renderBaseElement(
          element,
          element.clipRect === undefined ? undefined : `clip-${index}`,
          toolText,
          textures,
        ),
      signal,
    )) + renderTooltipPreview(scene, toolText, textures);
  const overlays = await cooperativeParts(
    scene.elements,
    (element) => renderOverlay(element, variant, toolText),
    signal,
  );
  const fidelity = escapeXml(canonicalJson(scene.fidelity));
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${view.width}" height="${view.height}" viewBox="${finite(view.viewBox.x)} ${finite(view.viewBox.y)} ${finite(view.viewBox.width)} ${finite(view.viewBox.height)}"><metadata data-renderer="hoi4-agent-tools" data-mode="offline">${fidelity}</metadata><defs>${clipDefinitions}${textures.definitions()}${sceneGlyphDefinitions(scene)}${toolText.definitions()}</defs>${backdrop(scene, view.viewBox)}${body}${overlays}</svg>`;
}

const HIERARCHY_ROW_HEIGHT = 24;
/** The rows that fit under the picture's height ceiling. */
export const HIERARCHY_MAX_ROWS = Math.floor((RENDER_MAX_DIMENSION - 44) / HIERARCHY_ROW_HEIGHT);

export function hierarchyToSvg(scene: GuiScene): string {
  const rows = scene.elements.toSorted(
    (left, right) =>
      left.depth - right.depth || left.zIndex - right.zIndex || compareCodeUnits(left.id, right.id),
  );
  const width = 900;
  const rowHeight = HIERARCHY_ROW_HEIGHT;
  // A side picture never blocks the render: it draws the rows that fit and says how many it left.
  const drawn = rows.length > HIERARCHY_MAX_ROWS ? rows.slice(0, HIERARCHY_MAX_ROWS - 1) : rows;
  const leftOut = rows.length - drawn.length;
  const height = Math.max(64, (drawn.length + (leftOut > 0 ? 1 : 0)) * rowHeight + 44);
  const toolText = new DeterministicSvgTextRenderer();
  const content = drawn
    .map((element, index) => {
      const x = 16 + element.depth * 24;
      const y = 38 + index * rowHeight;
      const colour = element.visible ? '#55d6be' : '#73808c';
      const parentLine =
        element.depth === 0
          ? ''
          : `<line x1="${x - 16}" y1="${y - 8}" x2="${x - 4}" y2="${y - 8}" stroke="#536171"/>`;
      const name = `${element.name} `;
      const nameText = toolText.render(name, {
        x: x + 10,
        y: y - 4,
        fontSize: 12,
        fill: '#edf3f8',
      });
      const detailText = toolText.render(`${element.elementType} \u00b7 z${element.zIndex}`, {
        x: x + 10 + toolText.measure(name, 12),
        y: y - 4,
        fontSize: 12,
        fill: '#8291a2',
      });
      return `${parentLine}<circle cx="${x}" cy="${y - 8}" r="4" fill="${colour}"/>${nameText}${detailText}`;
    })
    .join('');
  const heading = toolText.render(`${scene.windowName} \u00b7 HIERARCHY`, {
    x: 16,
    y: 20,
    fontSize: 12,
    fill: '#f1c75b',
  });
  const note =
    leftOut === 0
      ? ''
      : toolText.render(`${leftOut} more elements not drawn; the layout JSON lists every one`, {
          x: 16,
          y: 34 + drawn.length * rowHeight,
          fontSize: 12,
          fill: '#f1c75b',
        });
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}"><defs>${toolText.definitions()}</defs><rect width="100%" height="100%" fill="#111820"/>${heading}${content}${note}</svg>`;
}

function sceneLayoutEvidence(scene: GuiScene): Record<string, unknown> {
  return {
    ...scene,
    ...(scene.tooltipPreview === undefined
      ? {}
      : {
          tooltipPreview: {
            targetId: scene.tooltipPreview.targetId,
            localisationKey: scene.tooltipPreview.localisationKey,
            placement: scene.tooltipPreview.placement,
            element: {
              id: scene.tooltipPreview.element.id,
              rect: scene.tooltipPreview.element.rect,
              sprite: scene.tooltipPreview.element.sprite?.spriteName,
            },
            textElement: {
              id: scene.tooltipPreview.textElement.id,
              rect: scene.tooltipPreview.textElement.rect,
              text: scene.tooltipPreview.textElement.text?.text,
              lines: scene.tooltipPreview.textElement.text?.lines,
              fontName: scene.tooltipPreview.textElement.text?.fontName,
            },
          },
        }),
    elements: scene.elements.map((element) => ({
      ...element,
      ...(element.sprite === undefined
        ? {}
        : {
            sprite: {
              spriteName: element.sprite.spriteName,
              texturePath: element.sprite.texturePath,
              frame: element.sprite.frame,
              frameCount: element.sprite.frameCount,
              width: element.sprite.width,
              height: element.sprite.height,
              format: element.sprite.format,
              supported: element.sprite.supported,
              ...(element.sprite.reason === undefined ? {} : { reason: element.sprite.reason }),
            },
          }),
      ...(element.secondarySprite === undefined
        ? {}
        : {
            secondarySprite: {
              spriteName: element.secondarySprite.spriteName,
              texturePath: element.secondarySprite.texturePath,
              frame: element.secondarySprite.frame,
              frameCount: element.secondarySprite.frameCount,
              width: element.secondarySprite.width,
              height: element.secondarySprite.height,
              format: element.secondarySprite.format,
              supported: element.secondarySprite.supported,
              ...(element.secondarySprite.reason === undefined
                ? {}
                : { reason: element.secondarySprite.reason }),
            },
          }),
      ...(element.text === undefined
        ? {}
        : {
            text: {
              ...element.text,
              glyphLines: element.text.glyphLines.map((line) => ({
                source: line.source,
                sourceHash: line.sourceHash,
                width: line.width,
                baseline: line.baseline,
                baselineModelled: line.baselineModelled,
                glyphCount: line.glyphs.length,
                missingGlyphs: line.missingGlyphs,
              })),
            },
          }),
    })),
  };
}

export async function renderGuiScene(
  scene: GuiScene,
  variants: readonly GuiRenderVariant[] = defaultVariants,
  signal?: AbortSignal,
  budget = new RenderBudget(),
): Promise<GuiRenderResult> {
  if (scene.elements.length > GUI_SCENE_MAX_ELEMENTS) {
    throw new ServiceError(
      'GUI_RENDER_ELEMENT_BUDGET_BLOCKED',
      'GUI scene exceeds the fixed render element ceiling',
      { elements: scene.elements.length, maximumElements: GUI_SCENE_MAX_ELEMENTS },
    );
  }
  const prepared: Array<{
    variant: GuiRenderVariant;
    view: ReturnType<typeof viewFor>;
    svg: string;
  }> = [];
  for (const variant of variants) {
    signal?.throwIfAborted();
    const view = viewFor(scene, variant);
    budget.reserve(view.width, view.height, `GUI ${variant} variant`);
    const svg =
      signal === undefined
        ? sceneToSvg(scene, variant)
        : await sceneToSvgCooperative(scene, variant, signal);
    prepared.push({ variant, view, svg });
  }
  const full = prepared.find(({ variant }) => variant === 'full');
  let images: GuiRenderedImage[];
  if (full === undefined) {
    images = [];
    for (const item of prepared) {
      assertRenderDimensions(item.view.width, item.view.height, `GUI ${item.variant} Sharp raster`);
      budget.reserveRasterOperation(
        `gui-variant:${sha256Bytes(item.svg)}`,
        `GUI ${item.variant} SVG rasterization`,
      );
      const png = await sharp(Buffer.from(item.svg), { limitInputPixels: RENDER_MAX_PIXELS })
        .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
        .toBuffer();
      signal?.throwIfAborted();
      images.push({
        variant: item.variant,
        svg: item.svg,
        png,
        width: item.view.width,
        height: item.view.height,
      });
    }
  } else {
    assertRenderDimensions(full.view.width, full.view.height, 'GUI full Sharp raster');
    budget.reserveRasterOperation(
      `gui-variant:${sha256Bytes(full.svg)}`,
      'GUI full SVG rasterization',
    );
    const basePng = await sharp(Buffer.from(full.svg), { limitInputPixels: RENDER_MAX_PIXELS })
      .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
      .toBuffer();
    // Derived variants are rasterized one at a time: each decodes the full-size base raster, so
    // running them together multiplies the peak native memory of one render.
    const rendered: GuiRenderedImage[] = [];
    for (const item of prepared) {
      if (item.variant === 'full') {
        rendered.push({
          variant: item.variant,
          svg: item.svg,
          png: basePng,
          width: item.view.width,
          height: item.view.height,
        });
        continue;
      }
      signal?.throwIfAborted();
      budget.reserveRasterOperation(
        `gui-derived-variant:${sha256Bytes(item.svg)}`,
        `GUI ${item.variant} derived rasterization`,
      );
      const png =
        item.variant === 'cropped'
          ? await sharp(basePng, { limitInputPixels: RENDER_MAX_PIXELS })
              .extract({
                left: item.view.viewBox.x,
                top: item.view.viewBox.y,
                width: item.view.width,
                height: item.view.height,
              })
              .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
              .toBuffer()
          : await sharp(basePng, { limitInputPixels: RENDER_MAX_PIXELS })
              .composite([{ input: Buffer.from(overlayToSvg(scene, item.variant)) }])
              .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
              .toBuffer();
      signal?.throwIfAborted();
      rendered.push({
        variant: item.variant,
        svg: item.svg,
        png,
        width: item.view.width,
        height: item.view.height,
      });
    }
    images = rendered;
  }
  return {
    scene,
    images,
    hierarchySvg: hierarchyToSvg(scene),
    layoutJson: `${canonicalJson({
      offline: true,
      renderer: 'hoi4-agent-tools',
      scene: sceneLayoutEvidence(scene),
    })}\n`,
    scenarioJson: `${canonicalJson({ offline: true, scenario: scene.scenario })}\n`,
    diagnostics: scene.diagnostics,
    fidelity: scene.fidelity,
  };
}

export async function compareGuiImages(
  leftPng: Buffer,
  rightPng: Buffer,
  budget = new RenderBudget(),
  signal?: AbortSignal,
): Promise<GuiComparisonResult> {
  return comparePngImages(leftPng, rightPng, 8, signal, budget);
}

export interface GalleryItem {
  label: string;
  png: Buffer;
  width: number;
  height: number;
}

export function galleryDimensions(items: readonly GalleryItem[]): {
  width: number;
  height: number;
} {
  const cellWidth = 420;
  const cellHeight = 280;
  const columns = Math.min(3, Math.max(1, items.length));
  const rows = Math.max(1, Math.ceil(items.length / columns));
  return { width: columns * cellWidth, height: 46 + rows * cellHeight };
}

export function renderGallerySvg(title: string, items: readonly GalleryItem[]): string {
  const cellWidth = 420;
  const cellHeight = 280;
  const { width, height } = galleryDimensions(items);
  assertRenderDimensions(width, height, 'GUI gallery SVG');
  const toolText = new DeterministicSvgTextRenderer();
  const columns = Math.min(3, Math.max(1, items.length));
  const content = items
    .map((item, index) => {
      const column = index % columns;
      const row = Math.floor(index / columns);
      const x = column * cellWidth + 10;
      const y = 46 + row * cellHeight;
      const availableWidth = cellWidth - 20;
      const availableHeight = cellHeight - 34;
      const scale = Math.min(availableWidth / item.width, availableHeight / item.height);
      return `<g>${toolText.render(item.label, { x, y: y + 14, fontSize: 12, fill: '#f1c75b' })}<image x="${x}" y="${y + 22}" width="${finite(item.width * scale)}" height="${finite(item.height * scale)}" href="data:image/png;base64,${item.png.toString('base64')}"/></g>`;
    })
    .join('');
  const heading = toolText.render(title, {
    x: 12,
    y: 24,
    fontSize: 15,
    fill: '#f5f2e8',
  });
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}"><defs>${toolText.definitions()}</defs><rect width="100%" height="100%" fill="#101720"/>${heading}${content}</svg>`;
}
