import { compareCodeUnits, hashCanonical } from '../core/canonical.js';
import type { Diagnostic } from '../core/diagnostics.js';
import { assertRenderDimensions } from '../core/render-budget.js';
import { sortDiagnostics } from '../core/diagnostics.js';
import { ServiceError } from '../core/result.js';
import type { ScannedFile } from '../core/scanner.js';
import { nativeWindowState, resolveNativeCountryState, scenarioDate } from './native-state.js';
import { countryLeaderPortrait, countrySlots, ideologyIconSpriteName } from './country-slots.js';
import { GuiAssetCatalog } from './assets.js';
import {
  GUI_GRAPH_MAX_EDGES,
  GUI_GRAPH_MAX_ELEMENTS,
  GUI_GRAPH_MAX_NODES,
  GUI_SCENE_MAX_DEPTH,
  GUI_SCENE_MAX_ELEMENTS,
  GUI_SCENE_MAX_TEXT_CHARACTERS,
  GUI_SCENE_MAX_TEXT_LAYOUT_OPERATIONS,
  GUI_SCENE_MAX_WORK,
  GUI_TEXT_MAX_CHARACTERS,
  GUI_TEXT_MAX_MISSING_GLYPH_SAMPLES,
} from './limits.js';
import { guiElementAttributeFidelity, guiTextLooksLikeLocalisationKey } from './source-graph.js';
import type {
  FidelityCategory,
  FidelityItem,
  FidelityReport,
  GuiElementDefinition,
  GuiPreviewScenario,
  GuiPreviewState,
  GuiPropertyValue,
  GuiRect,
  GuiScene,
  GuiSceneElement,
  GuiSourceGraph,
  GuiSpriteDefinition,
  GuiTextColourRun,
  GuiTextGlyphLine,
  GuiTextInlineIcon,
  GuiTextLayout,
  ScriptedGuiDynamicListDefinition,
} from './types.js';
import { emptyFidelityReport, fidelityCategories } from './types.js';
import { ClausewitzEvaluationDefinitions } from '../core/clausewitz-evaluation.js';
import { evaluateGuiCondition, guiConditionScenario } from './scenario-conditions.js';
import { parseClausewitz, type SourceDocument } from '../core/source/index.js';

const clickableTypes = /(?:button|checkbox|editbox|scrollbar|progressbar)/iu;
const numericDynamicPlaceholder = '[X]';
const textDynamicPlaceholder = '[dynamic_loc]';

function property(
  attributes: Record<string, GuiPropertyValue>,
  ...names: string[]
): GuiPropertyValue | undefined {
  const lowered = new Set(names.map((name) => name.toLowerCase()));
  const entry = Object.entries(attributes).find(([name]) => lowered.has(name.toLowerCase()));
  return entry?.[1];
}

function objectProperty(
  value: GuiPropertyValue | undefined,
): Record<string, GuiPropertyValue> | undefined {
  return typeof value === 'object' && !Array.isArray(value) ? value : undefined;
}

function scalarString(value: GuiPropertyValue | undefined): string | undefined {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return undefined;
}

const defaultTextColour = '#f5f2e8';
// Native text-box default, independently visible in installed inlays without maxWidth.
const nativeTextBoxWidth = 200;
const hoi4TextColours: Readonly<Record<string, string>> = {
  C: '#23ceff',
  L: '#c3b091',
  W: '#ffffff',
  B: '#0000ff',
  G: '#009f03',
  R: '#ff3232',
  b: '#000000',
  g: '#b0b0b0',
  Y: '#ffbd00',
  H: '#ffbd00',
  T: '#ffffff',
  O: '#ff7019',
  '0': '#cb00cb',
  '1': '#8078d3',
  '2': '#5170f3',
  '3': '#518fdc',
  '4': '#5abee7',
  '5': '#3fb5c2',
  '6': '#77ccba',
  '7': '#99d199',
  '8': '#d1d175',
  '9': '#d1a675',
};

interface VisibleHoiText {
  text: string;
  colours: Array<string | undefined>;
  hasColourMarkup: boolean;
  inlineIcons: Array<{ marker: string; token: string }>;
}

const inlineIconMarkerStart = 0xe000;
const inlineIconMarkerEnd = 0xf8ff;

function visibleHoiText(
  value: string,
  fontTextColours: Readonly<Record<string, string>> = {},
): VisibleHoiText {
  const characters: string[] = [];
  const colours: Array<string | undefined> = [];
  const inlineIcons: Array<{ marker: string; token: string }> = [];
  let colour: string | undefined;
  let hasColourMarkup = false;
  for (let index = 0; index < value.length; index += 1) {
    const character = value[index] ?? '';
    const next = value[index + 1];
    if (character === '\u00a7' && next !== undefined && /^[A-Za-z0-9!]$/u.test(next)) {
      hasColourMarkup = true;
      colour = next === '!' ? undefined : (fontTextColours[next] ?? hoi4TextColours[next]);
      index += 1;
      continue;
    }
    if (character === '\u00a3') {
      let cursor = index + 1;
      while (cursor < value.length && !/[\s\u00a3]/u.test(value[cursor] ?? '')) cursor += 1;
      const token = value.slice(index + 1, cursor);
      const markerCodePoint = inlineIconMarkerStart + inlineIcons.length;
      if (token.length === 0 || markerCodePoint > inlineIconMarkerEnd) {
        characters.push('\u25c6');
        colours.push(colour);
      } else {
        const marker = String.fromCodePoint(markerCodePoint);
        inlineIcons.push({ marker, token });
        characters.push(marker);
        colours.push(colour);
      }
      index = cursor - 1;
      continue;
    }
    if (character === '\\' && next === 'n') {
      characters.push('\n');
      colours.push(colour);
      index += 1;
      continue;
    }
    characters.push(character);
    colours.push(colour);
  }
  return { text: characters.join(''), colours, hasColourMarkup, inlineIcons };
}

function scalarNumber(value: GuiPropertyValue | undefined, reference: number): number | undefined {
  if (typeof value === 'number') return value;
  if (typeof value !== 'string') return undefined;
  if (/%%?$/u.test(value)) {
    const percent = Number(value.replace(/%%?$/u, ''));
    return Number.isFinite(percent) ? (reference * percent) / 100 : undefined;
  }
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : undefined;
}

function scaledNumber(
  value: GuiPropertyValue | undefined,
  reference: number,
  scale: number,
): number | undefined {
  const resolved = scalarNumber(value, reference);
  if (resolved === undefined) return undefined;
  return typeof value === 'string' && /%%?$/u.test(value) ? resolved : resolved * scale;
}

function scalarBoolean(value: GuiPropertyValue | undefined): boolean | undefined {
  if (typeof value === 'boolean') return value;
  if (value === 'yes' || value === 'true' || value === 1) return true;
  if (value === 'no' || value === 'false' || value === 0) return false;
  return undefined;
}

function rectIntersection(left: GuiRect, right: GuiRect): GuiRect | undefined {
  const x = Math.max(left.x, right.x);
  const y = Math.max(left.y, right.y);
  const edgeX = Math.min(left.x + left.width, right.x + right.width);
  const edgeY = Math.min(left.y + left.height, right.y + right.height);
  return edgeX <= x || edgeY <= y ? undefined : { x, y, width: edgeX - x, height: edgeY - y };
}

function equalRect(left: GuiRect, right: GuiRect): boolean {
  return (
    left.x === right.x &&
    left.y === right.y &&
    left.width === right.width &&
    left.height === right.height
  );
}

function unionRects(rectangles: readonly GuiRect[]): GuiRect {
  if (rectangles.length === 0) return { x: 0, y: 0, width: 0, height: 0 };
  const minX = Math.min(...rectangles.map(({ x }) => x));
  const minY = Math.min(...rectangles.map(({ y }) => y));
  const maxX = Math.max(...rectangles.map(({ x, width }) => x + width));
  const maxY = Math.max(...rectangles.map(({ y, height }) => y + height));
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

/** What each report already holds, so a scene with thousands of notes does not search them all. */
const reportedFidelity = new WeakMap<FidelityReport, Set<string>>();

function addFidelity(
  report: FidelityReport,
  category: FidelityCategory,
  field: string,
  detail: string,
  element?: GuiElementDefinition,
): void {
  const item: FidelityItem = {
    field,
    detail,
    ...(element === undefined ? {} : { elementId: element.id, sourcePath: element.sourcePath }),
  };
  let reported = reportedFidelity.get(report);
  if (reported === undefined) reportedFidelity.set(report, (reported = new Set()));
  const key = JSON.stringify([category, field, detail, element?.id]);
  if (reported.has(key)) return;
  reported.add(key);
  report[category].push(item);
}

/**
 * The parsed script files of one render, by the asset catalog its scenes share. A render builds a
 * scene for every state, resolution and scenario, and each one evaluates the same scripted GUIs.
 * The shared parse cache can be full of a large mod's other files, and then every scene parsed the
 * file again for every scripted GUI in it. The documents go when the render's catalog does.
 */
const renderDocuments = new WeakMap<GuiAssetCatalog, Map<ScannedFile, SourceDocument>>();

function renderDocument(catalog: GuiAssetCatalog, file: ScannedFile): SourceDocument {
  let documents = renderDocuments.get(catalog);
  if (documents === undefined)
    renderDocuments.set(catalog, (documents = new Map<ScannedFile, SourceDocument>()));
  let document = documents.get(file);
  if (document === undefined)
    documents.set(file, (document = parseClausewitz(file.bytes, file.displayPath)));
  return document;
}

function diagnostic(
  code: string,
  severity: Diagnostic['severity'],
  message: string,
  element?: GuiElementDefinition,
): Diagnostic {
  return {
    code,
    severity,
    category: 'rendering',
    message,
    ...(element?.location === undefined ? {} : { location: element.location }),
  };
}

function assertTextLength(text: string, phase: string): void {
  if (text.length <= GUI_TEXT_MAX_CHARACTERS) return;
  throw new ServiceError(
    'GUI_TEXT_BUDGET_BLOCKED',
    `${phase} exceeds the fixed character ceiling`,
    {
      phase,
      characters: text.length,
      maximumCharacters: GUI_TEXT_MAX_CHARACTERS,
    },
  );
}

function replaceTextBounded(
  input: string,
  pattern: RegExp,
  replacement: (match: RegExpMatchArray) => string,
  phase: string,
): string {
  assertTextLength(input, phase);
  const parts: string[] = [];
  let cursor = 0;
  let outputLength = 0;
  for (const match of input.matchAll(pattern)) {
    const start = match.index;
    const prefix = input.slice(cursor, start);
    const value = replacement(match);
    const requested = outputLength + prefix.length + value.length;
    if (requested > GUI_TEXT_MAX_CHARACTERS) {
      throw new ServiceError(
        'GUI_TEXT_BUDGET_BLOCKED',
        `${phase} exceeds the fixed character ceiling`,
        { phase, characters: requested, maximumCharacters: GUI_TEXT_MAX_CHARACTERS },
      );
    }
    parts.push(prefix, value);
    outputLength = requested;
    cursor = start + match[0].length;
  }
  const suffix = input.slice(cursor);
  if (outputLength + suffix.length > GUI_TEXT_MAX_CHARACTERS) {
    throw new ServiceError(
      'GUI_TEXT_BUDGET_BLOCKED',
      `${phase} exceeds the fixed character ceiling`,
      {
        phase,
        characters: outputLength + suffix.length,
        maximumCharacters: GUI_TEXT_MAX_CHARACTERS,
      },
    );
  }
  parts.push(suffix);
  return parts.join('');
}

function resolveTokenText(
  value: string,
  scenario: GuiPreviewScenario,
  localisation: ReadonlyMap<string, string>,
  rowValues?: Readonly<Record<string, string | number | boolean>>,
): { text: string; unresolved: string[]; missingLocalisation: boolean } {
  const unresolved: string[] = [];
  let missingLocalisation = false;
  const localised = scenario.localisation[value] ?? localisation.get(value);
  let text = localised ?? value;
  assertTextLength(text, 'GUI resolved localisation');
  if (localised === undefined && guiTextLooksLikeLocalisationKey(value)) missingLocalisation = true;
  const expandTokens = (input: string, stack: ReadonlySet<string>, depth: number): string =>
    replaceTextBounded(
      input,
      /\$([A-Za-z0-9_.-]+)\$/gu,
      (match) => {
        const key = match[1] ?? '';
        const replacement =
          scenario.localisation[key] ??
          localisation.get(key) ??
          rowValues?.[key] ??
          scenario.values[key] ??
          scenario.variables[key];
        if (replacement === undefined || stack.has(key) || depth >= 16) {
          unresolved.push(match[0]);
          return match[0];
        }
        return expandTokens(String(replacement), new Set([...stack, key]), depth + 1);
      },
      'GUI localisation substitution',
    );
  text = expandTokens(text, new Set([value]), 0);
  text = replaceTextBounded(
    text,
    /\[\?([^\]|]+)(?:\|[^\]]+)?\]/gu,
    (match) => {
      const key = match[1] ?? '';
      const shortKey = key.slice(key.lastIndexOf('.') + 1);
      const replacement =
        rowValues?.[key] ??
        rowValues?.[shortKey] ??
        scenario.values[key] ??
        scenario.values[shortKey] ??
        scenario.variables[key] ??
        scenario.variables[shortKey] ??
        scenario.scriptedGui[key] ??
        scenario.scriptedGui[shortKey];
      if (replacement === undefined) {
        unresolved.push(match[0]);
        return /(?:^|\.)Get[A-Za-z0-9_]+$/u.test(key)
          ? textDynamicPlaceholder
          : numericDynamicPlaceholder;
      }
      return String(replacement);
    },
    'GUI variable substitution',
  );
  text = replaceTextBounded(
    text,
    /\[([A-Za-z0-9_.:-]+)\]/gu,
    (match) => {
      const key = match[1] ?? '';
      if (key === 'X' || key === 'dynamic_loc') return match[0];
      const countryKey = key.replace(/^(?:ROOT|This)\./u, '');
      const replacement =
        rowValues?.[key] ??
        rowValues?.[countryKey] ??
        scenario.values[key] ??
        scenario.values[countryKey] ??
        scenario.country?.[countryKey] ??
        scenario.stateValues?.[countryKey] ??
        scenario.scriptedGui[key];
      if (replacement === undefined) {
        unresolved.push(match[0]);
        return textDynamicPlaceholder;
      }
      return String(replacement);
    },
    'GUI scope substitution',
  );
  return { text, unresolved: [...new Set(unresolved)].sort(), missingLocalisation };
}

function scenarioExpressionValue(
  expression: GuiPropertyValue,
  values: Readonly<Record<string, string | number | boolean>>,
): string | number | boolean | undefined {
  if (typeof expression !== 'string') return undefined;
  const variableMatch = /^\[\?([^\]|]+)(?:\|[^\]]+)?\]$/u.exec(expression);
  const localisationMatch = /^\[([^\]]+)\]$/u.exec(expression);
  const token = variableMatch?.[1] ?? localisationMatch?.[1] ?? expression;
  const shortToken = token.slice(token.lastIndexOf('.') + 1);
  return values[token] ?? values[shortToken];
}

interface ResolvedInlineIcon {
  marker: string;
  token: string;
  spriteName: string;
  width: number;
  height: number;
  sprite?: GuiTextInlineIcon['sprite'];
}

function measureTextWithInlineIcons(
  catalog: GuiAssetCatalog,
  fontName: string | undefined,
  text: string,
  fontSize: number,
  inlineIcons: ReadonlyMap<string, ResolvedInlineIcon>,
) {
  if (inlineIcons.size === 0 || ![...inlineIcons.keys()].some((marker) => text.includes(marker)))
    return catalog.measureText(fontName, text, fontSize);
  let width = 0;
  let lineHeight = fontSize * 1.2;
  let source: GuiTextLayout['metricSource'] = 'approximation';
  const missingGlyphs = new Set<number>();
  let segment = '';
  const commit = (): void => {
    if (segment.length === 0) return;
    const measured = catalog.measureText(fontName, segment, fontSize);
    width += measured.width;
    lineHeight = Math.max(lineHeight, measured.lineHeight);
    source = measured.source;
    for (const codePoint of measured.missingGlyphs) missingGlyphs.add(codePoint);
    segment = '';
  };
  for (const character of text) {
    const icon = inlineIcons.get(character);
    if (icon === undefined) segment += character;
    else {
      commit();
      width += icon.width;
      lineHeight = Math.max(lineHeight, icon.height);
    }
  }
  commit();
  return { width, lineHeight, source, missingGlyphs: [...missingGlyphs] };
}

async function shapeTextWithInlineIcons(
  catalog: GuiAssetCatalog,
  fontName: string | undefined,
  text: string,
  fontSize: number,
  lineIndex: number,
  inlineIcons: ReadonlyMap<string, ResolvedInlineIcon>,
): Promise<{ glyphLine: GuiTextGlyphLine; icons: GuiTextInlineIcon[] }> {
  if (inlineIcons.size === 0 || ![...inlineIcons.keys()].some((marker) => text.includes(marker)))
    return { glyphLine: await catalog.shapeText(fontName, text, fontSize), icons: [] };
  const base = await catalog.shapeText(
    fontName,
    Array.from(text)
      .filter((character) => !inlineIcons.has(character))
      .join(''),
    fontSize,
  );
  const glyphs: GuiTextGlyphLine['glyphs'] = [];
  const missingGlyphs = new Set<number>();
  const sourceHashes = new Set<string>([base.sourceHash]);
  const sources = new Set<GuiTextGlyphLine['source']>([base.source]);
  let baseline = base.baseline;
  let baselineModelled = base.baselineModelled;
  let penX = 0;
  let segment = '';
  const icons: GuiTextInlineIcon[] = [];
  const commit = async (): Promise<void> => {
    if (segment.length === 0) return;
    const shaped = await catalog.shapeText(fontName, segment, fontSize);
    sourceHashes.add(shaped.sourceHash);
    sources.add(shaped.source);
    baseline = Math.max(baseline, shaped.baseline);
    baselineModelled &&= shaped.baselineModelled;
    for (const codePoint of shaped.missingGlyphs) missingGlyphs.add(codePoint);
    glyphs.push(...shaped.glyphs.map((glyph) => ({ ...glyph, x: glyph.x + penX })));
    penX += shaped.width;
    segment = '';
  };
  for (const character of text) {
    const icon = inlineIcons.get(character);
    if (icon === undefined) segment += character;
    else {
      await commit();
      icons.push({
        token: icon.token,
        spriteName: icon.spriteName,
        lineIndex,
        offsetX: penX,
        width: icon.width,
        height: icon.height,
        ...(icon.sprite === undefined ? {} : { sprite: icon.sprite }),
      });
      penX += icon.width;
    }
  }
  await commit();
  return {
    glyphLine: {
      source: sources.size === 1 ? [...sources][0]! : 'deterministic-fallback',
      sourceHash:
        sourceHashes.size === 1 ? [...sourceHashes][0]! : hashCanonical([...sourceHashes].sort()),
      width: penX,
      baseline,
      baselineModelled,
      glyphs,
      missingGlyphs: [...missingGlyphs].sort((left, right) => left - right),
    },
    icons,
  };
}

function wrapText(
  catalog: GuiAssetCatalog,
  fontName: string | undefined,
  text: string,
  colours: readonly (string | undefined)[],
  fontSize: number,
  maximumWidth: number,
  work: GuiSceneWorkBudget,
  inlineIcons: ReadonlyMap<string, ResolvedInlineIcon> = new Map(),
): {
  lines: string[];
  widths: number[];
  colourLines: Array<Array<string | undefined>>;
  lineHeight: number;
  metricSource: GuiTextLayout['metricSource'];
  missingGlyphs: number[];
} {
  interface StyledWord {
    text: string;
    colours: Array<string | undefined>;
  }

  const lines: string[] = [];
  const widths: number[] = [];
  const colourLines: Array<Array<string | undefined>> = [];
  const missingGlyphs = new Set<number>();
  const retainMissingGlyphs = (values: readonly number[]): void => {
    for (const value of values) {
      if (missingGlyphs.size >= GUI_TEXT_MAX_MISSING_GLYPH_SAMPLES) return;
      missingGlyphs.add(value);
    }
  };
  let lineHeight = fontSize * 1.2;
  let metricSource: GuiTextLayout['metricSource'] = 'approximation';
  const commitLine = (words: readonly StyledWord[]): void => {
    const characters: string[] = [];
    const lineColours: Array<string | undefined> = [];
    for (const [index, word] of words.entries()) {
      if (index > 0) {
        characters.push(' ');
        lineColours.push(lineColours.at(-1) ?? word.colours[0]);
      }
      characters.push(word.text);
      lineColours.push(...word.colours);
    }
    const committedText = characters.join('');
    work.spendTextLayout('committed text line measurement');
    const committed = measureTextWithInlineIcons(
      catalog,
      fontName,
      committedText,
      fontSize,
      inlineIcons,
    );
    lines.push(committedText);
    widths.push(committed.width);
    colourLines.push(lineColours);
    retainMissingGlyphs(committed.missingGlyphs);
    lineHeight = committed.lineHeight;
    metricSource = committed.source;
  };

  let paragraphStart = 0;
  for (let paragraphEnd = 0; paragraphEnd <= text.length; paragraphEnd += 1) {
    if (paragraphEnd < text.length && text[paragraphEnd] !== '\n') continue;
    work.spendTextLayout('text paragraph layout');
    const paragraph = text.slice(paragraphStart, paragraphEnd);
    const paragraphColours = colours.slice(paragraphStart, paragraphEnd);
    const words = [...paragraph.matchAll(/\S+/gu)].map((match): StyledWord => {
      const start = match.index;
      const word = match[0];
      return { text: word, colours: paragraphColours.slice(start, start + word.length) };
    });
    paragraphStart = paragraphEnd + 1;
    if (words.length === 0) {
      lines.push('');
      widths.push(0);
      colourLines.push([]);
      continue;
    }
    let currentWords: StyledWord[] = [];
    let currentWidth = 0;
    let previousWord: string | undefined;
    let previousWordWidth = 0;
    for (const word of words) {
      work.spendTextLayout('text word measurement');
      const measuredWord = measureTextWithInlineIcons(
        catalog,
        fontName,
        word.text,
        fontSize,
        inlineIcons,
      );
      retainMissingGlyphs(measuredWord.missingGlyphs);
      let candidateWidth = measuredWord.width;
      if (previousWord !== undefined) {
        work.spendTextLayout('text word-boundary measurement');
        const boundary = measureTextWithInlineIcons(
          catalog,
          fontName,
          `${previousWord} ${word.text}`,
          fontSize,
          inlineIcons,
        );
        retainMissingGlyphs(boundary.missingGlyphs);
        candidateWidth = currentWidth + boundary.width - previousWordWidth;
      }
      if (maximumWidth > 0 && candidateWidth > maximumWidth && currentWords.length > 0) {
        commitLine(currentWords);
        currentWords = [word];
        currentWidth = measuredWord.width;
      } else {
        currentWords.push(word);
        currentWidth = candidateWidth;
      }
      previousWord = word.text;
      previousWordWidth = measuredWord.width;
    }
    commitLine(currentWords);
  }
  return {
    lines,
    widths,
    colourLines,
    lineHeight,
    metricSource,
    missingGlyphs: [...missingGlyphs].sort((a, b) => a - b),
  };
}

function colourRunsForLine(
  catalog: GuiAssetCatalog,
  fontName: string | undefined,
  line: string,
  colours: readonly (string | undefined)[],
  fontSize: number,
  work: GuiSceneWorkBudget,
  inlineIcons: ReadonlyMap<string, ResolvedInlineIcon> = new Map(),
  defaultColour = defaultTextColour,
): GuiTextColourRun[] {
  if (!colours.some((colour) => colour !== undefined) || line.length === 0) return [];
  const runs: GuiTextColourRun[] = [];
  let start = 0;
  while (start < line.length) {
    const inlineIcon = inlineIcons.get(line[start] ?? '');
    if (inlineIcon !== undefined) {
      start += 1;
      continue;
    }
    const colour = colours[start] ?? defaultColour;
    let end = start + 1;
    while (
      end < line.length &&
      !inlineIcons.has(line[end] ?? '') &&
      (colours[end] ?? defaultColour) === colour
    )
      end += 1;
    const text = line.slice(start, end);
    work.spendTextLayout('localisation colour-run prefix measurement');
    const offsetX = measureTextWithInlineIcons(
      catalog,
      fontName,
      line.slice(0, start),
      fontSize,
      inlineIcons,
    ).width;
    work.spendTextLayout('localisation colour-run end measurement');
    const endX = measureTextWithInlineIcons(
      catalog,
      fontName,
      line.slice(0, end),
      fontSize,
      inlineIcons,
    ).width;
    const width = Math.max(0, endX - offsetX);
    runs.push({ text, colour, offsetX, width });
    start = end;
  }
  return runs;
}

function frameFor(
  element: GuiElementDefinition,
  sprite: GuiSourceGraph['sprites'][number],
  scenario: GuiPreviewScenario,
  rowValues?: Readonly<Record<string, string | number | boolean>>,
  effectiveState?: GuiPreviewState,
): number {
  const frameCount = Math.max(1, sprite.frameCount);
  const selected = scenario.selectedFrames[element.name] ?? scenario.selectedFrames[sprite.name];
  if (selected !== undefined) return Math.min(frameCount - 1, selected);
  const scriptedFrame =
    rowValues?.[`${element.name}.frame`] ??
    scenario.values[`${element.name}.frame`] ??
    scenario.scriptedGui[`${element.name}.frame`];
  if (typeof scriptedFrame === 'number' && Number.isFinite(scriptedFrame))
    return Math.min(
      frameCount - 1,
      Math.max(0, Math.trunc(scriptedFrame > 0 ? scriptedFrame - 1 : scriptedFrame)),
    );
  const state = effectiveState ?? scenario.elementStates[element.name] ?? scenario.state;
  const checked =
    rowValues?.[`${element.name}.checked`] ?? scenario.values[`${element.name}.checked`];
  if (
    /checkbox/iu.test(element.elementType) &&
    (typeof checked === 'boolean' || state === 'selected' || state === 'active')
  )
    return Math.min(frameCount - 1, checked === false ? 0 : 1);
  const explicit = scalarNumber(property(element.attributes, 'frame'), frameCount);
  if (explicit !== undefined)
    return Math.min(
      frameCount - 1,
      Math.max(0, Math.trunc(explicit > 0 ? explicit - 1 : explicit)),
    );
  if (sprite.frameAnimated) {
    const framesPerSecond = Math.max(Number.EPSILON, sprite.animationRateFps ?? 1);
    const clockSeconds =
      sprite.playOnShow === true
        ? (scenario.visibleTimeSeconds ?? scenario.animationTimeSeconds)
        : scenario.animationTimeSeconds;
    const animationDuration = frameCount / framesPerSecond;
    if (sprite.looping === false)
      return Math.min(frameCount - 1, Math.floor(clockSeconds * framesPerSecond));
    const cycleDuration = animationDuration + Math.max(0, sprite.pauseOnLoop ?? 0);
    const phase = cycleDuration === 0 ? 0 : clockSeconds % cycleDuration;
    return phase >= animationDuration
      ? frameCount - 1
      : Math.min(frameCount - 1, Math.floor(phase * framesPerSecond));
  }
  // Effects select a shader entry point, not an unrelated atlas frame.
  // Explicit frames and frame animation above remain independent of button state.
  if (sprite.effectFile !== undefined || /checkbox/iu.test(element.elementType)) return 0;
  const mapped =
    state === 'hover'
      ? 1
      : state === 'selected' || state === 'active'
        ? 2
        : state === 'locked' || state === 'disabled'
          ? 3
          : 0;
  return Math.min(frameCount - 1, mapped);
}

function textIconSpriteCandidates(token: string): string[] {
  const normalized = token.startsWith('GFX_') ? token : `GFX_${token}`;
  return [normalized, `${normalized}_texticon`, `${normalized}_text_icon`];
}

/**
 * The text format of an element. A repeated key (the base game writes `format = left` and then
 * `format = center` on one text box) keeps its last value, not the default (issue 256). Which one
 * the game honours when the values differ is not captured.
 */
function textFormat(attributes: Record<string, GuiPropertyValue>): {
  value?: string;
  repeated: boolean;
} {
  const written = property(attributes, 'format');
  const value = scalarString(Array.isArray(written) ? written.at(-1) : written)
    ?.toLowerCase()
    .replaceAll('centre', 'center');
  return { ...(value === undefined ? {} : { value }), repeated: Array.isArray(written) };
}

function alignment(
  attributes: Record<string, GuiPropertyValue>,
  buttonText: boolean,
): Pick<GuiTextLayout, 'horizontalAlignment' | 'verticalAlignment'> {
  const explicitFormat = textFormat(attributes).value;
  const format = explicitFormat ?? '';
  const horizontalAlignment = format.includes('center')
    ? 'center'
    : format.includes('right')
      ? 'right'
      : buttonText && explicitFormat === undefined
        ? 'center'
        : 'left';
  const vertical = scalarString(property(attributes, 'vertical_alignment'))
    ?.toLowerCase()
    .replaceAll('centre', 'center');
  const verticalAlignment =
    vertical === 'top'
      ? 'top'
      : vertical === 'bottom' || format.includes('bottom')
        ? 'bottom'
        : vertical === 'center'
          ? 'center'
          : buttonText && explicitFormat === undefined
            ? 'center'
            : 'top';
  return { horizontalAlignment, verticalAlignment };
}

type HorizontalAnchor = 'left' | 'center' | 'right';
type VerticalAnchor = 'top' | 'center' | 'bottom';

function anchorAxes(value: string): {
  horizontal: HorizontalAnchor;
  vertical: VerticalAnchor;
} {
  // The engine knows these nine names only. Any other, including `center_lower`, which the base
  // game's own files write, is "Not a valid orientation" to it and falls back to upper left.
  const normalized = value.toLowerCase();
  if (normalized === 'center_left') return { horizontal: 'left', vertical: 'center' };
  if (normalized === 'center_right') return { horizontal: 'right', vertical: 'center' };
  if (normalized === 'center_up') return { horizontal: 'center', vertical: 'top' };
  if (normalized === 'center_down') return { horizontal: 'center', vertical: 'bottom' };
  if (normalized === 'upper_right') return { horizontal: 'right', vertical: 'top' };
  if (normalized === 'lower_left') return { horizontal: 'left', vertical: 'bottom' };
  if (normalized === 'lower_right') return { horizontal: 'right', vertical: 'bottom' };
  if (normalized === 'center') return { horizontal: 'center', vertical: 'center' };
  return { horizontal: 'left', vertical: 'top' };
}

function anchoredCoordinate(
  start: number,
  span: number,
  offset: number,
  anchor: HorizontalAnchor | VerticalAnchor,
): number {
  return anchor === 'right' || anchor === 'bottom'
    ? start + span + offset
    : anchor === 'center'
      ? start + span / 2 + offset
      : start + offset;
}

function legacyRowSuffix(instanceSuffix: string): string {
  return instanceSuffix.replace(/#list-[^#]+/gu, '');
}

interface LayoutContext {
  nativeVisibility: ReadonlyMap<string, boolean>;
  nativeForeground: ReadonlySet<string>;
  graph: GuiSourceGraph;
  scenario: GuiPreviewScenario;
  catalog: GuiAssetCatalog;
  fidelity: FidelityReport;
  diagnostics: Diagnostic[];
  elementsById: Map<string, GuiElementDefinition>;
  elementsByName: Map<string, GuiElementDefinition>;
  elementsByNameCandidates: Map<string, GuiElementDefinition[]>;
  dynamicListsByName: Map<string, ScriptedGuiDynamicListDefinition>;
  countryFlagProperties: Map<string, GuiPropertyValue>;
  constantElementEnabled: Readonly<Record<string, boolean>>;
  unresolvedElementEnabled: ReadonlyMap<string, string>;
  unresolvedElementVisibility: ReadonlyMap<string, string>;
  spritesByName: Map<string, GuiSourceGraph['sprites'][number]>;
  localisation: Map<string, string>;
  output: GuiSceneElement[];
  instancesById: Map<string, GuiSceneElement>;
  geometry: Map<string, LayoutGeometry>;
  work: GuiSceneWorkBudget;
  baseScale: number;
}

interface LayoutGeometry {
  appearanceVisible: boolean;
  interactionBlock?: Exclude<NonNullable<GuiSceneElement['disabledReason']>, 'hidden'>;
  // Shared rectangle references follow their owning element when an outer container scrolls.
  clipChain: readonly GuiRect[];
  contentRect: GuiRect;
  measuredRect: GuiRect;
}

interface AttachedScrollbar {
  definition: GuiElementDefinition;
  horizontal: boolean;
}

/**
 * Read a visibility value the way the game reads one: booleans, the script words yes/no and
 * true/false, visible/hidden/shown, and the numbers 0 and 1. Anything else is not a decision.
 */
function visibilityValue(value: unknown): boolean | undefined {
  if (typeof value === 'boolean') return value;
  if (typeof value === 'number') return value === 0 ? false : value === 1 ? true : undefined;
  if (typeof value !== 'string') return undefined;
  const word = value.trim().toLowerCase();
  if (['yes', 'true', '1', 'visible', 'shown', 'show'].includes(word)) return true;
  if (['no', 'false', '0', 'hidden', 'hide'].includes(word)) return false;
  return undefined;
}

function explicitElementVisibility(
  definition: GuiElementDefinition,
  scenario: GuiPreviewScenario,
  rowValues?: Readonly<Record<string, string | number | boolean>>,
): boolean | undefined {
  const scripted =
    rowValues?.[`${definition.name}.visible`] ??
    scenario.values[`${definition.name}.visible`] ??
    scenario.scriptedGui[`${definition.name}.visible`];
  return (
    scenario.visibility[definition.name] ??
    scenario.visibility[definition.id] ??
    (definition.sourceOwnerId === undefined
      ? undefined
      : scenario.visibility[definition.sourceOwnerId]) ??
    visibilityValue(scripted)
  );
}

/** Source visibility: `visible` and `show` mean shown when true, `hide` and `hidden` when false. */
function declaredVisibility(
  attributes: Record<string, GuiPropertyValue>,
  fallback = true,
): boolean {
  const visible = scalarBoolean(property(attributes, 'visible', 'show'));
  if (visible !== undefined) return visible;
  const hidden = scalarBoolean(property(attributes, 'hide', 'hidden'));
  return hidden === undefined ? fallback : !hidden;
}

function clippedByChain(chain: readonly GuiRect[]): GuiRect | undefined {
  let result: GuiRect | undefined;
  for (const clip of chain)
    result =
      result === undefined
        ? clip
        : (rectIntersection(result, clip) ?? { ...clip, width: 0, height: 0 });
  return result;
}

function refreshSceneClips(context: LayoutContext): void {
  for (const element of context.output) {
    const geometry = context.geometry.get(element.id)!;
    context.work.spend('resolved scroll clipping', geometry.clipChain.length + 1);
    const clip = clippedByChain(geometry.clipChain);
    const intersection =
      clip === undefined ? element.unclippedRect : rectIntersection(element.unclippedRect, clip);
    if (clip === undefined) delete element.clipRect;
    else element.clipRect = { ...clip };
    element.rect =
      intersection === undefined
        ? { ...element.unclippedRect, width: 0, height: 0 }
        : { ...intersection };
    element.clipped =
      clip !== undefined &&
      (intersection === undefined || !equalRect(element.unclippedRect, intersection));
    element.visible = geometry.appearanceVisible && intersection !== undefined;
    element.visibilityReason = element.visible
      ? 'visible'
      : geometry.appearanceVisible
        ? 'outside_clip'
        : (element.visibilityReason ?? 'visibility_false');
    element.visibilityStatus =
      intersection === undefined
        ? 'hidden'
        : element.visibilityStatusReason !== undefined
          ? 'unresolved'
          : element.visible
            ? 'shown'
            : 'hidden';
    if (clickableTypes.test(element.elementType)) {
      const reason = element.visible ? geometry.interactionBlock : 'hidden';
      if (reason === undefined) delete element.disabledReason;
      else element.disabledReason = reason;
      element.enablement =
        geometry.interactionBlock !== undefined
          ? 'disabled'
          : element.visibilityStatus === 'unresolved' || element.enablementReason !== undefined
            ? 'unresolved'
            : reason === undefined
              ? 'enabled'
              : 'disabled';
      element.clickable = element.enablement === 'enabled';
    }
  }
}

function attachedScrollbars(
  definition: GuiElementDefinition,
  context: LayoutContext,
): AttachedScrollbar[] {
  if (!/^(?:containerwindowtype|windowtype|expandedwindow)$/iu.test(definition.elementType))
    return [];
  const result: AttachedScrollbar[] = [];
  const add = (
    candidate: GuiElementDefinition | undefined,
    horizontal: boolean,
    reference: string,
  ) => {
    if (candidate?.elementType.toLowerCase() !== 'extendedscrollbartype') {
      context.diagnostics.push(
        diagnostic(
          'GUI_SCROLLBAR_TEMPLATE_MISSING',
          'warning',
          `Container ${definition.name} cannot resolve extended scrollbar ${reference}.`,
          definition,
        ),
      );
      addFidelity(
        context.fidelity,
        'missing',
        'attached_scrollbar',
        `Extended scrollbar ${reference} is missing.`,
        definition,
      );
      return;
    }
    if ((scalarBoolean(property(candidate.attributes, 'horizontal')) ?? false) !== horizontal) {
      context.diagnostics.push(
        diagnostic(
          'GUI_SCROLLBAR_AXIS_MISMATCH',
          'warning',
          `Scrollbar ${reference} has the wrong axis for container ${definition.name}.`,
          definition,
        ),
      );
      addFidelity(
        context.fidelity,
        'unsupported',
        'attached_scrollbar',
        `Scrollbar ${reference} has the wrong axis.`,
        definition,
      );
      return;
    }
    if (result.some((entry) => entry.horizontal === horizontal)) {
      context.diagnostics.push(
        diagnostic(
          'GUI_SCROLLBAR_AXIS_DUPLICATE',
          'warning',
          `Container ${definition.name} assigns more than one ${horizontal ? 'horizontal' : 'vertical'} scrollbar.`,
          definition,
        ),
      );
      addFidelity(
        context.fidelity,
        'unsupported',
        'attached_scrollbar',
        'Multiple scrollbars target the same container axis.',
        definition,
      );
      return;
    }
    result.push({ definition: candidate, horizontal });
  };
  for (const horizontal of [false, true]) {
    const name = scalarString(
      property(definition.attributes, horizontal ? 'horizontalScrollbar' : 'verticalScrollbar'),
    );
    if (name !== undefined) {
      const candidate = context.elementsByNameCandidates
        .get(name)
        ?.find((element) => element.parentId === undefined);
      add(candidate, horizontal, name);
    }
  }
  for (const id of definition.childIds) {
    const child = context.elementsById.get(id);
    if (child?.elementType.toLowerCase() === 'extendedscrollbartype')
      add(child, scalarBoolean(property(child.attributes, 'horizontal')) ?? false, child.name);
  }
  return result;
}

function dynamicCountryFlag(
  elementName: string,
  expression: GuiPropertyValue | undefined,
  scenario: GuiPreviewScenario,
  rowValues?: Readonly<Record<string, string | number | boolean>>,
): { tag: string; ideology?: string } | undefined {
  const explicitTag =
    rowValues?.[`${elementName}.countryTag`] ??
    scenario.values[`${elementName}.countryTag`] ??
    scenario.scriptedGui[`${elementName}.countryTag`];
  // Native engine-owned flag slots have no scripted GetFlag property. Require an
  // explicit per-element binding; a generic country context must not replace every icon.
  if (typeof expression !== 'string' && explicitTag === undefined) return undefined;
  const match =
    typeof expression === 'string'
      ? /^\[\?([^\]|]+)(?:\|[^\]]+)?\]$|^\[([^\]]+)\]$/u.exec(expression)
      : null;
  const token = match?.[1] ?? match?.[2];
  const shortToken = token?.slice(token.lastIndexOf('.') + 1);
  const tagCandidates = [
    rowValues?.[`${elementName}.countryTag`],
    rowValues?.countryTag,
    rowValues?.GetTag,
    rowValues?.tag,
    scenario.values[`${elementName}.countryTag`],
    scenario.values[`${elementName}.tag`],
    token === undefined ? undefined : scenario.values[token],
    shortToken === undefined ? undefined : scenario.values[shortToken],
    scenario.scriptedGui[`${elementName}.countryTag`],
    scenario.country?.countryTag,
    scenario.country?.GetTag,
    scenario.country?.tag,
  ];
  const rawTag =
    explicitTag === undefined
      ? tagCandidates.find(
          (candidate): candidate is string =>
            typeof candidate === 'string' && /^[A-Za-z0-9_]{2,64}$/u.test(candidate),
        )
      : String(explicitTag);
  if (rawTag === undefined) return undefined;
  const ideologyCandidates = [
    rowValues?.[`${elementName}.ideology`],
    rowValues?.ideology,
    rowValues?.countryIdeology,
    scenario.values[`${elementName}.ideology`],
    scenario.values[`${elementName}.countryIdeology`],
    scenario.country?.ideology,
    scenario.country?.countryIdeology,
  ];
  const ideology = ideologyCandidates.find(
    (candidate): candidate is string =>
      typeof candidate === 'string' && /^[A-Za-z0-9_]{2,64}$/u.test(candidate),
  );
  return { tag: rawTag, ...(ideology === undefined ? {} : { ideology }) };
}

/**
 * Fill the slots the engine binds to the selected country, when the scenario names one. Returns
 * the image values to lay out; explicit scenario values are spread over them.
 */
function bindCountrySlots(
  root: GuiElementDefinition,
  scenario: GuiPreviewScenario,
  files: readonly ScannedFile[],
  sprites: Map<string, GuiSpriteDefinition>,
  countryFlagProperties: Map<string, GuiPropertyValue>,
  fidelity: FidelityReport,
  diagnostics: Diagnostic[],
  elementNames: ReadonlySet<string>,
): Record<string, string> {
  const declared = countrySlots(root.name);
  if (declared === undefined) return {};
  const present = (names: readonly string[]) => names.filter((name) => elementNames.has(name));
  const slots = {
    flags: present(declared.flags),
    portraits: present(declared.portraits),
    ideologyIcons: present(declared.ideologyIcons),
  };
  const state = resolveNativeCountryState(scenario, files);
  const tag = state.tag;
  if (tag === undefined) return {};
  const values: Record<string, string> = {};
  const bound = (element: string, what: string): void => {
    addFidelity(
      fidelity,
      'modelled',
      'native_country_slot',
      `${element} shows the ${what} of ${tag}, which the game binds to this slot.`,
    );
  };
  const missing = (element: string, what: string): void => {
    const message = `${tag} has no ${what} for ${element}; the slot keeps its placeholder sprite.`;
    addFidelity(fidelity, 'missing', 'native_country_slot', message);
    diagnostics.push({
      code: 'GUI_COUNTRY_ASSET_MISSING',
      severity: 'warning',
      category: 'reference',
      message,
    });
  };
  for (const element of slots.flags) {
    countryFlagProperties.set(element, '[GetFlag]');
    bound(element, 'flag');
  }
  for (const element of slots.portraits) {
    const explicit = scenario.country?.leaderPortrait;
    const portrait =
      typeof explicit === 'string'
        ? explicit
        : countryLeaderPortrait(tag, state.ideology, files, scenarioDate(scenario));
    if (portrait === undefined) {
      missing(element, 'leader portrait');
      continue;
    }
    let name = portrait;
    if (!portrait.startsWith('GFX_')) {
      name = `country_leader_portrait_${tag}`;
      sprites.set(name.toLowerCase(), {
        id: name,
        name,
        sourcePath: root.sourcePath,
        spriteType: 'spriteType',
        texturePath: portrait,
        frameCount: 1,
        frameAnimated: false,
        rawSource: '',
      });
    }
    if (!sprites.has(name.toLowerCase())) {
      missing(element, `leader portrait sprite ${name}`);
      continue;
    }
    values[`${element}.image`] = name;
    bound(element, 'leader portrait');
  }
  for (const element of slots.ideologyIcons) {
    const name = state.ideology === undefined ? undefined : ideologyIconSpriteName(state.ideology);
    if (name === undefined || !sprites.has(name.toLowerCase())) {
      missing(element, 'ideology icon');
      continue;
    }
    values[`${element}.image`] = name;
    bound(element, 'ideology icon');
  }
  return values;
}

/** Colours for chart slices the sprite declares none for; the engine picks those at run time. */
const PIE_PLACEHOLDER_COLOURS = ['#3a6ea5ff', '#a83232ff', '#7a5a2fff', '#8a8a8aff'];
const MAX_PIE_SLICES = 64;

/** The slices for a list of shares such as `"60,30,10"`, or an even split when asked for one. */
function pieChartSlices(
  declared: readonly string[] | undefined,
  shares: string | number | boolean | undefined,
  even = false,
): { share: number; colour: string }[] | undefined {
  const colours = declared ?? PIE_PLACEHOLDER_COLOURS;
  const values = even
    ? colours.map(() => 1)
    : typeof shares === 'string'
      ? shares.split(',').slice(0, MAX_PIE_SLICES).map(Number)
      : typeof shares === 'number'
        ? [shares]
        : [];
  const total = values.reduce((sum, value) => sum + value, 0);
  if (!(total > 0) || values.some((value) => !(value >= 0))) return undefined;
  return values.map((value, index) => ({
    share: value / total,
    colour: colours[index % colours.length]!,
  }));
}

const MAX_ROW_REPEATS = 100;

/** `repeat: N` on a scenario row stands for N equal entries of a run-time grid or list. */
function repeatedRow<T extends Readonly<Record<string, string | number | boolean>>>(row: T): T[] {
  const repeat = row.repeat;
  if (typeof repeat !== 'number' || !Number.isFinite(repeat)) return [row];
  return Array.from(
    { length: Math.max(0, Math.min(MAX_ROW_REPEATS, Math.trunc(repeat))) },
    () => row,
  );
}

class GuiSceneWorkBudget {
  private work = 0;
  private elements = 0;
  private textCharacters = 0;
  private textLayoutOperations = 0;

  public spend(phase: string, amount = 1): void {
    if (!Number.isSafeInteger(amount) || amount < 0 || amount > GUI_SCENE_MAX_WORK - this.work) {
      throw new ServiceError(
        'GUI_SCENE_WORK_BUDGET_BLOCKED',
        'GUI scene expansion exceeds the fixed construction work ceiling',
        { phase, used: this.work, requested: amount, maximumWork: GUI_SCENE_MAX_WORK },
      );
    }
    this.work += amount;
  }

  public admitElement(depth: number): void {
    if (depth > GUI_SCENE_MAX_DEPTH) {
      throw new ServiceError(
        'GUI_SCENE_DEPTH_BUDGET_BLOCKED',
        'GUI scene expansion exceeds the fixed nesting depth ceiling',
        { depth, maximumDepth: GUI_SCENE_MAX_DEPTH },
      );
    }
    if (this.elements >= GUI_SCENE_MAX_ELEMENTS) {
      throw new ServiceError(
        'GUI_SCENE_ELEMENT_BUDGET_BLOCKED',
        'GUI scene expansion exceeds the fixed rendered element ceiling',
        { elements: this.elements + 1, maximumElements: GUI_SCENE_MAX_ELEMENTS },
      );
    }
    this.elements += 1;
    this.spend('scene element construction');
  }

  public admitText(text: string, phase: string): void {
    assertTextLength(text, phase);
    if (text.length > GUI_SCENE_MAX_TEXT_CHARACTERS - this.textCharacters) {
      throw new ServiceError(
        'GUI_SCENE_TEXT_BUDGET_BLOCKED',
        'GUI scene exceeds the fixed aggregate rendered-text ceiling',
        {
          phase,
          usedCharacters: this.textCharacters,
          requestedCharacters: text.length,
          maximumCharacters: GUI_SCENE_MAX_TEXT_CHARACTERS,
        },
      );
    }
    this.textCharacters += text.length;
  }

  public spendTextLayout(phase: string, amount = 1): void {
    if (
      !Number.isSafeInteger(amount) ||
      amount < 0 ||
      amount > GUI_SCENE_MAX_TEXT_LAYOUT_OPERATIONS - this.textLayoutOperations
    ) {
      throw new ServiceError(
        'GUI_TEXT_LAYOUT_WORK_BUDGET_BLOCKED',
        'GUI scene text layout exceeds the fixed measurement-operation ceiling',
        {
          phase,
          usedOperations: this.textLayoutOperations,
          requestedOperations: amount,
          maximumOperations: GUI_SCENE_MAX_TEXT_LAYOUT_OPERATIONS,
        },
      );
    }
    this.textLayoutOperations += amount;
  }
}

/** Native scrollbar children are role templates; their authored coordinates are not layout. */
async function extendedScrollbarChildren(
  definition: GuiElementDefinition,
  children: GuiElementDefinition[],
  rect: GuiRect,
  scale: number,
  context: LayoutContext,
): Promise<GuiElementDefinition[]> {
  const horizontal = scalarBoolean(property(definition.attributes, 'horizontal')) ?? false;
  const roles = new Map<
    string,
    { definition: GuiElementDefinition; width: number; height: number; x: number; y: number }
  >();
  for (const role of ['track', 'slider', 'decreaseButton', 'increaseButton']) {
    const value = property(definition.attributes, role);
    if (value === undefined) continue;
    const attributes = objectProperty(value);
    if (attributes === undefined) {
      addFidelity(
        context.fidelity,
        'unsupported',
        'extended_scrollbar_role',
        `${role} must be a single inline role definition.`,
        definition,
      );
      continue;
    }
    const child: GuiElementDefinition = {
      ...definition,
      id: `${definition.id}:role-${role}`,
      sourceOwnerId: definition.sourceOwnerId ?? definition.id,
      parentId: definition.id,
      name: scalarString(property(attributes, 'name')) ?? `${definition.name}_${role}`,
      elementType: role === 'track' ? 'iconType' : 'buttonType',
      attributes,
      childIds: [],
      unsupportedAttributes: Object.keys(attributes).filter(
        (key) => guiElementAttributeFidelity(key, 'buttonType') === 'unsupported',
      ),
    };
    const spriteName = scalarString(property(attributes, 'spriteType', 'quadTextureSprite'));
    const sprite =
      spriteName === undefined ? undefined : context.spritesByName.get(spriteName.toLowerCase());
    const frame =
      sprite === undefined ? undefined : await context.catalog.loadSpriteFrame(sprite, 0);
    const size = objectProperty(property(attributes, 'size'));
    const position = objectProperty(property(attributes, 'position'));
    const width =
      scaledNumber(
        size === undefined ? undefined : property(size, 'width', 'x'),
        rect.width,
        scale,
      ) ?? (frame?.width ?? 0) * scale;
    const height =
      scaledNumber(
        size === undefined ? undefined : property(size, 'height', 'y'),
        rect.height,
        scale,
      ) ?? (frame?.height ?? 0) * scale;
    roles.set(role, {
      definition: child,
      width,
      height,
      x:
        scaledNumber(
          position === undefined ? undefined : property(position, 'x'),
          rect.width,
          scale,
        ) ?? (role === 'increaseButton' ? -width : 0),
      y:
        scaledNumber(
          position === undefined ? undefined : property(position, 'y'),
          rect.height,
          scale,
        ) ?? (role === 'increaseButton' ? -height : 0),
    });
  }
  const length = horizontal ? rect.width : rect.height;
  const decrease = roles.get('decreaseButton');
  const increase = roles.get('increaseButton');
  const start = Math.max(
    0,
    Math.min(
      length,
      decrease === undefined
        ? 0
        : horizontal
          ? decrease.x + decrease.width
          : decrease.y + decrease.height,
    ),
  );
  const end = Math.max(
    start,
    Math.min(
      length,
      increase === undefined ? length : length + (horizontal ? increase.x : increase.y),
    ),
  );
  const minimum = scalarNumber(property(definition.attributes, 'minValue'), 1) ?? 0;
  const maximum = scalarNumber(property(definition.attributes, 'maxValue'), 1) ?? 1;
  const value = scalarNumber(property(definition.attributes, 'startValue'), 1) ?? minimum;
  const ratio =
    maximum > minimum ? Math.max(0, Math.min(1, (value - minimum) / (maximum - minimum))) : 0;
  const track = roles.get('track');
  const trackAxis = start + (track === undefined ? 0 : horizontal ? track.x : track.y);
  const trackLength = Math.max(0, end - trackAxis);
  const result: GuiElementDefinition[] = [];
  for (const [role, part] of roles) {
    let x = part.x;
    let y = part.y;
    let width = part.width;
    let height = part.height;
    if (role === 'increaseButton') {
      x += rect.width;
      y += rect.height;
    } else if (role === 'track') {
      if (horizontal) {
        x = trackAxis;
        width = trackLength;
      } else {
        y = trackAxis;
        height = trackLength;
      }
    } else if (role === 'slider') {
      const axis = trackAxis + Math.max(0, trackLength - (horizontal ? width : height)) * ratio;
      if (horizontal) {
        x += axis;
        y += track?.y ?? 0;
      } else {
        x += track?.x ?? 0;
        y += axis;
      }
    }
    result.push({
      ...part.definition,
      attributes: {
        ...part.definition.attributes,
        position: { x: x / scale, y: y / scale },
        size: { width: width / scale, height: height / scale },
        orientation: 'upper_left',
        origo: 'upper_left',
        centerposition: false,
        ...(maximum <= minimum ? { enabled: false } : {}),
      },
    });
  }
  addFidelity(
    context.fidelity,
    'modelled',
    'native_extended_scrollbar_roles',
    `Composed inline ${horizontal ? 'horizontal' : 'vertical'} scrollbar artwork with source role offsets and ${ratio} of its value range.`,
    definition,
  );
  return [...result, ...children];
}

async function scrollbarChildren(
  definition: GuiElementDefinition,
  children: GuiElementDefinition[],
  rect: GuiRect,
  scale: number,
  context: LayoutContext,
  rowValues?: Readonly<Record<string, string | number | boolean>>,
): Promise<GuiElementDefinition[]> {
  if (definition.elementType.toLowerCase() === 'extendedscrollbartype')
    return extendedScrollbarChildren(definition, children, rect, scale, context);
  if (definition.elementType.toLowerCase() !== 'scrollbartype') return children;
  const horizontal = scalarBoolean(property(definition.attributes, 'horizontal')) ?? false;
  const length = horizontal ? rect.width : rect.height;
  const crossLength = horizontal ? rect.height : rect.width;
  const roles = new Map<
    string,
    { definition: GuiElementDefinition; width: number; height: number }
  >();
  for (const role of ['track', 'leftbutton', 'rightbutton', 'slider']) {
    const name = scalarString(property(definition.attributes, role));
    if (name === undefined) continue;
    const child = children.find((candidate) => candidate.name === name);
    if (child === undefined) {
      context.diagnostics.push(
        diagnostic(
          'GUI_SCROLLBAR_ROLE_MISSING',
          'warning',
          `Scrollbar ${definition.name} cannot resolve ${role} template ${name}.`,
          definition,
        ),
      );
      addFidelity(
        context.fidelity,
        'missing',
        'scrollbar_role',
        `${role} template ${name} is missing.`,
        definition,
      );
      continue;
    }
    const spriteName = scalarString(property(child.attributes, 'spriteType', 'quadTextureSprite'));
    const sprite =
      spriteName === undefined ? undefined : context.spritesByName.get(spriteName.toLowerCase());
    const frame =
      sprite === undefined
        ? undefined
        : await context.catalog.loadSpriteFrame(
            sprite,
            frameFor(child, sprite, context.scenario, rowValues),
          );
    const size = objectProperty(property(child.attributes, 'size'));
    roles.set(role, {
      definition: child,
      width:
        scaledNumber(
          size === undefined ? undefined : property(size, 'width', 'x'),
          rect.width,
          scale,
        ) ?? (frame?.width ?? 0) * scale,
      height:
        scaledNumber(
          size === undefined ? undefined : property(size, 'height', 'y'),
          rect.height,
          scale,
        ) ?? (frame?.height ?? 0) * scale,
    });
  }
  const border = objectProperty(property(definition.attributes, 'borderSize'));
  const borderValue = scaledNumber(
    border === undefined
      ? undefined
      : property(border, horizontal ? 'x' : 'y', horizontal ? 'width' : 'height'),
    length,
    scale,
  );
  const extent = (role: string) =>
    horizontal ? (roles.get(role)?.width ?? 0) : (roles.get(role)?.height ?? 0);
  const start = Math.max(0, Math.min(length, borderValue ?? extent('leftbutton')));
  const end = Math.max(0, Math.min(length - start, borderValue ?? extent('rightbutton')));
  const trackLength = Math.max(0, length - start - end);
  const minimum = scalarNumber(property(definition.attributes, 'minValue'), 1) ?? 0;
  const maximum = scalarNumber(property(definition.attributes, 'maxValue'), 1) ?? 100;
  const explicitValue =
    rowValues?.[`${definition.name}.value`] ??
    rowValues?.[definition.name] ??
    context.scenario.values[`${definition.name}.value`] ??
    context.scenario.values[definition.name] ??
    context.scenario.scriptedGui[definition.name];
  const state = context.scenario.elementStates[definition.name] ?? context.scenario.state;
  const value =
    state === 'minimum-value'
      ? minimum
      : state === 'maximum-value'
        ? maximum
        : typeof explicitValue === 'number'
          ? explicitValue
          : (scalarNumber(property(definition.attributes, 'startValue'), 1) ?? minimum);
  const ratio =
    maximum > minimum ? Math.max(0, Math.min(1, (value - minimum) / (maximum - minimum))) : 0;
  const result: GuiElementDefinition[] = [];
  const controlledIds = new Set<string>();
  for (const [role, part] of roles) {
    controlledIds.add(part.definition.id);
    const partLength = role === 'track' ? trackLength : Math.min(length, extent(role));
    const crossSize = role === 'track' ? crossLength : horizontal ? part.height : part.width;
    const axis =
      role === 'track'
        ? start
        : role === 'rightbutton'
          ? length - partLength
          : role === 'slider'
            ? start + Math.max(0, trackLength - partLength) * ratio
            : 0;
    const cross = (crossLength - crossSize) / 2;
    result.push({
      ...part.definition,
      attributes: {
        ...part.definition.attributes,
        position: {
          x: (horizontal ? axis : cross) / scale,
          y: (horizontal ? cross : axis) / scale,
        },
        size: {
          width: (horizontal ? partLength : crossSize) / scale,
          height: (horizontal ? crossSize : partLength) / scale,
        },
        orientation: 'upper_left',
        origo: 'upper_left',
        centerposition: false,
        ...(maximum <= minimum ? { enabled: false } : {}),
      },
    });
  }
  addFidelity(
    context.fidelity,
    'modelled',
    'native_scrollbar_roles',
    `Composed ${horizontal ? 'horizontal' : 'vertical'} track, end buttons, and thumb at ${ratio} of its value range.`,
    definition,
  );
  return [...result, ...children.filter(({ id }) => !controlledIds.has(id))];
}

async function layoutAttachedScrollbars(
  definition: GuiElementDefinition,
  scrollbars: AttachedScrollbar[],
  owner: GuiSceneElement,
  childOutput: GuiSceneElement[],
  context: LayoutContext,
  depth: number,
  scale: number,
  rowIndex: number | undefined,
  rowValues: Readonly<Record<string, string | number | boolean>> | undefined,
  instanceSuffix: string,
): Promise<void> {
  const geometry = context.geometry.get(owner.id)!;
  const viewport = geometry.contentRect;
  const attachmentRect = owner.unclippedRect;
  const attachmentWidth = viewport.width > 0 ? attachmentRect.width : 0;
  const attachmentHeight = viewport.height > 0 ? attachmentRect.height : 0;
  const directChildren = childOutput.filter((child) => child.parentId === owner.id);
  const fixedChildren = new Set(
    directChildren
      .filter((child) => {
        const rect = child.unclippedRect;
        const outer = rectIntersection(rect, owner.unclippedRect);
        return (
          outer !== undefined &&
          equalRect(rect, outer) &&
          rectIntersection(rect, viewport) === undefined
        );
      })
      .map(({ id }) => id),
  );
  let right = viewport.x + viewport.width;
  let bottom = viewport.y + viewport.height;
  for (const child of directChildren) {
    const childGeometry = context.geometry.get(child.id)!;
    if (!childGeometry.appearanceVisible || fixedChildren.has(child.id)) continue;
    const measured = childGeometry.measuredRect;
    right = Math.max(right, measured.x + measured.width);
    bottom = Math.max(bottom, measured.y + measured.height);
  }
  const maximumX = scrollbars.some(({ horizontal }) => horizontal)
    ? Math.max(0, right - viewport.x - viewport.width)
    : 0;
  const maximumY = scrollbars.some(({ horizontal }) => !horizontal)
    ? Math.max(0, bottom - viewport.y - viewport.height)
    : 0;
  const requestedOffset = (horizontal: boolean) => {
    const requestedState =
      context.scenario.elementStates[definition.name] ?? context.scenario.state;
    if (requestedState === 'minimum-value') return 0;
    if (requestedState === 'maximum-value') return horizontal ? maximumX : maximumY;
    const key = `${definition.name}.scroll${horizontal ? 'X' : 'Y'}`;
    const explicit =
      rowValues?.[key] ?? context.scenario.values[key] ?? context.scenario.scriptedGui[key];
    if (typeof explicit === 'number' && Number.isFinite(explicit))
      return Math.max(0, explicit) * scale;
    return horizontal
      ? 0
      : (context.scenario.scrollOffsets[`${definition.name}${instanceSuffix}`] ??
          context.scenario.scrollOffsets[`${definition.name}${legacyRowSuffix(instanceSuffix)}`] ??
          context.scenario.scrollOffsets[definition.name] ??
          context.scenario.scrollOffsets[definition.id] ??
          0) * scale;
  };
  const offsetX = Math.min(maximumX, requestedOffset(true));
  const offsetY = Math.min(maximumY, requestedOffset(false));
  owner.scroll = {
    viewport,
    contentWidth: right - viewport.x,
    contentHeight: bottom - viewport.y,
    offsetX,
    offsetY,
    maximumX,
    maximumY,
  };
  let fixed = false;
  for (const child of childOutput) {
    context.work.spend('container scroll translation');
    if (child.parentId === owner.id) fixed = fixedChildren.has(child.id);
    const childGeometry = context.geometry.get(child.id)!;
    if (fixed) {
      // A child wholly in the fixed margin keeps the outer window clip, not the scrolled inner clip.
      childGeometry.clipChain = childGeometry.clipChain.map((clip) =>
        clip === viewport ? owner.unclippedRect : clip,
      );
      continue;
    }
    for (const rect of new Set([
      child.unclippedRect,
      childGeometry.contentRect,
      childGeometry.measuredRect,
    ])) {
      rect.x -= offsetX;
      rect.y -= offsetY;
    }
  }
  addFidelity(
    context.fidelity,
    'modelled',
    'native_container_scrolling',
    `Resolved content extents ${right - viewport.x} by ${bottom - viewport.y}; offsets ${offsetX},${offsetY} are clamped to ${maximumX},${maximumY}. Nested container bounds, not their overflowing descendants, contribute to the parent range.`,
    definition,
  );
  if (property(definition.attributes, 'margin') !== undefined)
    addFidelity(
      context.fidelity,
      'modelled',
      'margin',
      'Container margins inset the scrolling clip and the origin of the children.',
      definition,
    );
  const autohide = scalarBoolean(property(definition.attributes, 'autohide_scrollbars')) ?? true;
  const barLayouts: Array<{
    definition: GuiElementDefinition;
    rect: GuiRect;
    scale: number;
    horizontal: boolean;
    shown: boolean;
    index: number;
  }> = [];
  for (const [index, attached] of scrollbars.entries()) {
    const maximum = attached.horizontal ? maximumX : maximumY;
    const offset = attached.horizontal ? offsetX : offsetY;
    const size = objectProperty(property(attached.definition.attributes, 'size'));
    const barScale =
      scale * (scalarNumber(property(attached.definition.attributes, 'scale'), 1) ?? 1);
    if (!Number.isFinite(barScale) || barScale <= 0) {
      addFidelity(
        context.fidelity,
        'unsupported',
        'attached_scrollbar_scale',
        'Attached scrollbar scale must be positive and finite.',
        attached.definition,
      );
      continue;
    }
    const barWidth = attached.horizontal
      ? attachmentWidth
      : (scaledNumber(
          size === undefined ? undefined : property(size, 'width', 'x'),
          attachmentWidth,
          barScale,
        ) ?? 0);
    const barHeight = attached.horizontal
      ? (scaledNumber(
          size === undefined ? undefined : property(size, 'height', 'y'),
          attachmentHeight,
          barScale,
        ) ?? 0)
      : attachmentHeight;
    const position = objectProperty(property(attached.definition.attributes, 'position'));
    const axis = anchorAxes(
      scalarString(property(attached.definition.attributes, 'orientation'))?.toLowerCase() ??
        'upper_left',
    );
    const origin =
      scalarBoolean(property(attached.definition.attributes, 'centerposition')) === true
        ? { horizontal: 'center' as const, vertical: 'center' as const }
        : anchorAxes(
            scalarString(property(attached.definition.attributes, 'origo'))?.toLowerCase() ??
              'upper_left',
          );
    const coordinate = (horizontal: boolean) => {
      const key = `${attached.definition.name}.${horizontal ? 'x' : 'y'}`;
      const explicit =
        rowValues?.[key] ?? context.scenario.values[key] ?? context.scenario.scriptedGui[key];
      const span = horizontal ? attachmentWidth : attachmentHeight;
      const offset =
        typeof explicit === 'number' && Number.isFinite(explicit)
          ? explicit * scale
          : (scaledNumber(
              position === undefined ? undefined : property(position, horizontal ? 'x' : 'y'),
              span,
              scale,
            ) ?? 0);
      const anchor = horizontal ? axis.horizontal : axis.vertical;
      const origo = horizontal ? origin.horizontal : origin.vertical;
      const length = horizontal ? barWidth : barHeight;
      return (
        anchoredCoordinate(horizontal ? attachmentRect.x : attachmentRect.y, span, offset, anchor) -
        (origo === 'center' ? length / 2 : origo === 'right' || origo === 'bottom' ? length : 0)
      );
    };
    const bar: GuiElementDefinition = {
      ...attached.definition,
      id: `${attached.definition.id}:attached-${definition.id}-${index}`,
      sourceOwnerId: attached.definition.id,
      parentId: definition.id,
      attributes: {
        ...attached.definition.attributes,
        size: {
          width: attached.horizontal
            ? attachmentWidth / barScale
            : ((size === undefined ? undefined : property(size, 'width', 'x')) ?? 0),
          height: attached.horizontal
            ? ((size === undefined ? undefined : property(size, 'height', 'y')) ?? 0)
            : attachmentHeight / barScale,
        },
        minValue: 0,
        maxValue: maximum,
        startValue: offset,
        ...(maximum === 0 ? { enabled: false } : {}),
      },
    };
    const sourceShown = declaredVisibility(bar.attributes);
    barLayouts.push({
      definition: bar,
      rect: { x: coordinate(true), y: coordinate(false), width: barWidth, height: barHeight },
      scale: barScale,
      horizontal: attached.horizontal,
      shown:
        explicitElementVisibility(bar, context.scenario, rowValues) ??
        (sourceShown && (!autohide || maximum > 0)),
      index,
    });
  }
  const horizontal = barLayouts.find((bar) => bar.horizontal && bar.shown);
  const vertical = barLayouts.find((bar) => !bar.horizontal && bar.shown);
  if (
    horizontal !== undefined &&
    vertical !== undefined &&
    rectIntersection(horizontal.rect, vertical.rect) !== undefined
  ) {
    const horizontalRect = { ...horizontal.rect };
    const verticalRect = { ...vertical.rect };
    // Each visible orthogonal scrollbar reserves its actual anchored gutter, including its inset.
    if (
      verticalRect.x + verticalRect.width / 2 >=
      owner.unclippedRect.x + owner.unclippedRect.width / 2
    )
      horizontal.rect.width = Math.max(0, verticalRect.x - horizontalRect.x);
    else {
      horizontal.rect.x = Math.max(horizontalRect.x, verticalRect.x + verticalRect.width);
      horizontal.rect.width = Math.max(
        0,
        horizontalRect.x + horizontalRect.width - horizontal.rect.x,
      );
    }
    if (
      horizontalRect.y + horizontalRect.height / 2 >=
      owner.unclippedRect.y + owner.unclippedRect.height / 2
    )
      vertical.rect.height = Math.max(0, horizontalRect.y - verticalRect.y);
    else {
      vertical.rect.y = Math.max(verticalRect.y, horizontalRect.y + horizontalRect.height);
      vertical.rect.height = Math.max(0, verticalRect.y + verticalRect.height - vertical.rect.y);
    }
    addFidelity(
      context.fidelity,
      'approximated',
      'orthogonal_scrollbar_gutters',
      'Visible horizontal and vertical scrollbars reserve their anchored cross-axis gutters instead of drawing their end buttons over the same corner.',
      definition,
    );
  }
  for (const bar of barLayouts) {
    await layoutElement(
      {
        ...bar.definition,
        attributes: {
          ...bar.definition.attributes,
          position: {
            x: (bar.rect.x - owner.unclippedRect.x) / scale,
            y: (bar.rect.y - owner.unclippedRect.y) / scale,
          },
          size: { width: bar.rect.width / bar.scale, height: bar.rect.height / bar.scale },
          orientation: 'upper_left',
          origo: 'upper_left',
          centerposition: false,
        },
      },
      owner.unclippedRect,
      clippedByChain(geometry.clipChain),
      scale,
      depth + 1,
      context,
      `${instanceSuffix}#scrollbar-${definition.id}-${bar.index}`,
      rowIndex,
      {
        ...rowValues,
        [`${bar.definition.name}.x`]: (bar.rect.x - owner.unclippedRect.x) / scale,
        [`${bar.definition.name}.y`]: (bar.rect.y - owner.unclippedRect.y) / scale,
      },
      owner.id,
      'upper_left',
      geometry.appearanceVisible && bar.shown,
      geometry.clipChain,
    );
  }
}

async function layoutElement(
  definition: GuiElementDefinition,
  parentRect: GuiRect,
  inheritedClip: GuiRect | undefined,
  parentScale: number,
  depth: number,
  context: LayoutContext,
  instanceSuffix = '',
  rowIndex?: number,
  rowValues?: Readonly<Record<string, string | number | boolean>>,
  parentInstanceId?: string,
  inheritedOrientation = 'upper_left',
  inheritedVisible = true,
  inheritedClipChain?: readonly GuiRect[],
): Promise<void> {
  context.work.admitElement(depth);
  const { scenario, catalog, fidelity, diagnostics } = context;
  const instanceId =
    instanceSuffix.length === 0 ? definition.id : `${definition.id}${instanceSuffix}`;
  const clipChain = inheritedClipChain ?? (inheritedClip === undefined ? [] : [inheritedClip]);
  const localScale = scalarNumber(property(definition.attributes, 'scale'), 1) ?? 1;
  const scale = parentScale * localScale;
  const expandedWindow = definition.elementType.toLowerCase() === 'expandedwindow';
  const shownPosition =
    depth === 0 || expandedWindow
      ? objectProperty(property(definition.attributes, 'show_position'))
      : undefined;
  const position = shownPosition ?? objectProperty(property(definition.attributes, 'position'));
  if (shownPosition !== undefined) {
    addFidelity(
      fidelity,
      'modelled',
      'window_show_position',
      'The requested window uses its declared settled show position.',
      definition,
    );
  }
  const declaredSize = objectProperty(property(definition.attributes, 'size'));
  // The game refuses `size` on an iconType ("Unexpected token: size") and draws the sprite at
  // its own size (issue 220), so the scene does the same.
  // Only an iconType written in source: the parts the renderer builds itself (a scrollbar's
  // stretched track, the tooltip preview's background) carry a size the renderer computed.
  const sizeRefused =
    declaredSize !== undefined &&
    /^icontype$/iu.test(definition.elementType) &&
    definition.sourceOwnerId === undefined &&
    !definition.id.startsWith('tooltip-preview:');
  const size = sizeRefused ? undefined : declaredSize;
  if (sizeRefused)
    addFidelity(
      fidelity,
      'ignored',
      'size',
      'The game refuses size on an iconType and draws its sprite at the sprite size.',
      definition,
    );
  const scriptedX =
    rowValues?.[`${definition.name}.x`] ??
    scenario.values[`${definition.name}.x`] ??
    scenario.scriptedGui[`${definition.name}.x`];
  const scriptedY =
    rowValues?.[`${definition.name}.y`] ??
    scenario.values[`${definition.name}.y`] ??
    scenario.scriptedGui[`${definition.name}.y`];
  const localX =
    (typeof scriptedX === 'number' && Number.isFinite(scriptedX)
      ? scriptedX * parentScale
      : undefined) ??
    scaledNumber(
      position === undefined ? undefined : property(position, 'x'),
      parentRect.width,
      parentScale,
    ) ??
    0;
  const localY =
    (typeof scriptedY === 'number' && Number.isFinite(scriptedY)
      ? scriptedY * parentScale
      : undefined) ??
    scaledNumber(
      position === undefined ? undefined : property(position, 'y'),
      parentRect.height,
      parentScale,
    ) ??
    0;
  const orientation =
    scalarString(property(definition.attributes, 'orientation'))?.toLowerCase() ??
    inheritedOrientation;
  const origo =
    scalarString(property(definition.attributes, 'origo'))?.toLowerCase() ?? 'upper_left';
  const orientationAxes = anchorAxes(orientation);
  const anchorX = anchoredCoordinate(
    parentRect.x,
    parentRect.width,
    localX,
    orientationAxes.horizontal,
  );
  const anchorY = anchoredCoordinate(
    parentRect.y,
    parentRect.height,
    localY,
    orientationAxes.vertical,
  );
  const scriptedWidth =
    rowValues?.[`${definition.name}.width`] ??
    scenario.values[`${definition.name}.width`] ??
    scenario.scriptedGui[`${definition.name}.width`];
  const scriptedHeight =
    rowValues?.[`${definition.name}.height`] ??
    scenario.values[`${definition.name}.height`] ??
    scenario.scriptedGui[`${definition.name}.height`];
  const widthValue =
    typeof scriptedWidth === 'number' && Number.isFinite(scriptedWidth)
      ? scriptedWidth
      : size === undefined
        ? undefined
        : property(size, 'width', 'x');
  const heightValue =
    typeof scriptedHeight === 'number' && Number.isFinite(scriptedHeight)
      ? scriptedHeight
      : size === undefined
        ? undefined
        : property(size, 'height', 'y');
  let width = scaledNumber(widthValue, parentRect.width, scale) ?? 0;
  let height = scaledNumber(heightValue, parentRect.height, scale) ?? 0;
  // A doubled percent names a far-edge coordinate in the parent, whereas a single
  // percent is a proportional extent. Resolve the anchor first, including screen-centred roots.
  if (typeof widthValue === 'string' && widthValue.endsWith('%%'))
    width = Math.max(0, width - (anchorX - parentRect.x));
  if (typeof heightValue === 'string' && heightValue.endsWith('%%'))
    height = Math.max(0, height - (anchorY - parentRect.y));
  const inferWidth = !(typeof widthValue === 'string' && widthValue.endsWith('%%'));
  const inferHeight = !(typeof heightValue === 'string' && heightValue.endsWith('%%'));
  // Native negative extents specify an inset from the parent's far edge.
  if (width < 0) width = Math.max(0, parentRect.width - localX + width);
  if (height < 0) height = Math.max(0, parentRect.height - localY + height);
  const explicitlyVisible =
    explicitElementVisibility(definition, scenario, rowValues) ??
    context.nativeVisibility.get(definition.id);
  const unresolvedVisibilityReason = context.unresolvedElementVisibility.get(definition.name);
  const parentSceneElement =
    parentInstanceId === undefined ? undefined : context.instancesById.get(parentInstanceId);
  const parentUnresolvedVisibility =
    parentSceneElement?.visibilityStatus === 'unresolved'
      ? parentSceneElement.visibilityStatusReason
      : undefined;
  const dropdown =
    definition.parentId === undefined ? undefined : context.elementsById.get(definition.parentId);
  const sourceVisible = declaredVisibility(
    definition.attributes,
    !expandedWindow ||
      depth === 0 ||
      visibilityValue(
        rowValues?.[`${dropdown?.name}.expanded`] ?? scenario.values[`${dropdown?.name}.expanded`],
      ) === true,
  );
  if (expandedWindow)
    addFidelity(
      fidelity,
      'modelled',
      'native_dropdown',
      'Dropdown expansion is closed by default; bind <dropdown>.expanded or explicit panel visibility to show its settled position.',
      definition,
    );
  const resolveVisibleAppearance = inheritedVisible && (explicitlyVisible ?? sourceVisible);
  const scriptedEnabled =
    rowValues?.[`${definition.name}.enabled`] ??
    scenario.values[`${definition.name}.enabled`] ??
    scenario.scriptedGui[`${definition.name}.enabled`] ??
    context.constantElementEnabled[definition.name] ??
    scalarBoolean(property(definition.attributes, 'enabled'));
  const unresolvedEnabledReason = context.unresolvedElementEnabled.get(definition.name);
  const explicitEnabled =
    rowValues?.[`${definition.name}.enabled`] ??
    scenario.values[`${definition.name}.enabled`] ??
    scenario.scriptedGui[`${definition.name}.enabled`];
  const enablementUnresolved =
    unresolvedEnabledReason !== undefined && typeof explicitEnabled !== 'boolean';
  const requestedState = scenario.elementStates[definition.name] ?? scenario.state;
  const state: GuiPreviewState = scriptedEnabled === false ? 'disabled' : requestedState;
  const backgroundValue = property(definition.attributes, 'background');
  const backgrounds = (Array.isArray(backgroundValue) ? backgroundValue : [backgroundValue])
    .map(objectProperty)
    .filter((value): value is Record<string, GuiPropertyValue> => value !== undefined);
  const scriptedImage =
    rowValues?.[`${definition.name}.image`] ??
    rowValues?.[definition.name] ??
    scenario.values[`${definition.name}.image`] ??
    scenario.values[definition.name] ??
    scenario.scriptedGui[`${definition.name}.image`] ??
    scenario.scriptedGui[definition.name];
  const spriteName =
    (typeof scriptedImage === 'string' && scriptedImage.length > 0 ? scriptedImage : undefined) ??
    scalarString(property(definition.attributes, 'spriteType', 'quadTextureSprite'));
  const spriteDefinition =
    spriteName === undefined ? undefined : context.spritesByName.get(spriteName.toLowerCase());
  let sprite: GuiSceneElement['sprite'];
  let secondarySprite: GuiSceneElement['secondarySprite'];
  let spriteRenderMode: GuiSceneElement['spriteRenderMode'];
  let spriteShader: GuiSceneElement['spriteShader'];
  let progressShader: GuiSceneElement['progressShader'];
  let progressColours: GuiSceneElement['progressColours'];
  let pieSlices: GuiSceneElement['pieSlices'];
  const countryFlag = dynamicCountryFlag(
    definition.name,
    context.countryFlagProperties.get(definition.name),
    scenario,
    rowValues,
  );
  if (countryFlag !== undefined && resolveVisibleAppearance) {
    sprite = await catalog.loadCountryFlag(
      countryFlag.tag,
      spriteDefinition,
      countryFlag.ideology,
      spriteName,
    );
    spriteRenderMode = 'stretch';
    if (sprite.supported) {
      if (width === 0 && inferWidth) width = sprite.width * scale;
      if (height === 0 && inferHeight) height = sprite.height * scale;
      addFidelity(
        fidelity,
        'modelled',
        'dynamic_country_flag',
        `${definition.name} resolved the ${countryFlag.tag} flag from scenario country context.`,
        definition,
      );
    } else {
      addFidelity(
        fidelity,
        'missing',
        'dynamic_country_flag',
        sprite.reason ?? `Country flag ${countryFlag.tag} could not be rendered.`,
        definition,
      );
      diagnostics.push(
        diagnostic(
          'GUI_COUNTRY_FLAG_MISSING',
          'warning',
          sprite.reason ?? `Country flag ${countryFlag.tag} could not be rendered.`,
          definition,
        ),
      );
    }
  } else if (spriteName !== undefined && spriteDefinition === undefined) {
    const partialInventory = context.graph.edges.some(
      (edge) =>
        edge.kind === 'uses_sprite' &&
        edge.from === definition.id &&
        !edge.resolved &&
        edge.partialInventory === true,
    );
    addFidelity(
      fidelity,
      'missing',
      'spriteType',
      `Sprite ${spriteName} is not defined.`,
      definition,
    );
    diagnostics.push(
      diagnostic(
        partialInventory ? 'GUI_REFERENCE_UNRESOLVED_PARTIAL' : 'GUI_SPRITE_MISSING',
        partialInventory ? 'warning' : 'error',
        partialInventory
          ? `The partial GUI inventory cannot resolve sprite ${spriteName} for ${definition.name}; a skipped source could define it.`
          : `Element ${definition.name} references missing sprite ${spriteName}.`,
        definition,
      ),
    );
  } else if (spriteDefinition?.spriteType.toLowerCase() === 'piecharttype') {
    spriteRenderMode = 'piechart';
    const given =
      rowValues?.[`${definition.name}.shares`] ?? scenario.values[`${definition.name}.shares`];
    pieSlices = pieChartSlices(spriteDefinition.pieColours, given);
    const placeholder = pieSlices === undefined;
    pieSlices ??= pieChartSlices(spriteDefinition.pieColours, undefined, true)!;
    const message = placeholder
      ? `${definition.name} is a pie chart without scenario shares; an even placeholder split is drawn. Set values "${definition.name}.shares" to a list such as "60,30,10".`
      : `${definition.name} draws the scenario shares; slice order, start angle and any engine colours are placeholders.`;
    addFidelity(fidelity, 'approximated', 'pie_chart', message, definition);
    if (placeholder && resolveVisibleAppearance)
      diagnostics.push(diagnostic('GUI_PIE_CHART_PLACEHOLDER', 'info', message, definition));
  } else if (spriteDefinition !== undefined && resolveVisibleAppearance) {
    const partialAppearance: string[] = [];
    const spriteType = spriteDefinition.spriteType.toLowerCase();
    spriteRenderMode =
      spriteType === 'corneredtilespritetype'
        ? 'cornered-tile'
        : spriteType === 'progressbartype'
          ? 'progressbar'
          : spriteType === 'maskedshieldtype'
            ? 'masked-shield'
            : 'stretch';
    const colourProgress =
      spriteRenderMode === 'progressbar' &&
      spriteDefinition.texturePath === undefined &&
      spriteDefinition.texturePath2 === undefined &&
      spriteDefinition.primaryColour !== undefined &&
      spriteDefinition.secondaryColour !== undefined;
    if (colourProgress) {
      progressColours = {
        first: spriteDefinition.primaryColour!,
        second: spriteDefinition.secondaryColour!,
      };
      if (width === 0 && inferWidth) width = (spriteDefinition.declaredSize?.width ?? 0) * scale;
      if (height === 0 && inferHeight)
        height = (spriteDefinition.declaredSize?.height ?? 0) * scale;
    }
    if (spriteDefinition.effectFile !== undefined && spriteRenderMode === 'progressbar') {
      const shader = catalog.progressShader(spriteDefinition, colourProgress ? 'Color' : 'Texture');
      if (shader.supported) {
        progressShader = shader.shader;
        addFidelity(
          fidelity,
          'modelled',
          'progress_shader_threshold',
          `${progressShader.sourcePath} :: ${progressShader.entryPoint} selects one of two ${colourProgress ? 'colours' : 'textures'} at the supplied progress.`,
          definition,
        );
      } else {
        const detail = `Effect ${spriteDefinition.effectFile}: ${shader.reason}`;
        addFidelity(fidelity, 'unsupported', 'effectFile', detail, definition);
        partialAppearance.push(detail);
      }
    } else if (spriteDefinition.effectFile !== undefined) {
      const pressed =
        rowValues?.[`${definition.name}.pressed`] ?? scenario.values[`${definition.name}.pressed`];
      const effect =
        state === 'disabled' || state === 'locked'
          ? 'Disable'
          : pressed === true
            ? 'Down'
            : state === 'hover'
              ? 'Over'
              : 'Up';
      const elapsed =
        rowValues?.[`${definition.name}.stateTimeSeconds`] ??
        scenario.values[`${definition.name}.stateTimeSeconds`] ??
        scenario.animationTimeSeconds;
      const shader = catalog.spriteShader(spriteDefinition, effect, {
        time:
          typeof elapsed === 'number'
            ? Math.max(0, Math.min(86_400, elapsed))
            : scenario.animationTimeSeconds,
        animationTime: 0,
      });
      if (shader.supported) {
        spriteShader = shader.shader;
        addFidelity(
          fidelity,
          'modelled',
          'sprite_shader_colour',
          `${spriteShader.sourcePath} :: ${spriteShader.entryPoint} supplies the ${effect} colour transform.`,
          definition,
        );
      } else {
        const detail = `Effect ${spriteDefinition.effectFile}: ${shader.reason}`;
        addFidelity(fidelity, 'unsupported', 'effectFile', detail, definition);
        partialAppearance.push(detail);
      }
    }
    if (partialAppearance.length > 0)
      diagnostics.push(
        diagnostic(
          'GUI_SPRITE_RENDER_PARTIAL',
          'warning',
          `Element ${definition.name} has a partial sprite appearance: ${partialAppearance.join(' ')}`,
          definition,
        ),
      );
    const frame = frameFor(definition, spriteDefinition, scenario, rowValues, state);
    sprite = await catalog.loadSpriteFrame(spriteDefinition, frame);
    if (spriteDefinition.texturePath2 !== undefined)
      secondarySprite = await catalog.loadSecondarySpriteFrame(spriteDefinition, frame);
    if (colourProgress) {
      addFidelity(
        fidelity,
        partialAppearance.length === 0 ? 'modelled' : 'approximated',
        'progressbar_composition',
        `Progress bar ${spriteDefinition.name} uses its declared primary and secondary colours without a texture.`,
        definition,
      );
    } else if (!sprite?.supported) {
      addFidelity(
        fidelity,
        'unsupported',
        'texture',
        sprite?.reason ?? `Sprite ${spriteDefinition.name} has no texture.`,
        definition,
      );
      diagnostics.push(
        diagnostic(
          'GUI_TEXTURE_UNSUPPORTED',
          'warning',
          sprite?.reason ?? `Sprite ${spriteDefinition.name} has no texture.`,
          definition,
        ),
      );
    } else {
      // A cornered tile sprite is drawn at the size its .gfx declares, not its texture's size.
      const spriteSize =
        spriteDefinition.spriteType.toLowerCase() === 'corneredtilespritetype'
          ? spriteDefinition.declaredSize
          : undefined;
      if (width === 0 && inferWidth) width = (spriteSize?.width ?? sprite.width) * scale;
      if (height === 0 && inferHeight) height = (spriteSize?.height ?? sprite.height) * scale;
      if (sprite.rounding !== undefined)
        addFidelity(
          fidelity,
          'approximated',
          'sprite_frame_rounding',
          `${spriteDefinition.name}: ${sprite.rounding}`,
          definition,
        );
      addFidelity(
        fidelity,
        partialAppearance.length === 0 ? 'modelled' : 'approximated',
        'sprite_frame',
        partialAppearance.length === 0
          ? `${spriteDefinition.name} frame ${sprite.frame + 1}/${sprite.frameCount}`
          : `${spriteDefinition.name} frame ${sprite.frame + 1}/${sprite.frameCount} shows only the primary resolved texture; additional sprite semantics are omitted.`,
        definition,
      );
      if (spriteRenderMode === 'cornered-tile')
        addFidelity(
          fidelity,
          spriteDefinition.borderSize === undefined ? 'approximated' : 'modelled',
          'cornered_tile_composition',
          spriteDefinition.borderSize === undefined
            ? `${spriteDefinition.name} has no borderSize, so the full texture fills the element.`
            : `${spriteDefinition.name} uses fixed corners and edges with a ${spriteDefinition.borderSize.width}x${spriteDefinition.borderSize.height} source border${spriteDefinition.tilingCenter === true ? ' and a tiled center' : ''}.`,
          definition,
        );
      if (spriteRenderMode === 'progressbar' || spriteRenderMode === 'masked-shield') {
        const detail =
          secondarySprite?.supported === true
            ? `Primary and secondary textures for ${spriteDefinition.name} are composited.`
            : `Secondary texture for ${spriteDefinition.name} could not be rendered.`;
        addFidelity(
          fidelity,
          secondarySprite?.supported === true ? 'modelled' : 'missing',
          spriteRenderMode === 'progressbar'
            ? 'progressbar_composition'
            : 'masked_shield_composition',
          detail,
          definition,
        );
        if (secondarySprite !== undefined && !secondarySprite.supported)
          diagnostics.push(
            diagnostic(
              'GUI_SECONDARY_TEXTURE_UNSUPPORTED',
              'warning',
              secondarySprite.reason ?? detail,
              definition,
            ),
          );
      }
      if (spriteDefinition.frameAnimated) {
        addFidelity(
          fidelity,
          spriteDefinition.looping === undefined ? 'approximated' : 'modelled',
          'animation_looping',
          spriteDefinition.looping === false
            ? 'Animation stops on its final frame.'
            : spriteDefinition.looping === true
              ? `Animation loops with a ${spriteDefinition.pauseOnLoop ?? 0}s end pause.`
              : 'Animation uses the renderer looping default because the source omits looping.',
          definition,
        );
        addFidelity(
          fidelity,
          spriteDefinition.playOnShow === undefined ? 'approximated' : 'modelled',
          'animation_clock',
          spriteDefinition.playOnShow === true
            ? 'Animation samples time since the element became visible.'
            : spriteDefinition.playOnShow === false
              ? 'Animation samples the global scenario clock.'
              : 'Animation uses the global scenario clock because the source omits play_on_show.',
          definition,
        );
      }
    }
  }
  if (typeof scriptedImage === 'string' && scriptedImage.length > 0)
    addFidelity(
      fidelity,
      'modelled',
      'scripted_gui_image',
      `Scenario property selected ${scriptedImage} for ${definition.name}.`,
      definition,
    );
  if (typeof scriptedX === 'number' || typeof scriptedY === 'number')
    addFidelity(
      fidelity,
      'modelled',
      'scripted_gui_position',
      `Scenario properties positioned ${definition.name} at ${localX},${localY} before anchoring.`,
      definition,
    );

  const rawButtonText = scalarString(property(definition.attributes, 'buttonText'));
  const overrideText =
    rowValues?.[`${definition.name}.text`] ??
    scenario.values[`${definition.name}.text`] ??
    scenario.scriptedGui[`${definition.name}.text`];
  const rawText =
    (typeof overrideText === 'string' || typeof overrideText === 'number'
      ? String(overrideText)
      : undefined) ??
    scalarString(property(definition.attributes, 'text', 'context_aware_text')) ??
    rawButtonText;
  const embeddedButtonText =
    rawText !== undefined &&
    (rawButtonText !== undefined || definition.elementType.toLowerCase().includes('button'));
  let text: GuiTextLayout | undefined;
  if (rawText !== undefined && rawText.length > 0 && resolveVisibleAppearance) {
    const resolved = resolveTokenText(rawText, scenario, context.localisation, rowValues);
    let displayText = resolved.text;
    const state = scenario.elementStates[definition.name] ?? scenario.state;
    if (state === 'long-text') displayText = `${displayText} — ${displayText} — ${displayText}`;
    if (state === 'missing-localisation') displayText = `\u00a7R${rawText}_MISSING\u00a7!`;
    const fontName = scalarString(property(definition.attributes, 'font', 'buttonFont'));
    const fontDefinition = fontName === undefined ? undefined : catalog.fontDefinition(fontName);
    const textColours = { ...context.graph.textColours, ...fontDefinition?.textColours };
    // `text_color_code` names the box's base colour with the same codes as in-text § markup;
    // an unknown code leaves the font's own colour.
    const colourCode = scalarString(property(definition.attributes, 'text_color_code'));
    const baseColour =
      (colourCode === undefined
        ? undefined
        : (textColours[colourCode] ?? hoi4TextColours[colourCode])) ?? fontDefinition?.colour;
    const format = textFormat(definition.attributes);
    if (format.repeated)
      context.diagnostics.push(
        diagnostic(
          'GUI_KEY_REPEATED',
          'warning',
          `${definition.elementType} ${definition.name} writes format more than once. The preview uses the last value, ${format.value ?? 'unreadable'}. Keep one.`,
          definition,
        ),
      );
    const visibleText = visibleHoiText(displayText, textColours);
    displayText = visibleText.text;
    context.work.admitText(displayText, `GUI text for ${definition.name}`);
    const resolvedFontMetrics = catalog.resolvedFontMetrics(fontName);
    const explicitFontSize = scalarNumber(property(definition.attributes, 'fontSize'), 16);
    const fontSize =
      explicitFontSize ??
      resolvedFontMetrics.nativeSize ??
      context.catalog.fontDefinition(fontName ?? '')?.size ??
      16;
    const resolvedInlineIcons = new Map<string, ResolvedInlineIcon>();
    for (const inlineIcon of visibleText.inlineIcons) {
      const candidates = textIconSpriteCandidates(inlineIcon.token);
      const iconDefinition = candidates
        .map((candidate) => context.spritesByName.get(candidate.toLowerCase()))
        .find((candidate) => candidate !== undefined);
      const iconHeight = fontSize * scale;
      const iconSprite =
        iconDefinition === undefined ? undefined : await catalog.loadSpriteFrame(iconDefinition, 0);
      const iconWidth =
        iconSprite?.supported === true && iconSprite.height > 0
          ? iconHeight * (iconSprite.width / iconSprite.height)
          : iconHeight;
      const spriteName = iconDefinition?.name ?? candidates[0]!;
      resolvedInlineIcons.set(inlineIcon.marker, {
        marker: inlineIcon.marker,
        token: inlineIcon.token,
        spriteName,
        width: iconWidth,
        height: iconHeight,
        ...(iconSprite === undefined ? {} : { sprite: iconSprite }),
      });
      if (iconSprite?.supported === true)
        addFidelity(
          fidelity,
          'modelled',
          'inline_text_icon',
          `Localisation icon £${inlineIcon.token} uses ${spriteName}.`,
          definition,
        );
      else {
        addFidelity(
          fidelity,
          'missing',
          'inline_text_icon',
          iconSprite?.reason ?? `No sprite resolves localisation icon £${inlineIcon.token}.`,
          definition,
        );
        diagnostics.push(
          diagnostic(
            'GUI_TEXT_ICON_MISSING',
            'warning',
            iconSprite?.reason ?? `No sprite resolves localisation icon £${inlineIcon.token}.`,
            definition,
          ),
        );
      }
    }
    const declaredMaxWidth = scaledNumber(
      property(definition.attributes, 'maxWidth'),
      parentRect.width,
      scale,
    );
    const declaredMaxHeight = scaledNumber(
      property(definition.attributes, 'maxHeight'),
      parentRect.height,
      scale,
    );
    if (width === 0 && inferWidth && declaredMaxWidth !== undefined) width = declaredMaxWidth;
    if (width === 0 && inferWidth && /textbox/iu.test(definition.elementType))
      width = nativeTextBoxWidth * scale;
    const inferredTextHeight = height === 0 && inferHeight;
    if (inferredTextHeight && declaredMaxHeight !== undefined) height = declaredMaxHeight;
    const maxWidth = declaredMaxWidth ?? width;
    const wrapped = wrapText(
      catalog,
      fontName,
      displayText,
      visibleText.colours,
      fontSize * scale,
      scalarBoolean(property(definition.attributes, 'multiline')) === false ? 0 : maxWidth,
      context.work,
      resolvedInlineIcons,
    );
    // Native maxHeight text boxes retain at least one font line. Explicit size
    // rectangles and inherited parent clipping still constrain their pixels.
    if (inferredTextHeight && declaredMaxHeight !== undefined && height < wrapped.lineHeight) {
      height = wrapped.lineHeight;
      addFidelity(
        fidelity,
        'approximated',
        'text_minimum_line_height',
        'An inferred maxHeight smaller than one font line retains the first line; this native layout convention has no engine capture in this scenario.',
        definition,
      );
    }
    const glyphLines: GuiTextGlyphLine[] = [];
    const inlineIcons: GuiTextInlineIcon[] = [];
    for (const [lineIndex, line] of wrapped.lines.entries()) {
      const shaped = await shapeTextWithInlineIcons(
        catalog,
        fontName,
        line,
        fontSize * scale,
        lineIndex,
        resolvedInlineIcons,
      );
      glyphLines.push(shaped.glyphLine);
      inlineIcons.push(...shaped.icons);
    }
    const colourRuns = visibleText.hasColourMarkup
      ? wrapped.lines.map((line, index) =>
          colourRunsForLine(
            catalog,
            fontName,
            line,
            wrapped.colourLines[index] ?? [],
            fontSize * scale,
            context.work,
            resolvedInlineIcons,
            baseColour ?? defaultTextColour,
          ),
        )
      : undefined;
    const maximumLineWidth = wrapped.widths.reduce((maximum, value) => Math.max(maximum, value), 0);
    if (width === 0 && inferWidth) width = maximumLineWidth;
    if (height === 0 && inferHeight) height = wrapped.lines.length * wrapped.lineHeight;
    const measuredWidth = maximumLineWidth;
    const measuredHeight = wrapped.lines.length * wrapped.lineHeight;
    text = {
      text: displayText,
      lines: wrapped.lines,
      lineWidths: wrapped.widths,
      lineHeight: wrapped.lineHeight,
      fontSize: fontSize * scale,
      measuredWidth,
      measuredHeight,
      metricSource: wrapped.metricSource,
      ...alignment(definition.attributes, embeddedButtonText),
      ...(fontName === undefined ? {} : { fontName }),
      ...(baseColour === undefined ? {} : { colour: baseColour }),
      ...(fontDefinition?.borderColour === undefined
        ? {}
        : { borderColour: fontDefinition.borderColour }),
      glyphLines,
      overflowX: width > 0 && measuredWidth > width + 0.01,
      overflowY: height > 0 && measuredHeight > height + 0.01,
      fixedSize: scalarBoolean(property(definition.attributes, 'fixedsize')) ?? false,
      unresolvedTokens: resolved.unresolved,
      ...(colourRuns === undefined ? {} : { colourRuns }),
      ...(inlineIcons.length === 0 ? {} : { inlineIcons }),
    };
    if (wrapped.metricSource === 'approximation')
      addFidelity(
        fidelity,
        'approximated',
        'font_metrics',
        `No supplied font metrics for ${fontName ?? '<default>'}.`,
        definition,
      );
    else
      addFidelity(
        fidelity,
        'modelled',
        'font_metrics',
        `${wrapped.metricSource} metrics for ${fontName ?? '<default>'}.`,
        definition,
      );
    if (fontDefinition?.colour !== undefined || fontDefinition?.borderColour !== undefined)
      addFidelity(
        fidelity,
        'modelled',
        'font_definition_style',
        `Font ${fontDefinition.name} uses its declared face and colour styling.`,
        definition,
      );
    const missingGlyphs = [
      ...new Set([...wrapped.missingGlyphs, ...glyphLines.flatMap((line) => line.missingGlyphs)]),
    ].slice(0, GUI_TEXT_MAX_MISSING_GLYPH_SAMPLES);
    if (missingGlyphs.length > 0)
      addFidelity(
        fidelity,
        'missing',
        'font_glyphs',
        `Missing glyphs: ${missingGlyphs.join(', ')}.`,
        definition,
      );
    const glyphSources = [...new Set(glyphLines.map(({ source }) => source))];
    const glyphsModelled =
      glyphSources.every((source) => source === 'fontkit-path' || source === 'bmfont-atlas') &&
      glyphLines.every(({ baselineModelled }) => baselineModelled);
    addFidelity(
      fidelity,
      glyphsModelled ? 'modelled' : 'approximated',
      'font_glyph_rendering',
      glyphsModelled
        ? `Deterministic ${glyphSources.join('/')} glyphs from scanned font assets.`
        : 'Deterministic project font paths substitute for unavailable workspace glyph data.',
      definition,
    );
    if (resolvedFontMetrics.source === 'bmfont')
      addFidelity(
        fidelity,
        resolvedFontMetrics.baselineModelled ? 'modelled' : 'approximated',
        'font_native_metrics',
        `BMFont native size ${resolvedFontMetrics.nativeSize}, line height ${resolvedFontMetrics.nativeLineHeight}, and baseline ${resolvedFontMetrics.nativeBaseline}${explicitFontSize === undefined ? ' determine this element layout' : ' are scaled to the element fontSize'}.`,
        definition,
      );
    if (resolved.missingLocalisation && overrideText === undefined)
      addFidelity(
        fidelity,
        'missing',
        'localisation',
        `No ${scenario.language} localisation for ${rawText}.`,
        definition,
      );
    if (resolved.unresolved.length > 0)
      addFidelity(
        fidelity,
        'unresolved',
        'dynamic_text',
        `Unresolved tokens: ${resolved.unresolved.join(', ')}.`,
        definition,
      );
  }

  let x = anchorX;
  let y = anchorY;
  const centerPosition = scalarBoolean(property(definition.attributes, 'centerposition')) ?? false;
  const origoAxes = centerPosition
    ? { horizontal: 'center' as const, vertical: 'center' as const }
    : anchorAxes(origo);
  if (origoAxes.horizontal === 'center') {
    x -= width / 2;
  } else if (origoAxes.horizontal === 'right') x -= width;
  if (origoAxes.vertical === 'center') y -= height / 2;
  else if (origoAxes.vertical === 'bottom') y -= height;
  // The engine places a pie chart by the top centre of its circle; `size` is the radius. The
  // base game's overlay rings sit on these circles.
  if (pieSlices !== undefined) {
    width = height = (spriteDefinition?.pieRadius ?? 0) * 2 * scale;
    x = anchorX - width / 2;
    y = anchorY;
  }
  const unclippedRect = { x, y, width: Math.max(0, width), height: Math.max(0, height) };
  // A button's `size` is its click area. The game draws a plain sprite at its frame size; only a
  // cornered tile sprite is built to the size.
  const spriteRect =
    /^(?:gui)?buttontype$/iu.test(definition.elementType) &&
    definition.sourceOwnerId === undefined &&
    spriteRenderMode === 'stretch' &&
    countryFlag === undefined &&
    sprite?.supported === true &&
    (sprite.width * scale !== unclippedRect.width || sprite.height * scale !== unclippedRect.height)
      ? { x, y, width: sprite.width * scale, height: sprite.height * scale }
      : undefined;
  let scrollbars = attachedScrollbars(definition, context);
  const ownClipping =
    scalarBoolean(property(definition.attributes, 'clipping')) ??
    ((backgrounds.length > 0 || scrollbars.length > 0) &&
      /(?:containerwindow|windowtype|expandedwindow)/iu.test(definition.elementType));
  if (scrollbars.length > 0 && (!ownClipping || width <= 0 || height <= 0)) {
    diagnostics.push(
      diagnostic(
        'GUI_SCROLLBAR_CONTAINER_BOUNDARY_MISSING',
        'warning',
        `Container ${definition.name} needs a positive-sized clipping boundary for attached scrolling.`,
        definition,
      ),
    );
    addFidelity(
      fidelity,
      'unsupported',
      'attached_scrollbar',
      'The container has no active clipping boundary.',
      definition,
    );
    scrollbars = [];
  }
  const margin =
    scrollbars.length === 0 ? undefined : objectProperty(property(definition.attributes, 'margin'));
  const inset = (name: string, reference: number) =>
    Math.max(
      0,
      Math.min(
        reference,
        scaledNumber(margin === undefined ? undefined : property(margin, name), reference, scale) ??
          0,
      ),
    );
  const left = inset('left', unclippedRect.width);
  const top = inset('top', unclippedRect.height);
  const contentRect = {
    x: x + left,
    y: y + top,
    width: Math.max(0, unclippedRect.width - left - inset('right', unclippedRect.width)),
    height: Math.max(0, unclippedRect.height - top - inset('bottom', unclippedRect.height)),
  };
  const scrollOffset =
    scrollbars.length > 0
      ? 0
      : (scenario.scrollOffsets[`${definition.name}${instanceSuffix}`] ??
          scenario.scrollOffsets[`${definition.name}${legacyRowSuffix(instanceSuffix)}`] ??
          scenario.scrollOffsets[definition.name] ??
          scenario.scrollOffsets[definition.id] ??
          0) * scale;
  const availableClip =
    inheritedClip === undefined ? unclippedRect : rectIntersection(inheritedClip, unclippedRect);
  const clipRect = inheritedClip;
  const clipped =
    clipRect !== undefined &&
    (availableClip === undefined || !equalRect(unclippedRect, availableClip));
  const visible =
    resolveVisibleAppearance && (availableClip !== undefined || inheritedClip === undefined);
  const visibilityStatusReason =
    explicitlyVisible === false
      ? undefined
      : (parentUnresolvedVisibility ??
        (inheritedVisible && explicitlyVisible === undefined
          ? unresolvedVisibilityReason
          : undefined));
  const clickThrough =
    scalarBoolean(
      property(definition.attributes, 'clickThrough', 'alwaystransparent', 'allwaystransparent'),
    ) ?? false;
  const interactive = clickableTypes.test(definition.elementType);
  const interactionBlock = !interactive
    ? undefined
    : clickThrough
      ? ('click_through' as const)
      : scriptedEnabled === false
        ? ('scripted_enabled_false' as const)
        : requestedState === 'disabled' || requestedState === 'locked'
          ? ('scenario_state' as const)
          : undefined;
  const disabledReason = interactive && !visible ? 'hidden' : interactionBlock;
  const visibilityStatus =
    availableClip === undefined && inheritedClip !== undefined
      ? ('hidden' as const)
      : visibilityStatusReason !== undefined
        ? ('unresolved' as const)
        : visible
          ? ('shown' as const)
          : ('hidden' as const);
  const enablement =
    interactionBlock !== undefined
      ? ('disabled' as const)
      : visibilityStatus === 'unresolved' || enablementUnresolved
        ? ('unresolved' as const)
        : disabledReason === undefined
          ? ('enabled' as const)
          : ('disabled' as const);
  const clickable = interactive && enablement === 'enabled';
  const visibilityReason = visible
    ? 'visible'
    : !inheritedVisible
      ? 'parent_hidden'
      : explicitlyVisible === false
        ? 'visibility_false'
        : 'outside_clip';
  let progressRatio: number | undefined;
  if (/progressbar/iu.test(definition.elementType) || spriteRenderMode === 'progressbar') {
    const minimum = scalarNumber(property(definition.attributes, 'minValue'), 1) ?? 0;
    const maximum = scalarNumber(property(definition.attributes, 'maxValue'), 1) ?? 100;
    const startValueToken = scalarString(property(definition.attributes, 'startValue'));
    const shortStartValueToken = startValueToken?.slice(startValueToken.lastIndexOf('.') + 1);
    const scriptedValue =
      rowValues?.[definition.name] ??
      scenario.values[definition.name] ??
      (startValueToken === undefined ? undefined : scenario.values[startValueToken]) ??
      (shortStartValueToken === undefined ? undefined : scenario.values[shortStartValueToken]) ??
      (startValueToken === undefined ? undefined : scenario.variables[startValueToken]) ??
      (shortStartValueToken === undefined ? undefined : scenario.variables[shortStartValueToken]) ??
      scenario.scriptedGui[definition.name];
    let value =
      typeof scriptedValue === 'number'
        ? scriptedValue
        : (scalarNumber(property(definition.attributes, 'startValue'), maximum) ?? minimum);
    if (state === 'minimum-value') value = minimum;
    if (state === 'maximum-value' || state === 'completed') value = maximum;
    progressRatio =
      maximum === minimum ? 0 : Math.max(0, Math.min(1, (value - minimum) / (maximum - minimum)));
    const explicitProgress =
      rowValues?.[`${definition.name}.progress`] ??
      scenario.values[`${definition.name}.progress`] ??
      scenario.scriptedGui[`${definition.name}.progress`];
    if (typeof explicitProgress === 'number')
      progressRatio = Math.max(0, Math.min(1, explicitProgress));
  }
  const sceneElement: GuiSceneElement = {
    id: instanceId,
    sourceId: definition.sourceOwnerId ?? definition.id,
    name: definition.name,
    elementType: definition.elementType,
    ...(parentInstanceId === undefined
      ? definition.parentId === undefined
        ? {}
        : {
            parentId:
              instanceSuffix.length === 0
                ? definition.parentId
                : `${definition.parentId}${instanceSuffix}`,
          }
      : { parentId: parentInstanceId }),
    depth,
    zIndex: context.output.length,
    visible,
    visibilityReason,
    visibilityStatus,
    ...(visibilityStatusReason === undefined ? {} : { visibilityStatusReason }),
    clickable,
    ...(interactive ? { enablement } : {}),
    ...(interactive && enablementUnresolved ? { enablementReason: unresolvedEnabledReason } : {}),
    ...(disabledReason === undefined ? {} : { disabledReason }),
    clickThrough,
    rect: availableClip ?? { x: unclippedRect.x, y: unclippedRect.y, width: 0, height: 0 },
    unclippedRect,
    ...(clipRect === undefined ? {} : { clipRect }),
    clipped,
    scale,
    state,
    ...(progressRatio === undefined ? {} : { progressRatio }),
    ...(sprite === undefined ? {} : { sprite }),
    ...(secondarySprite === undefined ? {} : { secondarySprite }),
    ...(spriteRenderMode === undefined ? {} : { spriteRenderMode }),
    ...(pieSlices === undefined ? {} : { pieSlices }),
    ...(spriteRect === undefined ? {} : { spriteRect }),
    ...(spriteShader === undefined ? {} : { spriteShader }),
    ...(progressShader === undefined ? {} : { progressShader }),
    ...(progressColours === undefined ? {} : { progressColours }),
    ...(spriteDefinition?.borderSize === undefined
      ? {}
      : { spriteBorderSize: spriteDefinition.borderSize }),
    ...(spriteDefinition?.tilingCenter === undefined
      ? {}
      : { spriteTilingCenter: spriteDefinition.tilingCenter }),
    ...(spriteDefinition === undefined
      ? {}
      : { progressHorizontal: spriteDefinition.horizontal ?? true }),
    ...(text === undefined ? {} : { text }),
    sourcePath: definition.sourcePath,
    ...(definition.location === undefined ? {} : { location: definition.location }),
    unsupportedAttributes: definition.unsupportedAttributes,
    ...(rowIndex === undefined ? {} : { rowIndex }),
  };
  context.output.push(sceneElement);
  context.instancesById.set(instanceId, sceneElement);
  context.geometry.set(instanceId, {
    appearanceVisible: resolveVisibleAppearance,
    ...(interactionBlock === undefined ? {} : { interactionBlock }),
    clipChain,
    contentRect,
    measuredRect: unclippedRect,
  });
  for (const [index, attributes] of backgrounds.entries()) {
    const backgroundSprite = scalarString(property(attributes, 'spriteType', 'quadTextureSprite'));
    const nativeSprite =
      backgroundSprite === undefined
        ? undefined
        : context.spritesByName.get(backgroundSprite.toLowerCase());
    const tiled = nativeSprite?.spriteType.toLowerCase() === 'corneredtilespritetype';
    const backgroundDefinition: GuiElementDefinition = {
      ...definition,
      id: `${definition.id}:background-${index}`,
      sourceOwnerId: definition.sourceOwnerId ?? definition.id,
      name: scalarString(property(attributes, 'name')) ?? `${definition.name}_background_${index}`,
      elementType: 'background',
      parentId: definition.id,
      childIds: [],
      attributes: {
        ...attributes,
        ...(tiled && property(attributes, 'size') === undefined
          ? { size: { width: width / scale, height: height / scale } }
          : {}),
        alwaystransparent: true,
      },
      unsupportedAttributes: Object.keys(attributes).filter(
        (key) => guiElementAttributeFidelity(key) === 'unsupported',
      ),
    };
    await layoutElement(
      backgroundDefinition,
      unclippedRect,
      inheritedClip,
      scale,
      depth + 1,
      context,
      instanceSuffix,
      rowIndex,
      rowValues,
      instanceId,
      'upper_left',
      resolveVisibleAppearance,
      clipChain,
    );
    addFidelity(
      fidelity,
      'modelled',
      'native_background',
      tiled
        ? 'Cornered background fills its container; fixed source borders retain their native size.'
        : 'Fixed background retains its native texture size and local position independently of the container bounds.',
      definition,
    );
  }
  addFidelity(
    fidelity,
    'modelled',
    'nested_offset',
    `Positioned ${definition.name} at ${x},${y} with scale ${scale}.`,
    definition,
  );
  for (const attribute of Object.keys(definition.attributes).sort((left, right) =>
    compareCodeUnits(left, right),
  )) {
    const classification = guiElementAttributeFidelity(attribute, definition.elementType);
    if (classification === 'structural' || classification === 'unsupported') continue;
    addFidelity(
      fidelity,
      classification,
      attribute,
      classification === 'modelled'
        ? 'Parsed and applied by the offline scene model.'
        : 'Parsed and preserved, but intentionally omitted from the offline render.',
      definition,
    );
  }
  if (clipRect !== undefined)
    addFidelity(
      fidelity,
      'modelled',
      'clipping',
      `${definition.name} intersected its inherited clip rectangle.`,
      definition,
    );
  for (const unsupportedAttribute of definition.unsupportedAttributes)
    addFidelity(
      fidelity,
      'unsupported',
      unsupportedAttribute,
      `Parsed and preserved, but not rendered.`,
      definition,
    );

  // The game lays children out inside the margin: a child at x 0 starts at the margin's inner edge.
  // About 100 scrolling containers of the base game place their rows at y 0 under a 13 px margin,
  // and the terrain grid of unitview.gui at y -2; without the move their edges would be cut off.
  const childParentRect = {
    ...unclippedRect,
    x: unclippedRect.x + left,
    y: unclippedRect.y + top - scrollOffset,
  };
  const childClip = ownClipping
    ? inheritedClip === undefined
      ? contentRect
      : (rectIntersection(inheritedClip, contentRect) ?? {
          ...contentRect,
          width: 0,
          height: 0,
        })
    : inheritedClip;
  const childClipChain = ownClipping ? [...clipChain, contentRect] : clipChain;
  const childDefinitions = await scrollbarChildren(
    definition,
    definition.childIds
      .map((id) => context.elementsById.get(id))
      .filter((element): element is GuiElementDefinition => element !== undefined)
      .filter(
        (element) =>
          !/^(?:containerwindowtype|windowtype|expandedwindow)$/iu.test(definition.elementType) ||
          element.elementType.toLowerCase() !== 'extendedscrollbartype',
      )
      .sort(
        (left, right) =>
          Number(context.nativeForeground.has(left.id)) -
            Number(context.nativeForeground.has(right.id)) ||
          (scalarNumber(property(left.attributes, 'priority'), 0) ?? 0) -
            (scalarNumber(property(right.attributes, 'priority'), 0) ?? 0) ||
          left.definitionOrder - right.definitionOrder,
      ),
    unclippedRect,
    scale,
    context,
    rowValues,
  );
  const rowList = rowValues?.[`${definition.name}.list`];
  let rows =
    (typeof rowList === 'string' ? scenario.lists[rowList] : undefined) ??
    scenario.lists[`${definition.name}${instanceSuffix}`] ??
    scenario.lists[`${definition.name}${legacyRowSuffix(instanceSuffix)}`] ??
    scenario.lists[definition.name] ??
    scenario.lists[definition.id];
  rows = rows?.flatMap(repeatedRow);
  if (state === 'empty-list') rows = [];
  if (state === 'full-list' && rows === undefined)
    rows = Array.from({ length: 12 }, (_unused, index) => ({ index }));
  const dynamicList = context.dynamicListsByName.get(definition.name);
  const listElement = /(?:grid|listbox|overlappingelements|positiontype)/iu.test(
    definition.elementType,
  );
  const slotSize = objectProperty(property(definition.attributes, 'slotsize'));
  const slotHeight = scaledNumber(
    slotSize === undefined ? undefined : property(slotSize, 'height', 'y'),
    height,
    scale,
  );
  const slotWidth = scaledNumber(
    slotSize === undefined ? undefined : property(slotSize, 'width', 'x'),
    width,
    scale,
  );
  const spacingValue = objectProperty(property(definition.attributes, 'spacing'));
  const spacingY =
    (scalarNumber(
      spacingValue === undefined
        ? property(definition.attributes, 'spacing')
        : property(spacingValue, 'y'),
      height,
    ) ?? 0) * scale;
  const spacingX =
    (scalarNumber(
      spacingValue === undefined
        ? property(definition.attributes, 'spacing')
        : property(spacingValue, 'x'),
      width,
    ) ?? 0) * scale;
  const maxHorizontal = scalarNumber(property(definition.attributes, 'max_slots_horizontal'), 1);
  const maxVertical = scalarNumber(property(definition.attributes, 'max_slots_vertical'), 1);
  const grid = /grid/iu.test(definition.elementType);
  const singleColumnFlow =
    grid &&
    maxHorizontal === 1 &&
    slotHeight !== undefined &&
    slotHeight <= scale &&
    (maxVertical === undefined || maxVertical <= 0);
  const rowPosition = (index: number, fallbackY: number): { x: number; y: number } => {
    if (!grid || singleColumnFlow || slotWidth === undefined || slotHeight === undefined)
      return { x: 0, y: fallbackY };
    if (maxVertical !== undefined && maxVertical > 0) {
      const rowsPerColumn = Math.max(1, Math.trunc(maxVertical));
      return {
        x: Math.floor(index / rowsPerColumn) * (slotWidth + spacingX),
        y: (index % rowsPerColumn) * (slotHeight + spacingY),
      };
    }
    const fit = Math.max(1, Math.floor((width + spacingX) / Math.max(1, slotWidth + spacingX)));
    const columns =
      maxHorizontal === undefined || maxHorizontal <= 0
        ? fit
        : Math.max(1, Math.min(fit, Math.trunc(maxHorizontal)));
    return {
      x: (index % columns) * (slotWidth + spacingX),
      y: Math.floor(index / columns) * (slotHeight + spacingY),
    };
  };
  const firstChildOutput = context.output.length;
  const rowSuffix = (index: number) => `${instanceSuffix}#list-${definition.id}#row-${index}`;
  if (rows !== undefined && childDefinitions.length > 0 && listElement) {
    let rowY = 0;
    for (const [index, row] of rows.entries()) {
      context.work.spend('scenario list row expansion');
      const offset = rowPosition(index, rowY);
      let rowHeight = 0;
      for (const child of childDefinitions) {
        context.work.spend('scenario list child expansion');
        const childPosition = objectProperty(property(child.attributes, 'position'));
        const originalY =
          scalarNumber(
            childPosition === undefined ? undefined : property(childPosition, 'y'),
            height,
          ) ?? 0;
        const shiftedParent = {
          ...childParentRect,
          x: childParentRect.x + offset.x,
          y: childParentRect.y + offset.y - originalY * scale,
          ...(slotWidth === undefined ? {} : { width: slotWidth }),
          ...(slotHeight === undefined ? {} : { height: slotHeight }),
        };
        await layoutElement(
          child,
          shiftedParent,
          childClip,
          scale,
          depth + 1,
          context,
          rowSuffix(index),
          index,
          row,
          instanceId,
          'upper_left',
          resolveVisibleAppearance,
          childClipChain,
        );
        const rendered = context.instancesById.get(`${child.id}${rowSuffix(index)}`);
        rowHeight = Math.max(rowHeight, rendered?.unclippedRect.height ?? 0);
      }
      rowY += (slotHeight ?? rowHeight) + spacingY;
    }
    addFidelity(
      fidelity,
      'modelled',
      'scroll_rows',
      `Expanded ${rows.length} scenario rows for ${definition.name}.`,
      definition,
    );
  } else if (
    rows !== undefined &&
    listElement &&
    (dynamicList !== undefined ||
      rows.some(({ entryContainer }) => typeof entryContainer === 'string'))
  ) {
    let rowY = 0;
    let renderedRows = 0;
    for (const [index, row] of rows.entries()) {
      context.work.spend('scripted GUI dynamic-list row expansion');
      const explicitTemplate = row.entryContainer;
      const templateName =
        (typeof explicitTemplate === 'string' && explicitTemplate.length > 0
          ? explicitTemplate
          : undefined) ??
        (row.countryScope === true
          ? (dynamicList?.countryScopeEntryContainer ?? dynamicList?.entryContainer)
          : (dynamicList?.entryContainer ?? dynamicList?.countryScopeEntryContainer));
      const candidates =
        templateName === undefined
          ? []
          : (context.elementsByNameCandidates.get(templateName) ?? []);
      const localCandidates = candidates.filter(
        ({ sourcePath }) => sourcePath === definition.sourcePath,
      );
      const localRoots = localCandidates.filter(({ parentId }) => parentId === undefined);
      const template =
        localRoots.length === 1
          ? localRoots[0]
          : localCandidates.length === 1
            ? localCandidates[0]
            : candidates.length === 1
              ? candidates[0]
              : undefined;
      if (template === undefined) {
        diagnostics.push(
          diagnostic(
            'GUI_DYNAMIC_LIST_TEMPLATE_MISSING',
            'error',
            templateName === undefined
              ? `Dynamic list ${definition.name} has no entry container for scenario row ${index}.`
              : `Dynamic list ${definition.name} cannot unambiguously resolve entry container ${templateName}.`,
            definition,
          ),
        );
        continue;
      }
      const templatePosition = objectProperty(property(template.attributes, 'position'));
      const offset = rowPosition(index, rowY);
      const originalX =
        scalarNumber(
          templatePosition === undefined ? undefined : property(templatePosition, 'x'),
          width,
        ) ?? 0;
      const originalY =
        scalarNumber(
          templatePosition === undefined ? undefined : property(templatePosition, 'y'),
          height,
        ) ?? 0;
      const shiftedParent = {
        ...childParentRect,
        x: childParentRect.x + offset.x - originalX * scale,
        y: childParentRect.y + offset.y - originalY * scale,
        ...(slotWidth === undefined ? {} : { width: slotWidth }),
        ...(slotHeight === undefined ? {} : { height: slotHeight }),
      };
      await layoutElement(
        template,
        shiftedParent,
        childClip,
        scale,
        depth + 1,
        context,
        rowSuffix(index),
        index,
        row,
        instanceId,
        'upper_left',
        resolveVisibleAppearance,
        childClipChain,
      );
      const rendered = context.instancesById.get(`${template.id}${rowSuffix(index)}`);
      rowY += Math.max(slotHeight ?? 0, rendered?.unclippedRect.height ?? 0) + spacingY;
      renderedRows += 1;
    }
    addFidelity(
      fidelity,
      renderedRows === rows.length ? 'modelled' : 'missing',
      dynamicList === undefined ? 'native_dynamic_list' : 'scripted_gui_dynamic_list',
      `Expanded ${renderedRows}/${rows.length} scenario rows for ${definition.name} through ${dynamicList === undefined ? 'explicit native' : 'scripted-GUI'} entry containers.`,
      definition,
    );
  } else {
    for (const child of childDefinitions) {
      context.work.spend('nested child expansion');
      await layoutElement(
        child,
        childParentRect,
        childClip,
        scale,
        depth + 1,
        context,
        instanceSuffix,
        rowIndex,
        rowValues,
        instanceId,
        'upper_left',
        resolveVisibleAppearance,
        childClipChain,
      );
    }
  }
  const childOutput = context.output.slice(firstChildOutput);
  context.work.spend('child content measurement', childOutput.length);
  const directChildren = childOutput.filter(
    (child) => child.parentId === instanceId && context.geometry.get(child.id)!.appearanceVisible,
  );
  if (listElement && rows !== undefined) {
    // Declared list bounds remain a minimum even when its runtime row collection is short.
    context.geometry.get(instanceId)!.measuredRect = unionRects([
      unclippedRect,
      ...directChildren.map((child) => child.unclippedRect),
    ]);
  }
  if (scrollbars.length > 0)
    await layoutAttachedScrollbars(
      definition,
      scrollbars,
      sceneElement,
      childOutput,
      context,
      depth,
      scale,
      rowIndex,
      rowValues,
      instanceSuffix,
    );
}

/** Build a deterministic GUI scene from the connected source graph and scenario. */
export async function buildGuiScene(
  graph: GuiSourceGraph,
  scannedFiles: readonly ScannedFile[],
  windowName: string,
  scenario: GuiPreviewScenario,
  catalog = new GuiAssetCatalog(graph, scannedFiles),
): Promise<GuiScene> {
  if (
    graph.nodes.length > GUI_GRAPH_MAX_NODES ||
    graph.edges.length > GUI_GRAPH_MAX_EDGES ||
    graph.elements.length > GUI_GRAPH_MAX_ELEMENTS
  ) {
    throw new ServiceError(
      'GUI_SCENE_GRAPH_BUDGET_BLOCKED',
      'GUI source graph exceeds the fixed scene-construction ceiling',
      {
        nodes: graph.nodes.length,
        maximumNodes: GUI_GRAPH_MAX_NODES,
        edges: graph.edges.length,
        maximumEdges: GUI_GRAPH_MAX_EDGES,
        elements: graph.elements.length,
        maximumElements: GUI_GRAPH_MAX_ELEMENTS,
      },
    );
  }
  assertRenderDimensions(
    scenario.resolution.width,
    scenario.resolution.height,
    'GUI scene resolution',
  );
  const fidelity = emptyFidelityReport();
  const diagnostics: Diagnostic[] = [];
  const elementsById = new Map(graph.elements.map((element) => [element.id, element]));
  const candidates = graph.elements.filter((element) => element.name === windowName);
  const root = candidates.toSorted(
    (left, right) =>
      compareCodeUnits(right.sourcePath, left.sourcePath) ||
      right.definitionOrder - left.definitionOrder,
  )[0];
  const baseScale = scenario.uiScale;
  addFidelity(
    fidelity,
    'modelled',
    'resolution_scale',
    `Pixel dimensions use UI scale ${scenario.uiScale}; resolution changes the viewport and anchors, not the pixel scale.`,
  );
  if (root === undefined) {
    diagnostics.push({
      code: 'GUI_WINDOW_MISSING',
      severity: 'error',
      category: 'reference',
      message: `GUI window ${windowName} was not found.`,
    });
    addFidelity(fidelity, 'missing', 'window', `GUI window ${windowName} was not found.`);
    return {
      windowName,
      scenario,
      resolution: scenario.resolution,
      elements: [],
      bounds: { x: 0, y: 0, width: 0, height: 0 },
      fidelity,
      diagnostics: sortDiagnostics(diagnostics),
      sourceRevision: hashCanonical(graph.sourceHashes),
    };
  }
  const localisation = new Map(
    graph.localisation
      .filter(
        (entry) =>
          entry.language.toLowerCase() === scenario.language.toLowerCase() ||
          entry.language.toLowerCase() === `l_${scenario.language.toLowerCase()}`,
      )
      // Graph localisation is ordered with the active (highest-priority) definition first.
      .map((entry): [string, string] => [entry.key, entry.value])
      .reverse(),
  );
  if (localisation.size === 0) {
    for (const entry of graph.localisation)
      if (!localisation.has(entry.key)) localisation.set(entry.key, entry.value);
    addFidelity(
      fidelity,
      'approximated',
      'language',
      `No exact ${scenario.language} bucket; used available localisation entries.`,
    );
  }
  const relevantScriptedGuiNames = new Set(
    graph.scriptedGuis
      .filter(
        (definition) =>
          definition.windowName === windowName || definition.parentWindowName === windowName,
      )
      .map(({ name }) => name),
  );
  let addedRelatedScriptedGui = true;
  while (addedRelatedScriptedGui) {
    addedRelatedScriptedGui = false;
    for (const definition of graph.scriptedGuis) {
      if (
        definition.parentScriptedGui === undefined ||
        !relevantScriptedGuiNames.has(definition.parentScriptedGui) ||
        relevantScriptedGuiNames.has(definition.name)
      )
        continue;
      relevantScriptedGuiNames.add(definition.name);
      addedRelatedScriptedGui = true;
    }
  }
  const scriptedWindowVisibility: Record<string, boolean> = {};
  const constantElementVisibility: Record<string, boolean> = {};
  const constantElementEnabled: Record<string, boolean> = {};
  const unresolvedElementEnabled = new Map<string, string>();
  const unresolvedElementVisibility = new Map<string, string>();
  const resolvedScriptedProperties: Record<string, string | number | boolean> = {};
  const dynamicListsByName = new Map<string, ScriptedGuiDynamicListDefinition>();
  const countryFlagProperties = new Map<string, GuiPropertyValue>();
  const conditionDefinitions =
    relevantScriptedGuiNames.size === 0
      ? undefined
      : ClausewitzEvaluationDefinitions.build({ files: scannedFiles });
  const conditionScenario = guiConditionScenario(scenario);
  for (const scripted of graph.scriptedGuis.filter(({ name }) =>
    relevantScriptedGuiNames.has(name),
  )) {
    const source = scannedFiles.find(({ displayPath }) => displayPath === scripted.sourcePath);
    const subject = {
      id: scripted.id,
      provenance: [],
      ...(source === undefined ? {} : { document: renderDocument(catalog, source) }),
    };
    for (const image of scripted.imageDefinitions ?? []) {
      let selected: string | undefined;
      let unresolved = false;
      for (const choice of image.choices) {
        const result = evaluateGuiCondition(
          choice.conditionExpression,
          conditionScenario,
          subject,
          conditionDefinitions,
        );
        if (result.state === 'unresolved') {
          unresolved = true;
          addFidelity(
            fidelity,
            'unresolved',
            'focus_inlay_image',
            `${scripted.name}.${image.elementName} requires more scenario facts before selecting a sprite.`,
          );
          break;
        }
        if (result.state === 'true') {
          selected = choice.spriteName;
          break;
        }
      }
      if (unresolved) continue;
      constantElementVisibility[image.elementName] = selected !== undefined;
      if (selected !== undefined)
        resolvedScriptedProperties[`${image.elementName}.image`] = selected;
      addFidelity(
        fidelity,
        'modelled',
        'focus_inlay_image',
        `${scripted.name}.${image.elementName} ${selected === undefined ? 'has no matching sprite and is hidden' : `selects ${selected}`}.`,
      );
    }
    for (const dynamicList of scripted.dynamicListDefinitions)
      dynamicListsByName.set(dynamicList.name, dynamicList);
    for (const propertyDefinition of scripted.propertyDefinitions) {
      for (const [attribute, expression] of Object.entries(propertyDefinition.attributes)) {
        const suffix = attribute.toLowerCase();
        if (!['image', 'frame', 'x', 'y', 'visible', 'enabled', 'progress'].includes(suffix))
          continue;
        const countryFlagExpression =
          suffix === 'image' &&
          typeof expression === 'string' &&
          /(?:^|\.)GetFlag\]$/u.test(expression);
        if (countryFlagExpression)
          countryFlagProperties.set(propertyDefinition.elementName, expression);
        if (countryFlagExpression) continue;
        const resolved = scenarioExpressionValue(expression, {
          ...scenario.variables,
          ...scenario.values,
        });
        const key = `${propertyDefinition.elementName}.${suffix}`;
        if (suffix === 'visible' || suffix === 'enabled') {
          const booleanValue = scalarBoolean(resolved ?? expression);
          if (booleanValue === undefined) {
            const reason = `${scripted.name}.${key}: scenario has no boolean value for ${typeof expression === 'string' ? expression : JSON.stringify(expression)}.`;
            (suffix === 'visible' ? unresolvedElementVisibility : unresolvedElementEnabled).set(
              propertyDefinition.elementName,
              reason,
            );
            addFidelity(fidelity, 'unresolved', 'scripted_gui_scenario_property', reason);
            continue;
          }
          (suffix === 'visible' ? unresolvedElementVisibility : unresolvedElementEnabled).delete(
            propertyDefinition.elementName,
          );
          if (scenario.values[key] === undefined) resolvedScriptedProperties[key] = booleanValue;
        } else {
          if (resolved === undefined) continue;
          if (scenario.values[key] === undefined) resolvedScriptedProperties[key] = resolved;
        }
        addFidelity(
          fidelity,
          'modelled',
          'scripted_gui_scenario_property',
          `${key} resolved from a scenario runtime value.`,
        );
      }
    }
    for (const trigger of scripted.triggerDefinitions) {
      const evaluated =
        trigger.conditionExpression === undefined
          ? undefined
          : evaluateGuiCondition(
              trigger.conditionExpression,
              conditionScenario,
              subject,
              conditionDefinitions,
            );
      const result =
        evaluated === undefined
          ? trigger.constantResult
          : evaluated.state === 'unresolved'
            ? undefined
            : evaluated.state === 'true';
      if (result === undefined) {
        if (trigger.name.endsWith('_visible'))
          unresolvedElementVisibility.set(
            trigger.elementName,
            `${scripted.name}.${trigger.name}: ${evaluated?.unresolved.map(({ message }) => message).join('; ') ?? 'condition requires more scenario facts'}`,
          );
        if (trigger.name.endsWith('_click_enabled'))
          unresolvedElementEnabled.set(
            trigger.elementName,
            `${scripted.name}.${trigger.name}: ${evaluated?.unresolved.map(({ message }) => message).join('; ') ?? 'condition requires more scenario facts'}`,
          );
        addFidelity(
          fidelity,
          'unresolved',
          'scripted_gui_trigger',
          unresolvedElementVisibility.get(trigger.elementName) ??
            unresolvedElementEnabled.get(trigger.elementName) ??
            `${scripted.name}.${trigger.name} requires more scenario facts.`,
        );
        continue;
      }
      if (trigger.name.endsWith('_visible'))
        constantElementVisibility[trigger.elementName] = result;
      if (trigger.name.endsWith('_visible'))
        unresolvedElementVisibility.delete(trigger.elementName);
      if (trigger.name.endsWith('_click_enabled'))
        constantElementEnabled[trigger.elementName] = result;
      if (trigger.name.endsWith('_click_enabled'))
        unresolvedElementEnabled.delete(trigger.elementName);
      addFidelity(
        fidelity,
        'modelled',
        trigger.constantResult === undefined
          ? 'scripted_gui_trigger'
          : 'scripted_gui_constant_trigger',
        `${trigger.name} resolves to ${result ? 'yes' : 'no'}.`,
      );
    }
    addFidelity(
      fidelity,
      'modelled',
      'scripted_gui_context',
      `${scripted.name} uses ${scripted.contextType ?? '<unspecified>'} context.`,
    );
    if (scripted.visibleExpression === undefined) continue;
    const evaluatedVisibility = evaluateGuiCondition(
      scripted.visibleExpression,
      conditionScenario,
      subject,
      conditionDefinitions,
    );
    const mockedVisibility =
      scenario.visibility[scripted.name] ??
      scenario.values[`${scripted.name}.visible`] ??
      scenario.scriptedGui[`${scripted.name}.visible`] ??
      (evaluatedVisibility.state === 'unresolved'
        ? undefined
        : evaluatedVisibility.state === 'true');
    if (typeof mockedVisibility === 'boolean') {
      if (scripted.windowName !== undefined)
        scriptedWindowVisibility[scripted.windowName] =
          (scriptedWindowVisibility[scripted.windowName] ?? true) && mockedVisibility;
      addFidelity(
        fidelity,
        'modelled',
        'scripted_gui_visibility',
        `${scripted.name}.visible resolves to ${mockedVisibility}.`,
      );
    } else {
      addFidelity(
        fidelity,
        'unresolved',
        'scripted_gui_visibility',
        `${scripted.name}.visible requires more scenario facts; its source visibility remains unresolved.`,
      );
    }
  }
  // Engine-controlled branches and icon frames come from the scenario country; scripted state,
  // then every explicit scenario value, outranks them.
  const native = nativeWindowState(
    windowName,
    new Set(graph.elements.map(({ name }) => name)),
    scenario,
    scannedFiles,
  );
  if (native !== undefined) {
    for (const note of native.notes) addFidelity(fidelity, 'modelled', 'native_window_state', note);
    for (const note of native.approximations ?? [])
      addFidelity(fidelity, 'approximated', 'native_window_state', note);
    const sources = native.state?.sources;
    if (
      native.state !== undefined &&
      sources !== undefined &&
      (native.state.tag === undefined ||
        sources.faction === 'default' ||
        sources.balanceOfPower === 'default')
    )
      addFidelity(
        fidelity,
        'approximated',
        'native_window_state',
        native.state.tag === undefined
          ? 'The scenario names no country, so the window shows the state of a country in no faction and without a balance of power; set country.tag or the country faction, balanceOfPower and ideology facts.'
          : `No history for ${native.state.tag} was available, so its faction and balance of power default to none; set country.faction, country.balanceOfPower and country.ideology to override.`,
      );
  }
  const spritesByName = new Map(graph.sprites.map((sprite) => [sprite.name.toLowerCase(), sprite]));
  const countryValues = bindCountrySlots(
    root,
    scenario,
    scannedFiles,
    spritesByName,
    countryFlagProperties,
    fidelity,
    diagnostics,
    new Set(graph.elements.map(({ name }) => name)),
  );
  const layoutScenario = {
    ...scenario,
    values: {
      ...resolvedScriptedProperties,
      ...(native?.values ?? {}),
      ...countryValues,
      ...scenario.values,
    },
    visibility: {
      ...scriptedWindowVisibility,
      ...constantElementVisibility,
      ...scenario.visibility,
    },
  };
  const output: GuiSceneElement[] = [];
  const elementsByName = new Map<string, GuiElementDefinition>();
  const elementsByNameCandidates = new Map<string, GuiElementDefinition[]>();
  for (const element of [...graph.elements].sort(
    (left, right) =>
      compareCodeUnits(right.sourcePath, left.sourcePath) ||
      right.definitionOrder - left.definitionOrder,
  )) {
    if (!elementsByName.has(element.name)) elementsByName.set(element.name, element);
    const candidates = elementsByNameCandidates.get(element.name) ?? [];
    candidates.push(element);
    elementsByNameCandidates.set(element.name, candidates);
  }
  const context: LayoutContext = {
    nativeForeground: new Set(
      graph.elements
        .filter(
          (element) => element.parentId === root.id && native?.foreground?.includes(element.name),
        )
        .map(({ id }) => id),
    ),
    nativeVisibility: new Map(
      graph.elements.flatMap((element) => {
        const visible = native?.visibility[element.name];
        if (visible === undefined) return [];
        // The designer reuses names (including division_title) inside selector panels.
        // Its branch decisions apply to root controls, not identically named descendants.
        if (windowName === 'countrydivisiondesignerview' && element.parentId !== root.id) {
          const parent =
            element.parentId === undefined ? undefined : elementsById.get(element.parentId);
          if (
            element.name !== 'hq_badge' ||
            parent?.name !== 'template_emblem_slot' ||
            parent.parentId !== root.id
          )
            return [];
        }
        return [[element.id, visible] as const];
      }),
    ),
    graph,
    scenario: layoutScenario,
    catalog,
    fidelity,
    diagnostics,
    elementsById,
    elementsByName,
    elementsByNameCandidates,
    dynamicListsByName,
    countryFlagProperties,
    constantElementEnabled,
    unresolvedElementEnabled,
    unresolvedElementVisibility,
    spritesByName,
    localisation,
    output,
    instancesById: new Map(),
    geometry: new Map(),
    work: new GuiSceneWorkBudget(),
    baseScale,
  };
  const viewport = {
    x: 0,
    y: 0,
    width: scenario.resolution.width,
    height: scenario.resolution.height,
  };
  await layoutElement(root, viewport, viewport, baseScale, 0, context);
  const scriptedByName = new Map(graph.scriptedGuis.map((scripted) => [scripted.name, scripted]));
  const pendingAttached = graph.scriptedGuis
    .filter(
      ({ name, parentScriptedGui, windowName: scriptedWindowName }) =>
        relevantScriptedGuiNames.has(name) &&
        parentScriptedGui !== undefined &&
        scriptedWindowName !== undefined &&
        scriptedWindowName !== windowName,
    )
    .sort((left, right) => compareCodeUnits(left.name, right.name));
  let attachmentProgress = true;
  while (pendingAttached.length > 0 && attachmentProgress) {
    attachmentProgress = false;
    for (let index = pendingAttached.length - 1; index >= 0; index -= 1) {
      const scripted = pendingAttached[index]!;
      const parentScripted =
        scripted.parentScriptedGui === undefined
          ? undefined
          : scriptedByName.get(scripted.parentScriptedGui);
      const parentWindowName = parentScripted?.windowName;
      const parentDefinition =
        parentWindowName === undefined ? undefined : elementsByName.get(parentWindowName);
      const parentScene =
        parentDefinition === undefined ? undefined : context.instancesById.get(parentDefinition.id);
      const attachedDefinition =
        scripted.windowName === undefined ? undefined : elementsByName.get(scripted.windowName);
      if (parentScene === undefined || attachedDefinition === undefined) continue;
      if (!context.instancesById.has(attachedDefinition.id)) {
        await layoutElement(
          attachedDefinition,
          parentScene.unclippedRect,
          parentScene.unclippedRect,
          parentScene.scale,
          parentScene.depth + 1,
          context,
          '',
          undefined,
          undefined,
          parentScene.id,
          'upper_left',
          context.geometry.get(parentScene.id)!.appearanceVisible,
          [...context.geometry.get(parentScene.id)!.clipChain, parentScene.unclippedRect],
        );
        addFidelity(
          fidelity,
          'modelled',
          'parent_scripted_gui_attachment',
          `${scripted.windowName} is attached to ${parentWindowName} through ${scripted.parentScriptedGui}.`,
          attachedDefinition,
        );
      }
      pendingAttached.splice(index, 1);
      attachmentProgress = true;
    }
  }
  for (const scripted of pendingAttached) {
    diagnostics.push({
      code: 'GUI_PARENT_SCRIPTED_WINDOW_UNRESOLVED',
      severity: 'error',
      category: 'reference',
      message: `Could not attach ${scripted.windowName ?? '<missing window>'} through parent scripted GUI ${scripted.parentScriptedGui ?? '<missing parent>'}.`,
      ...(scripted.location === undefined ? {} : { location: scripted.location }),
    });
  }
  refreshSceneClips(context);
  let tooltipPreview: GuiScene['tooltipPreview'];
  if (scenario.tooltip !== undefined) {
    const { target: targetToken, x, y, width, padding } = scenario.tooltip;
    const textWidth = width - 2 * padding;
    const skipTooltip = (code: string, message: string): void => {
      diagnostics.push({ code, severity: 'warning', category: 'rendering', message });
      addFidelity(fidelity, 'unresolved', 'immediate_tooltip_preview', message);
    };
    const matches = output.filter(({ id, name }) => id === targetToken || name === targetToken);
    const target = matches[0];
    if (matches.length === 0)
      skipTooltip(
        'GUI_TOOLTIP_TARGET_MISSING',
        `Tooltip target ${targetToken} is absent from the scene.`,
      );
    else if (matches.length > 1)
      skipTooltip(
        'GUI_TOOLTIP_TARGET_AMBIGUOUS',
        `Tooltip target ${targetToken} matches ${matches.length} scene elements; select an instance id.`,
      );
    else if (target?.visibilityStatus === 'unresolved')
      skipTooltip(
        'GUI_TOOLTIP_TARGET_UNRESOLVED',
        `Tooltip target ${targetToken} has unresolved visibility: ${target.visibilityStatusReason ?? 'more scenario facts are required'}.`,
      );
    else if (target?.visible !== true)
      skipTooltip(
        'GUI_TOOLTIP_TARGET_HIDDEN',
        `Tooltip target ${targetToken} is hidden in this preview.`,
      );
    else {
      const source = elementsById.get(target.sourceId);
      const localisationKey =
        source === undefined ? undefined : scalarString(property(source.attributes, 'pdx_tooltip'));
      const localised =
        localisationKey === undefined
          ? undefined
          : (scenario.localisation[localisationKey] ?? localisation.get(localisationKey));
      const tooltipSprite = graph.sprites.find(({ name }) => name.toLowerCase() === 'tooltip');
      const tooltipFont = catalog.fontDefinition('cg_16b');
      if (localisationKey === undefined)
        skipTooltip(
          'GUI_TOOLTIP_KEY_MISSING',
          `Tooltip target ${targetToken} has no pdx_tooltip localisation key.`,
        );
      else if (localised === undefined)
        skipTooltip(
          'GUI_TOOLTIP_LOCALISATION_MISSING',
          `Tooltip localisation ${localisationKey} is unavailable in ${scenario.language}.`,
        );
      else if (tooltipSprite === undefined)
        skipTooltip(
          'GUI_TOOLTIP_SPRITE_MISSING',
          'The declared ToolTip text sprite is unavailable.',
        );
      else if (
        tooltipFont === undefined ||
        catalog.resolvedFontMetrics('cg_16b').source === 'approximation'
      )
        skipTooltip(
          'GUI_TOOLTIP_FONT_MISSING',
          'The declared cg_16b tooltip font or its metrics are unavailable.',
        );
      else if (x + width > scenario.resolution.width || y >= scenario.resolution.height)
        skipTooltip(
          'GUI_TOOLTIP_BOUNDS',
          'Caller-declared tooltip position and width exceed the viewport.',
        );
      else {
        const spriteFrame = await catalog.loadSpriteFrame(tooltipSprite, 0);
        if (spriteFrame?.supported !== true || spriteFrame.dataUri === undefined)
          skipTooltip(
            'GUI_TOOLTIP_SPRITE_MISSING',
            spriteFrame?.reason ?? 'The ToolTip texture is unavailable.',
          );
        else {
          const missingEngineText: string[] = [];
          const suppliedText = replaceTextBounded(
            localised,
            /\[![^\]]+\]/gu,
            (match) => {
              const token = match[0];
              const supplied = scenario.values[token] ?? scenario.scriptedGui[token];
              if (typeof supplied === 'string' && supplied.length > 0) return supplied;
              missingEngineText.push(token);
              return token;
            },
            'GUI tooltip supplied effect text',
          );
          const resolved = resolveTokenText(suppliedText, scenario, localisation);
          const unresolved = [
            ...new Set([
              ...missingEngineText,
              ...resolved.unresolved,
              ...[...resolved.text.matchAll(/\[![^\]]+\]/gu)].map(([token]) => token),
            ]),
          ];
          if (unresolved.length > 0)
            skipTooltip(
              'GUI_TOOLTIP_TEXT_UNRESOLVED',
              `Tooltip ${localisationKey} requires supplied values for ${unresolved.join(', ')}.`,
            );
          else {
            const tooltipTextDefinition: GuiElementDefinition = {
              id: `tooltip-preview:${target.id}:text`,
              name: `${target.name}_immediate_tooltip_text`,
              elementType: 'instantTextBoxType',
              sourcePath: source?.sourcePath ?? target.sourcePath,
              childIds: [],
              attributes: {
                position: { x: (x + padding) / baseScale, y: (y + padding) / baseScale },
                size: { width: textWidth / baseScale, height: 0 },
                text: suppliedText,
                font: 'cg_16b',
                multiline: true,
                fixedsize: true,
              },
              unsupportedAttributes: [],
              rawSource: '',
              definitionOrder: source?.definitionOrder ?? 0,
            };
            const tooltipContext: LayoutContext = {
              ...context,
              output: [],
              instancesById: new Map(),
              geometry: new Map(),
              fidelity: emptyFidelityReport(),
              diagnostics: [],
              work: new GuiSceneWorkBudget(),
            };
            await layoutElement(
              tooltipTextDefinition,
              viewport,
              viewport,
              baseScale,
              0,
              tooltipContext,
            );
            refreshSceneClips(tooltipContext);
            const textElement = tooltipContext.output[0];
            const popupText = textElement?.text;
            if (
              textElement === undefined ||
              popupText === undefined ||
              popupText.unresolvedTokens.length > 0 ||
              popupText.metricSource === 'approximation' ||
              popupText.glyphLines.some(
                ({ source: glyphSource, missingGlyphs }) =>
                  glyphSource === 'deterministic-fallback' || missingGlyphs.length > 0,
              ) ||
              popupText.inlineIcons?.some(
                ({ sprite }) => sprite?.supported !== true || sprite.dataUri === undefined,
              )
            )
              skipTooltip(
                'GUI_TOOLTIP_ASSET_OR_TEXT_UNRESOLVED',
                `Tooltip ${localisationKey} has unresolved text, glyph, icon, or texture data.`,
              );
            else if (
              popupText.overflowX ||
              popupText.overflowY ||
              y + popupText.measuredHeight + 2 * padding > scenario.resolution.height
            )
              skipTooltip(
                'GUI_TOOLTIP_BOUNDS',
                'Tooltip text does not fit the caller-declared inset or the padded layout exceeds the viewport.',
              );
            else {
              const backgroundDefinition: GuiElementDefinition = {
                ...tooltipTextDefinition,
                id: `tooltip-preview:${target.id}`,
                name: `${target.name}_immediate_tooltip`,
                elementType: 'iconType',
                attributes: {
                  position: { x: x / baseScale, y: y / baseScale },
                  size: {
                    width: width / baseScale,
                    height: (popupText.measuredHeight + 2 * padding) / baseScale,
                  },
                  spriteType: tooltipSprite.name,
                },
              };
              await layoutElement(
                backgroundDefinition,
                viewport,
                viewport,
                baseScale,
                0,
                tooltipContext,
              );
              const backgroundElement = tooltipContext.instancesById.get(backgroundDefinition.id)!;
              backgroundElement.zIndex = 0;
              textElement.zIndex = 1;
              textElement.depth = 1;
              textElement.parentId = backgroundElement.id;
              tooltipPreview = {
                targetId: target.id,
                localisationKey,
                placement: 'caller-declared',
                element: backgroundElement,
                textElement,
              };
              for (const category of fidelityCategories)
                fidelity[category].push(...tooltipContext.fidelity[category]);
              fidelity.ignored = fidelity.ignored.filter(
                ({ field, elementId }) => field !== 'pdx_tooltip' || elementId !== target.sourceId,
              );
              addFidelity(
                fidelity,
                'approximated',
                'immediate_tooltip_preview',
                `Immediate tooltip ${localisationKey} uses caller-declared viewport position, width, and ${padding}px padding with ToolTip and cg_16b; native placement, padding, and timing remain unverified.`,
              );
              addFidelity(
                fidelity,
                'approximated',
                'tooltip_text_sprite_composition',
                'ToolTip textSpriteType texture is stretched to the measured text height plus caller-declared padding; native frame composition is unverified.',
              );
              addFidelity(
                fidelity,
                'unsupported',
                'pdx_tooltip_delayed',
                'Delayed tooltip timing is not previewed.',
              );
              addFidelity(
                fidelity,
                'unsupported',
                'click_to_front',
                'Tooltip preview does not model click_to_front behavior.',
              );
            }
          }
        }
      }
    }
  }
  output.sort((left, right) => left.zIndex - right.zIndex || compareCodeUnits(left.id, right.id));
  const bounds = unionRects(
    [...output, ...(tooltipPreview === undefined ? [] : [tooltipPreview.element])].flatMap(
      (element) => {
        if (!element.visible) return [];
        const painted: GuiRect[] =
          element.sprite === undefined && element.progressColours === undefined
            ? []
            : [element.rect];
        const text = element.text;
        if (text !== undefined && text.text.length > 0) {
          const rect = element.unclippedRect;
          let textRect: GuiRect | undefined = {
            x:
              rect.x +
              (text.horizontalAlignment === 'center'
                ? (rect.width - text.measuredWidth) / 2
                : text.horizontalAlignment === 'right'
                  ? rect.width - text.measuredWidth
                  : 0),
            y:
              rect.y +
              (text.verticalAlignment === 'center'
                ? (rect.height - text.measuredHeight) / 2
                : text.verticalAlignment === 'bottom'
                  ? rect.height - text.measuredHeight
                  : 0),
            width: text.measuredWidth,
            height: text.measuredHeight,
          };
          if (text.fixedSize) textRect = rectIntersection(textRect, rect);
          if (textRect !== undefined && element.clipRect !== undefined)
            textRect = rectIntersection(textRect, element.clipRect);
          if (textRect !== undefined) painted.push(textRect);
        }
        return painted;
      },
    ),
  );
  return {
    windowName,
    scenario,
    resolution: scenario.resolution,
    elements: output,
    ...(tooltipPreview === undefined ? {} : { tooltipPreview }),
    bounds,
    fidelity,
    diagnostics: sortDiagnostics(diagnostics),
    sourceRevision: hashCanonical(graph.sourceHashes),
  };
}
