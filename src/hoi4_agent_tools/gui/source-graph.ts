import path from 'node:path';
import { compareCodeUnits, deterministicId } from '../core/canonical.js';
import { DiagnosticCollector } from '../core/diagnostic-collector.js';
import type { Diagnostic, SourceLocation } from '../core/diagnostics.js';
import { sortDiagnostics } from '../core/diagnostics.js';
import { SymbolIndex } from '../core/index.js';
import type { ScannedFile } from '../core/scanner.js';
import { ServiceError } from '../core/result.js';
import { GUI_GRAPH_MAX_EDGES, GUI_GRAPH_MAX_ELEMENTS, GUI_GRAPH_MAX_NODES } from './limits.js';
import {
  assignments,
  childBlocks,
  firstScalar,
  locationFor,
  nodeLocation,
  parseClausewitz,
  parseLocalisation,
  type AssignmentNode,
  type BlockNode,
  type SourceDocument,
  type SourceValue,
} from '../core/source/index.js';
import { GuiAnimationSourceManifestSchema } from './animation-manifest.js';
import { fontFilesForLanguage } from './font-catalog.js';
import type {
  GuiAnimationSourceManifest,
  GuiEdgeKind,
  GuiElementDefinition,
  GuiFontDefinition,
  GuiFontFileGroup,
  GuiFontLanguageOverride,
  GuiLocalisationValue,
  GuiPropertyValue,
  GuiScriptedLocalisationDefinition,
  GuiSize,
  GuiSourceEdge,
  GuiSourceGraph,
  GuiSourceKind,
  GuiSourceNode,
  GuiSpriteDefinition,
  ScriptedGuiDefinition,
  ScriptedGuiDynamicListDefinition,
  ScriptedGuiTriggerDefinition,
} from './types.js';

const explicitGuiElementTypes = new Set(
  [
    'containerWindowType',
    'windowType',
    'eu3dialogtype',
    'iconType',
    'buttonType',
    'guiButtonType',
    'instantTextBoxType',
    'textBoxType',
    'gridBoxType',
    'dynamicGridBoxType',
    'listboxType',
    'smoothListboxType',
    'scrollbarType',
    'extendedScrollbarType',
    'checkboxType',
    'editBoxType',
    'OverlappingElementsBoxType',
    'shieldtype',
    'progressbarType',
    'scrollableTextBoxType',
    'browserType',
    'mapIconType',
  ].map((type) => type.toLowerCase()),
);

const spriteTypes = new Set([
  'spritetype',
  'textspritetype',
  'frameanimatedspritetype',
  'corneredtilespritetype',
  'progressbartype',
  'maskedshieldtype',
  'piecharttype',
]);

const modelledElementAttributes = new Set([
  'name',
  'position',
  'size',
  'orientation',
  'origo',
  'scale',
  'clipping',
  'background',
  'spriteType',
  'quadTextureSprite',
  'frame',
  'text',
  'font',
  'fontSize',
  'text_color_code',
  'maxWidth',
  'maxHeight',
  'fixedsize',
  'multiline',
  'format',
  'buttonText',
  'buttonFont',
  'alwaystransparent',
  'allwaystransparent',
  'clickThrough',
  'spacing',
  'slotsize',
  'max_slots_horizontal',
  'max_slots_vertical',
  'priority',
  'minValue',
  'maxValue',
  'startValue',
  'centerposition',
  'vertical_alignment',
  'hide',
  'hidden',
  'visible',
  'show',
  'enabled',
  'context_aware_text',
]);

const ignoredElementAttributes = new Set([
  'margin',
  'pdx_tooltip',
  'pdx_tooltip_delayed',
  'hint_tag',
  'horizontal',
  'verticalScrollbar',
  'horizontalScrollbar',
  'scrollbartype',
  'scrollbarType',
  'drag_scroll',
  'autohide_scrollbars',
  'scroll_wheel_factor',
  'smooth_scrolling',
  'borderSize',
  'stepSize',
  'fullScreen',
  'moveable',
  'show_position',
  'hide_position',
  'show_animation_type',
  'hide_animation_type',
  'animation_type',
  'animation_time',
  'fade_time',
  'fade_type',
  'show_sound',
  'hide_sound',
  'clicksound',
  'oversound',
  'shortcut',
  'web_link',
  'cost',
]);

export type GuiElementAttributeFidelity = 'modelled' | 'ignored' | 'unsupported' | 'structural';

export function guiElementAttributeFidelity(
  key: string,
  elementType?: string,
): GuiElementAttributeFidelity {
  if (
    elementType?.toLowerCase() === 'extendedscrollbartype' &&
    ['horizontal', 'slider', 'track', 'decreaseButton', 'increaseButton'].some(
      (candidate) => candidate.toLowerCase() === key.toLowerCase(),
    )
  )
    return 'modelled';
  if (
    /^(?:containerwindowtype|windowtype|expandedwindow)$/iu.test(elementType ?? '') &&
    ['verticalScrollbar', 'horizontalScrollbar', 'autohide_scrollbars', 'margin'].some(
      (candidate) => candidate.toLowerCase() === key.toLowerCase(),
    )
  )
    return 'structural';
  if (
    elementType?.toLowerCase() === 'scrollbartype' &&
    ['horizontal', 'slider', 'track', 'leftbutton', 'rightbutton', 'borderSize'].some(
      (candidate) => candidate.toLowerCase() === key.toLowerCase(),
    )
  )
    return 'modelled';
  const modelled = [...modelledElementAttributes].find(
    (candidate) => candidate.toLowerCase() === key.toLowerCase(),
  );
  if (modelled !== undefined) return 'modelled';
  const ignored = [...ignoredElementAttributes].find(
    (candidate) => candidate.toLowerCase() === key.toLowerCase(),
  );
  if (ignored !== undefined) return 'ignored';
  if (/type$/iu.test(key)) return 'structural';
  return 'unsupported';
}

function normalizeAssetPath(value: string): string {
  return value
    .replaceAll('\\', '/')
    .replace(/^\/+|^\.\//u, '')
    .replace(/\/+/gu, '/')
    .toLowerCase();
}

function textureNodeFor(
  textureNodes: ReadonlyMap<string, string>,
  texturePath: string,
): string | undefined {
  const normalized = normalizeAssetPath(texturePath);
  const extension = path.posix.extname(normalized);
  const rasterExtensions = ['.png', '.bmp', '.tga', '.dds'];
  const candidates = rasterExtensions.includes(extension)
    ? [
        normalized,
        ...rasterExtensions
          .filter((candidate) => candidate !== extension)
          .map((candidate) => `${normalized.slice(0, -extension.length)}${candidate}`),
      ]
    : [normalized];
  return candidates
    .map((candidate) => textureNodes.get(candidate))
    .find((value) => value !== undefined);
}

function scalarValue(value: string, constants: ReadonlyMap<string, string>): GuiPropertyValue {
  const expanded = constants.get(value) ?? value;
  if (/^-?(?:\d+\.?\d*|\.\d+)$/u.test(expanded)) return Number(expanded);
  if (expanded === 'yes') return true;
  if (expanded === 'no') return false;
  return expanded;
}

function sourceValueToProperty(
  value: SourceValue,
  constants: ReadonlyMap<string, string>,
): GuiPropertyValue {
  if (value.type === 'scalar') return scalarValue(value.value, constants);
  const result: Record<string, GuiPropertyValue> = {};
  const unnamed: GuiPropertyValue[] = [];
  for (const entry of value.entries) {
    if (entry.type === 'scalar') {
      unnamed.push(scalarValue(entry.value, constants));
      continue;
    }
    if (entry.type === 'block') {
      unnamed.push(sourceValueToProperty(entry, constants));
      continue;
    }
    const next = sourceValueToProperty(entry.value, constants);
    const previous = result[entry.key.value];
    if (previous === undefined) result[entry.key.value] = next;
    else if (Array.isArray(previous)) previous.push(next);
    else result[entry.key.value] = [previous, next];
  }
  if (unnamed.length > 0) result.$values = unnamed;
  return result;
}

function constantsFor(document: SourceDocument): Map<string, string> {
  const result = new Map<string, string>();
  for (const assignment of assignments(document.root)) {
    if (!assignment.key.value.startsWith('@') || assignment.value.type !== 'scalar') continue;
    result.set(assignment.key.value, assignment.value.value);
  }
  return result;
}

function firstScalarInsensitive(block: BlockNode, ...keys: string[]): string | undefined {
  const lower = new Set(keys.map((key) => key.toLowerCase()));
  for (const assignment of assignments(block)) {
    if (!lower.has(assignment.key.value.toLowerCase()) || assignment.value.type !== 'scalar')
      continue;
    return assignment.value.value;
  }
  return undefined;
}

function numberScalar(block: BlockNode, ...keys: string[]): number | undefined {
  const value = firstScalarInsensitive(block, ...keys);
  if (value === undefined || !/^-?(?:\d+\.?\d*|\.\d+)$/u.test(value)) return undefined;
  return Number(value);
}

function boolScalar(block: BlockNode, ...keys: string[]): boolean | undefined {
  const value = firstScalarInsensitive(block, ...keys);
  if (value === 'yes') return true;
  if (value === 'no') return false;
  return undefined;
}

function colourChannels(value: BlockNode | undefined): string | undefined {
  if (value === undefined) return undefined;
  const channels = value.entries
    .filter((entry) => entry.type === 'scalar')
    .map((entry) => Number(entry.value));
  if (channels.length < 3 || channels.slice(0, 4).some((channel) => !Number.isFinite(channel)))
    return undefined;
  const normalized = channels.slice(0, 4).every((channel) => channel >= 0 && channel <= 1);
  const bytes = channels
    .slice(0, 4)
    .map((channel) => Math.max(0, Math.min(255, Math.round(channel * (normalized ? 255 : 1)))));
  while (bytes.length < 4) bytes.push(255);
  return `#${bytes.map((channel) => channel.toString(16).padStart(2, '0')).join('')}`;
}

function paradoxColour(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  const match = /^0x([0-9a-f]{6}|[0-9a-f]{8})$/iu.exec(value.trim());
  if (match === null) return undefined;
  if (match[1]!.length === 6) return `#${match[1]!.toLowerCase()}ff`;
  const argb = match[1]!;
  return `#${argb.slice(2)}${argb.slice(0, 2)}`.toLowerCase();
}

function colourFrom(block: BlockNode, ...keys: string[]): string | undefined {
  const normalized = new Set(keys.map((key) => key.toLowerCase()));
  for (const assignment of assignments(block)) {
    if (!normalized.has(assignment.key.value.toLowerCase())) continue;
    if (assignment.value.type === 'scalar') return paradoxColour(assignment.value.value);
    return colourChannels(assignment.value);
  }
  return undefined;
}

function textColoursFrom(block: BlockNode): Record<string, string> {
  const textColours = childBlocks(block, 'textcolors')[0];
  if (textColours === undefined) return {};
  const result: Record<string, string> = {};
  for (const entry of assignments(textColours)) {
    if (entry.value.type !== 'block') continue;
    const colour = colourChannels(entry.value);
    if (colour !== undefined) result[entry.key.value] = colour.slice(0, 7);
  }
  return result;
}

function sizeFrom(block: BlockNode): GuiSize | undefined {
  const size = childBlocks(block, 'size')[0];
  if (size === undefined) return undefined;
  const width = numberScalar(size, 'width', 'x');
  const height = numberScalar(size, 'height', 'y');
  return width === undefined || height === undefined ? undefined : { width, height };
}

function nestedSizeFrom(block: BlockNode, key: string): GuiSize | undefined {
  const nested = assignments(block).find(
    (assignment) =>
      assignment.key.value.toLowerCase() === key.toLowerCase() && assignment.value.type === 'block',
  )?.value;
  if (nested?.type !== 'block') return undefined;
  const width = numberScalar(nested, 'width', 'x');
  const height = numberScalar(nested, 'height', 'y');
  return width === undefined || height === undefined ? undefined : { width, height };
}

function raw(document: SourceDocument, node: { start: number; end: number }): string {
  return document.text.slice(node.start, node.end);
}

function isGuiElement(assignment: AssignmentNode, parentType?: string): boolean {
  if (assignment.value.type !== 'block') return false;
  if (
    parentType?.toLowerCase() === 'dropdownboxtype' &&
    /^(?:expandedwindow|expandbutton)$/iu.test(assignment.key.value)
  )
    return true;
  if (explicitGuiElementTypes.has(assignment.key.value.toLowerCase())) return true;
  return (
    /type$/iu.test(assignment.key.value) && firstScalar(assignment.value, 'name') !== undefined
  );
}

function fileKind(file: ScannedFile): GuiSourceKind | undefined {
  const lower = file.relativePath.toLowerCase();
  if (lower.startsWith('hoi4_agent/animation_sources/') && lower.endsWith('.json'))
    return 'animation_source_manifest';
  if (lower.endsWith('.gui')) return 'gui_file';
  if (lower.endsWith('.gfx')) return 'gfx_file';
  if (lower.includes('common/scripted_guis/') && lower.endsWith('.txt')) return 'scripted_gui_file';
  if (lower.includes('common/focus_inlay_windows/') && lower.endsWith('.txt'))
    return 'scripted_gui_file';
  if (lower.includes('common/scripted_localisation/') && lower.endsWith('.txt'))
    return 'scripted_localisation_file';
  if (lower.endsWith('.txt')) {
    const source = file.bytes.toString('utf8');
    if (/(?:^|\s)scripted_gui\s*=/u.test(source)) return 'scripted_gui_file';
    if (/(?:^|\s)defined_text\s*=/u.test(source)) return 'scripted_localisation_file';
  }
  if (lower.endsWith('.yml')) return 'localisation_file';
  return undefined;
}

function addNode(nodes: GuiSourceNode[], node: GuiSourceNode): void {
  if (nodes.length >= GUI_GRAPH_MAX_NODES) {
    throw new ServiceError(
      'GUI_GRAPH_NODE_BUDGET_BLOCKED',
      'GUI source graph exceeds the fixed node ceiling during construction',
      { nodes: nodes.length + 1, maximumNodes: GUI_GRAPH_MAX_NODES },
    );
  }
  nodes.push(node);
}

function addEdge(
  edges: GuiSourceEdge[],
  kind: GuiEdgeKind,
  from: string,
  to: string,
  resolved: boolean,
  metadata: Record<string, GuiPropertyValue> = {},
  location?: SourceLocation,
): void {
  if (edges.length >= GUI_GRAPH_MAX_EDGES) {
    throw new ServiceError(
      'GUI_GRAPH_EDGE_BUDGET_BLOCKED',
      'GUI source graph exceeds the fixed edge ceiling during construction',
      { edges: edges.length + 1, maximumEdges: GUI_GRAPH_MAX_EDGES },
    );
  }
  edges.push({
    id: deterministicId('gui_edge', { kind, from, to, metadata }),
    kind,
    from,
    to,
    resolved,
    ...(location === undefined ? {} : { location }),
    metadata,
  });
}

function addDomainEntry<T>(
  entries: T[],
  entry: T,
  domain: string,
  maximum = GUI_GRAPH_MAX_NODES,
): void {
  if (entries.length >= maximum) {
    throw new ServiceError(
      'GUI_GRAPH_DOMAIN_BUDGET_BLOCKED',
      `GUI source graph exceeds the fixed ${domain} ceiling during construction`,
      { domain, entries: entries.length + 1, maximumEntries: maximum },
    );
  }
  entries.push(entry);
}

function elementNodeId(
  element: Pick<GuiElementDefinition, 'sourcePath' | 'name' | 'definitionOrder'>,
): string {
  return deterministicId('gui_element', element);
}

function indexGuiElements(
  document: SourceDocument,
  file: ScannedFile,
  fileNodeId: string,
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  elements: GuiElementDefinition[],
): void {
  const constants = constantsFor(document);
  const firstFileElement = elements.length;
  let order = 0;
  const walk = (block: BlockNode, parentId?: string, parentType?: string): void => {
    for (const assignment of assignments(block)) {
      if (assignment.value.type !== 'block') continue;
      if (isGuiElement(assignment, parentType)) {
        const name = firstScalar(assignment.value, 'name')?.value;
        if (name === undefined) continue;
        order += 1;
        const attributes = sourceValueToProperty(assignment.value, constants);
        if (typeof attributes !== 'object' || Array.isArray(attributes)) continue;
        const id = elementNodeId({ sourcePath: file.displayPath, name, definitionOrder: order });
        const element: GuiElementDefinition = {
          id,
          name,
          elementType: assignment.key.value,
          sourcePath: file.displayPath,
          location: nodeLocation(document, assignment, name),
          ...(parentId === undefined ? {} : { parentId }),
          childIds: [],
          attributes: attributes,
          unsupportedAttributes: assignments(assignment.value)
            .filter((child) => !isGuiElement(child, assignment.key.value))
            .map(({ key }) => key.value)
            .filter(
              (key) => guiElementAttributeFidelity(key, assignment.key.value) === 'unsupported',
            )
            .sort((a, b) => compareCodeUnits(a, b)),
          rawSource: raw(document, assignment),
          definitionOrder: order,
        };
        addDomainEntry(elements, element, 'element', GUI_GRAPH_MAX_ELEMENTS);
        addNode(nodes, {
          id,
          kind: 'gui_element',
          name,
          path: file.displayPath,
          ...(element.location === undefined ? {} : { location: element.location }),
          metadata: {
            elementType: element.elementType,
            definitionOrder: order,
            unsupportedAttributes: element.unsupportedAttributes,
          },
        });
        addEdge(edges, 'contains', parentId ?? fileNodeId, id, true, {}, element.location);
        if (parentId !== undefined)
          addEdge(edges, 'parent', id, parentId, true, {}, element.location);
        walk(assignment.value, id, assignment.key.value);
      } else {
        walk(assignment.value, parentId);
      }
    }
  };
  walk(document.root);
  const fileElements = elements.slice(firstFileElement);
  const byId = new Map(fileElements.map((element) => [element.id, element]));
  for (const element of fileElements) {
    if (element.parentId !== undefined) {
      const parent = byId.get(element.parentId);
      if (parent !== undefined)
        addDomainEntry(parent.childIds, element.id, 'element child', GUI_GRAPH_MAX_ELEMENTS);
    }
  }
}

/**
 * The `fontfiles` sets of `gfx/fonts/*.font` (game 1.20.3 and later): set name, lower case, to its
 * groups, each with its languages and font files in order. A later file in load order replaces a
 * set of the same name. Only files directly in `gfx/fonts/` are read, as the game ships them.
 */
export function fontFileGroupSets(files: readonly ScannedFile[]): Map<string, GuiFontFileGroup[]> {
  const sets = new Map<string, GuiFontFileGroup[]>();
  const fontFiles = files
    .filter(({ relativePath }) => /^gfx\/fonts\/[^/]+\.font$/iu.test(relativePath))
    .sort((a, b) => a.loadOrder - b.loadOrder || compareCodeUnits(a.relativePath, b.relativePath));
  const scalars = (block: BlockNode, key: string): string[] =>
    childBlocks(block, key).flatMap((list) =>
      list.entries.filter((entry) => entry.type === 'scalar').map((entry) => entry.value),
    );
  for (const file of fontFiles) {
    const document = parseClausewitz(file.bytes, file.displayPath);
    for (const set of childBlocks(document.root, 'fontfiles')) {
      const name = firstScalarInsensitive(set, 'name');
      if (name === undefined) continue;
      const groups = childBlocks(set, 'group').map((group) => ({
        languages: scalars(group, 'languages'),
        files: scalars(group, 'files').map(normalizeFontPath),
      }));
      sets.set(name.toLocaleLowerCase('en-US'), groups);
    }
  }
  return sets;
}

function normalizeFontPath(value: string): string {
  return value
    .replaceAll('\\', '/')
    .split('/')
    .filter((part) => part.length > 0)
    .join('/');
}

/**
 * The `fontfiles` sets with the files of their English group, or of their first group when none
 * lists `l_english`.
 */
export function fontFileSets(files: readonly ScannedFile[]): Map<string, string[]> {
  return new Map(
    [...fontFileGroupSets(files)].map(([name, groups]) => [
      name,
      fontFilesForLanguage(groups, 'l_english'),
    ]),
  );
}

/** The metric fields of a `truetypefont` entry or of its `language_override`. */
function trueTypeStyleFrom(block: BlockNode): Omit<GuiFontLanguageOverride, 'languages'> {
  const size = numberScalar(block, 'size');
  const lineHeight = numberScalar(block, 'line_height');
  const baseline = numberScalar(block, 'baseline');
  const antialias = boolScalar(block, 'antialias');
  const colour = colourFrom(block, 'color', 'colour');
  const borderColour = colourFrom(block, 'border_color', 'borderColor', 'border_colour');
  return {
    ...(size === undefined || size <= 0 ? {} : { size }),
    ...(lineHeight === undefined || lineHeight <= 0 ? {} : { lineHeight }),
    ...(baseline === undefined ? {} : { baseline }),
    ...(antialias === undefined ? {} : { antialias }),
    ...(colour === undefined ? {} : { colour }),
    ...(borderColour === undefined ? {} : { borderColour }),
  };
}

function indexSpritesAndFonts(
  document: SourceDocument,
  file: ScannedFile,
  fileNodeId: string,
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  sprites: GuiSpriteDefinition[],
  fonts: GuiFontDefinition[],
  globalTextColours: Record<string, string>,
  fontSets: ReadonlyMap<string, readonly GuiFontFileGroup[]> = new Map(),
): void {
  const walk = (block: BlockNode): void => {
    for (const assignment of assignments(block)) {
      if (assignment.value.type !== 'block') continue;
      const child = assignment.value;
      const spriteType = assignment.key.value.toLowerCase();
      if (spriteTypes.has(spriteType)) {
        const name = firstScalarInsensitive(child, 'name');
        if (name !== undefined) {
          const id = deterministicId('gui_sprite', { path: file.displayPath, name });
          const texturePath = firstScalarInsensitive(
            child,
            'texturefile',
            'textureFile',
            'textureFile1',
          );
          const texturePath2 = firstScalarInsensitive(child, 'textureFile2');
          const primaryColour = colourFrom(child, 'color', 'colour');
          const secondaryColour = colourFrom(child, 'colortwo', 'colourtwo');
          const staticFallback = firstScalarInsensitive(child, 'static_fallback', 'staticFallback');
          const animationRateFps = numberScalar(child, 'animation_rate_fps');
          const looping = boolScalar(child, 'looping');
          const playOnShow = boolScalar(child, 'play_on_show');
          const pauseOnLoop = numberScalar(child, 'pause_on_loop');
          const effectFile = firstScalarInsensitive(child, 'effectFile');
          const shaderFeatures = assignments(child)
            .filter(
              ({ key, value }) =>
                /^(?:animation|masking_texture|maskingtexture|shader_defines)$/iu.test(key.value) &&
                (value.type === 'block' || !/^(?:no|false|0)$/iu.test(value.value)),
            )
            .map(({ key }) => key.value);
          const declaredSize = sizeFrom(child);
          const borderSize = nestedSizeFrom(child, 'borderSize');
          const tilingCenter = boolScalar(child, 'tilingCenter');
          const horizontal = boolScalar(child, 'horizontal');
          const steps = numberScalar(child, 'steps');
          const pie = spriteType === 'piecharttype';
          const pieRadius = pie ? numberScalar(child, 'size') : undefined;
          const pieColours = pie
            ? childBlocks(child, 'colors')
                .flatMap((colors) => assignments(colors))
                .flatMap(({ value }) =>
                  value.type === 'block' ? (colourChannels(value) ?? []) : [],
                )
            : [];
          const definition: GuiSpriteDefinition = {
            id,
            name,
            sourcePath: file.displayPath,
            location: nodeLocation(document, assignment, name),
            spriteType: assignment.key.value,
            ...(texturePath === undefined ? {} : { texturePath }),
            ...(texturePath2 === undefined ? {} : { texturePath2 }),
            ...(primaryColour === undefined ? {} : { primaryColour }),
            ...(secondaryColour === undefined ? {} : { secondaryColour }),
            frameCount: Math.trunc(numberScalar(child, 'noOfFrames', 'noofframes') ?? 1),
            frameAnimated: spriteType === 'frameanimatedspritetype',
            ...(animationRateFps === undefined ? {} : { animationRateFps }),
            ...(looping === undefined ? {} : { looping }),
            ...(playOnShow === undefined ? {} : { playOnShow }),
            ...(pauseOnLoop === undefined ? {} : { pauseOnLoop }),
            ...(effectFile === undefined ? {} : { effectFile }),
            ...(shaderFeatures.length === 0 ? {} : { shaderFeatures }),
            ...(staticFallback === undefined ? {} : { staticFallback }),
            ...(declaredSize === undefined ? {} : { declaredSize }),
            ...(borderSize === undefined ? {} : { borderSize }),
            ...(tilingCenter === undefined ? {} : { tilingCenter }),
            ...(horizontal === undefined ? {} : { horizontal }),
            ...(steps === undefined ? {} : { steps: Math.trunc(steps) }),
            ...(pieRadius === undefined ? {} : { pieRadius }),
            ...(pieColours.length === 0 ? {} : { pieColours }),
            rawSource: raw(document, assignment),
          };
          addDomainEntry(sprites, definition, 'sprite');
          addNode(nodes, {
            id,
            kind: 'sprite',
            name,
            path: file.displayPath,
            ...(definition.location === undefined ? {} : { location: definition.location }),
            metadata: {
              spriteType: definition.spriteType,
              frameCount: definition.frameCount,
              frameAnimated: definition.frameAnimated,
              ...(definition.borderSize === undefined
                ? {}
                : {
                    borderSize: {
                      width: definition.borderSize.width,
                      height: definition.borderSize.height,
                    },
                  }),
              ...(definition.tilingCenter === undefined
                ? {}
                : { tilingCenter: definition.tilingCenter }),
              ...(definition.horizontal === undefined ? {} : { horizontal: definition.horizontal }),
              ...(definition.steps === undefined ? {} : { steps: definition.steps }),
              ...(definition.animationRateFps === undefined
                ? {}
                : { animationRateFps: definition.animationRateFps }),
            },
          });
          addEdge(edges, 'contains', fileNodeId, id, true, {}, definition.location);
        }
      } else if (
        assignment.key.value.toLowerCase() === 'bitmapfont' ||
        assignment.key.value.toLowerCase() === 'bitmapfont_override' ||
        assignment.key.value.toLowerCase() === 'truetypefont'
      ) {
        const name = firstScalarInsensitive(child, 'name');
        if (name !== undefined) {
          // A `truetypefont` (game 1.20.3) names a `fontfiles` set of gfx/fonts/*.font and sets
          // its pixel size; a `bitmapfont` lists its .fnt files itself.
          const truetype = assignment.key.value.toLowerCase() === 'truetypefont';
          const setName = truetype ? firstScalarInsensitive(child, 'fontfiles') : undefined;
          const size = truetype ? numberScalar(child, 'size') : undefined;
          const fontFileGroups = truetype
            ? fontSets.get((setName ?? '').toLocaleLowerCase('en-US'))
            : undefined;
          const truetypeStyle = truetype ? trueTypeStyleFrom(child) : {};
          const languageOverrides = truetype
            ? childBlocks(child, 'language_override').map((block): GuiFontLanguageOverride => ({
                languages: childBlocks(block, 'languages').flatMap((list) =>
                  list.entries
                    .filter((entry) => entry.type === 'scalar')
                    .map((entry) => entry.value),
                ),
                ...trueTypeStyleFrom(block),
              }))
            : [];
          // The English files by default; the asset catalog picks the group of its language.
          const assetPaths = truetype
            ? fontFilesForLanguage(fontFileGroups ?? [], 'l_english')
            : [firstScalarInsensitive(child, 'path')]
                .filter((value): value is string => value !== undefined)
                .concat(
                  childBlocks(child, 'fontfiles').flatMap((fontFiles) =>
                    fontFiles.entries
                      .filter((entry) => entry.type === 'scalar')
                      .map((entry) => entry.value),
                  ),
                );
          const languages = childBlocks(child, 'languages').flatMap((languageBlock) =>
            languageBlock.entries
              .filter((entry) => entry.type === 'scalar')
              .map((entry) => entry.value),
          );
          const colour = colourFrom(child, 'color', 'colour');
          const borderColour = colourFrom(child, 'border_color', 'borderColor', 'border_colour');
          const textColours = textColoursFrom(child);
          const override = assignment.key.value.toLowerCase() === 'bitmapfont_override';
          const id = deterministicId('gui_font', {
            path: file.displayPath,
            name,
            override,
            languages,
            assetPaths,
          });
          const font: GuiFontDefinition = {
            id,
            name,
            sourcePath: file.displayPath,
            location: nodeLocation(document, assignment, name),
            kind: truetype ? 'truetypefont' : 'bitmapfont',
            override,
            ...(size === undefined || size <= 0 ? {} : { size }),
            languages,
            assetPaths,
            ...(truetype && setName !== undefined ? { fontFiles: setName } : {}),
            ...(fontFileGroups === undefined ? {} : { fontFileGroups: [...fontFileGroups] }),
            ...truetypeStyle,
            ...(languageOverrides.length === 0 ? {} : { languageOverrides }),
            ...(colour === undefined ? {} : { colour }),
            ...(borderColour === undefined ? {} : { borderColour }),
            ...(Object.keys(textColours).length === 0 ? {} : { textColours }),
            rawSource: raw(document, assignment),
          };
          addDomainEntry(fonts, font, 'font');
          addNode(nodes, {
            id,
            kind: 'font',
            name,
            path: file.displayPath,
            ...(font.location === undefined ? {} : { location: font.location }),
            metadata: {
              kind: font.kind,
              override: font.override,
              languages,
              assetPaths,
              ...(colour === undefined ? {} : { colour }),
              ...(borderColour === undefined ? {} : { borderColour }),
              ...(Object.keys(textColours).length === 0 ? {} : { textColours }),
            },
          });
          addEdge(edges, 'contains', fileNodeId, id, true, {}, font.location);
        }
      }
      if (assignment.key.value.toLowerCase() === 'bitmapfonts') {
        Object.assign(globalTextColours, textColoursFrom(child));
      }
      walk(child);
    }
  };
  walk(document.root);
}

function actionElementName(action: string): string {
  return action
    .replace(/_(?:alt_|control_|shift_)?(?:left_|right_)?click_enabled$/u, '')
    .replace(/_(?:alt_|control_|shift_)?(?:left_|right_)?click$/u, '')
    .replace(/_(?:visible|enabled)$/u, '');
}

function namedAssignments(block: BlockNode, key: string): AssignmentNode[] {
  return childBlocks(block, key).flatMap((child) => assignments(child));
}

const directCostEffects = new Map<string, string>([
  ['add_political_power', 'pol_power'],
  ['add_command_power', 'command_power'],
  ['add_manpower', 'manpower'],
  ['add_stability', 'stability'],
  ['add_war_support', 'war_support'],
]);

function directEffectCosts(block: BlockNode): Record<string, number> {
  const costs: Record<string, number> = {};
  for (const assignment of assignments(block)) {
    const resource = directCostEffects.get(assignment.key.value);
    if (resource === undefined || assignment.value.type !== 'scalar') continue;
    const value = Number(assignment.value.value);
    if (!Number.isFinite(value) || value >= 0) continue;
    costs[resource] = (costs[resource] ?? 0) + -value;
  }
  return costs;
}

function constantTriggerResult(value: SourceValue): boolean | undefined {
  if (value.type !== 'block') return undefined;
  const entries = assignments(value);
  if (entries.length !== 1 || entries[0]?.key.value.toLowerCase() !== 'always') return undefined;
  const result = entries[0].value;
  if (result.type !== 'scalar') return undefined;
  if (result.value.toLowerCase() === 'yes') return true;
  if (result.value.toLowerCase() === 'no') return false;
  return undefined;
}

function indexFocusInlays(
  document: SourceDocument,
  file: ScannedFile,
  fileNodeId: string,
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  scriptedGuis: ScriptedGuiDefinition[],
): void {
  for (const assignment of assignments(document.root)) {
    if (assignment.value.type !== 'block') continue;
    const block = assignment.value;
    const windowName = firstScalarInsensitive(block, 'window_name');
    if (windowName === undefined) continue;
    const name = assignment.key.value;
    const id = deterministicId('scripted_gui', { path: file.displayPath, name });
    const location = nodeLocation(document, assignment, name);
    const imageDefinitions: NonNullable<ScriptedGuiDefinition['imageDefinitions']> =
      namedAssignments(block, 'scripted_images').flatMap((image) =>
        image.value.type !== 'block'
          ? []
          : [
              {
                elementName: image.key.value,
                location: nodeLocation(document, image, image.key.value),
                choices: assignments(image.value).map((choice) => ({
                  spriteName: choice.key.value,
                  conditionExpression:
                    choice.value.type === 'block'
                      ? raw(document, choice.value)
                      : `{ always = ${choice.value.value} }`,
                  location: nodeLocation(document, choice, choice.key.value),
                })),
              },
            ],
      );
    const triggerDefinitions: ScriptedGuiTriggerDefinition[] = [];
    const effectDefinitions: ScriptedGuiDefinition['effectDefinitions'] = [];
    for (const button of namedAssignments(block, 'scripted_buttons')) {
      if (button.value.type !== 'block') continue;
      const available = childBlocks(button.value, 'available')[0];
      const effect = childBlocks(button.value, 'click_effect')[0];
      if (available !== undefined) {
        const triggerName = `${button.key.value}_click_enabled`;
        const constantResult = constantTriggerResult(available);
        triggerDefinitions.push({
          name: triggerName,
          elementName: button.key.value,
          rawSource: `${triggerName} = ${raw(document, available)}`,
          conditionExpression: raw(document, available),
          location: nodeLocation(document, button, button.key.value),
          ...(constantResult === undefined ? {} : { constantResult }),
        });
      }
      if (effect !== undefined)
        effectDefinitions.push({
          name: `${button.key.value}_click`,
          elementName: button.key.value,
          costs: directEffectCosts(effect),
          rawSource: raw(document, effect),
          location: nodeLocation(document, button, button.key.value),
        });
    }
    const propertyDefinitions: ScriptedGuiDefinition['propertyDefinitions'] = namedAssignments(
      block,
      'scripted_progressbars',
    ).map((bar) => ({
      elementName: bar.key.value,
      attributes:
        bar.value.type === 'block'
          ? (sourceValueToProperty(bar.value, constantsFor(document)) as Record<
              string,
              GuiPropertyValue
            >)
          : {},
      rawSource: raw(document, bar),
      location: nodeLocation(document, bar, bar.key.value),
    }));
    const visible = childBlocks(block, 'visible')[0];
    const definition: ScriptedGuiDefinition = {
      id,
      name,
      sourcePath: file.displayPath,
      location,
      windowName,
      contextType: 'country_context',
      interfaceKind: 'focus-inlay',
      internal: boolScalar(block, 'internal') ?? false,
      ...(visible === undefined ? {} : { visibleExpression: raw(document, visible) }),
      effects: effectDefinitions.map(({ name }) => name),
      effectDefinitions,
      triggers: triggerDefinitions.map(({ name }) => name),
      triggerDefinitions,
      properties: [
        ...new Set([
          ...imageDefinitions.map(({ elementName }) => elementName),
          ...propertyDefinitions.map(({ elementName }) => elementName),
        ]),
      ],
      propertyDefinitions,
      dynamicLists: [],
      dynamicListDefinitions: [],
      aiWeights: [],
      aiEnabled: false,
      rawSource: raw(document, assignment),
      imageDefinitions,
    };
    addDomainEntry(scriptedGuis, definition, 'focus inlay');
    addNode(nodes, {
      id,
      name,
      kind: 'scripted_gui',
      path: file.displayPath,
      location,
      metadata: { interfaceKind: 'focus-inlay', internal: definition.internal!, windowName },
    });
    addEdge(edges, 'contains', fileNodeId, id, true, {}, location);
    for (const [kind, actions] of [
      ['scripted_effect', definition.effects],
      ['scripted_trigger', definition.triggers],
    ] as const) {
      for (const action of actions) {
        const childId = deterministicId(kind === 'scripted_effect' ? 'gui_effect' : 'gui_trigger', {
          id,
          [kind === 'scripted_effect' ? 'effect' : 'trigger']: action,
        });
        addNode(nodes, {
          id: childId,
          name: action,
          kind,
          path: file.displayPath,
          metadata: { scriptedGui: name, element: actionElementName(action) },
        });
        addEdge(edges, 'contains', id, childId, true);
      }
    }
  }
}

function indexScriptedGuis(
  document: SourceDocument,
  file: ScannedFile,
  fileNodeId: string,
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  scriptedGuis: ScriptedGuiDefinition[],
): void {
  for (const root of childBlocks(document.root, 'scripted_gui')) {
    for (const assignment of assignments(root)) {
      if (assignment.value.type !== 'block') continue;
      const block = assignment.value;
      const name = assignment.key.value;
      const id = deterministicId('scripted_gui', { path: file.displayPath, name });
      const effectAssignments = namedAssignments(block, 'effects');
      const effectDefinitions = effectAssignments.map((effect) => ({
        name: effect.key.value,
        elementName: actionElementName(effect.key.value),
        costs: effect.value.type === 'block' ? directEffectCosts(effect.value) : {},
        rawSource: raw(document, effect),
        location: nodeLocation(document, effect, effect.key.value),
      }));
      const effects = effectDefinitions.map(({ name: effect }) => effect);
      const triggerDefinitions: ScriptedGuiTriggerDefinition[] = namedAssignments(
        block,
        'triggers',
      ).map((trigger) => {
        const constantResult = constantTriggerResult(trigger.value);
        return {
          name: trigger.key.value,
          elementName: actionElementName(trigger.key.value),
          ...(constantResult === undefined ? {} : { constantResult }),
          rawSource: raw(document, trigger),
          conditionExpression: raw(document, trigger.value),
          location: nodeLocation(document, trigger, trigger.key.value),
        };
      });
      const triggers = triggerDefinitions.map(({ name: trigger }) => trigger);
      const propertyAssignments = namedAssignments(block, 'properties');
      const properties = propertyAssignments.map(({ key }) => key.value);
      const propertyDefinitions = propertyAssignments.map((property) => ({
        elementName: property.key.value,
        attributes:
          property.value.type === 'block'
            ? (sourceValueToProperty(property.value, constantsFor(document)) as Record<
                string,
                GuiPropertyValue
              >)
            : {},
        rawSource: raw(document, property),
        location: nodeLocation(document, property, property.key.value),
      }));
      const dynamicListDefinitions: ScriptedGuiDynamicListDefinition[] = namedAssignments(
        block,
        'dynamic_lists',
      ).map((dynamicList) => {
        const entryContainer =
          dynamicList.value.type === 'block'
            ? firstScalarInsensitive(dynamicList.value, 'entry_container')
            : undefined;
        const countryScopeEntryContainer =
          dynamicList.value.type === 'block'
            ? firstScalarInsensitive(dynamicList.value, 'country_scope_entry_container')
            : undefined;
        return {
          name: dynamicList.key.value,
          ...(entryContainer === undefined ? {} : { entryContainer }),
          ...(countryScopeEntryContainer === undefined ? {} : { countryScopeEntryContainer }),
          rawSource: raw(document, dynamicList),
          location: nodeLocation(document, dynamicList, dynamicList.key.value),
        };
      });
      const dynamicLists = dynamicListDefinitions.map(({ name: dynamicList }) => dynamicList);
      const aiWeights = namedAssignments(block, 'ai_weights').map(({ key }) => key.value);
      const contextType = firstScalarInsensitive(block, 'context_type');
      const windowName = firstScalarInsensitive(block, 'window_name');
      const parentWindowToken = firstScalarInsensitive(block, 'parent_window_token');
      const parentWindowName = firstScalarInsensitive(
        block,
        'parent_window_window',
        'parent_window_name',
      );
      const parentScriptedGui = firstScalarInsensitive(block, 'parent_scripted_gui');
      const visible = childBlocks(block, 'visible')[0];
      const definition: ScriptedGuiDefinition = {
        id,
        name,
        sourcePath: file.displayPath,
        location: nodeLocation(document, assignment, name),
        ...(contextType === undefined ? {} : { contextType }),
        ...(windowName === undefined ? {} : { windowName }),
        ...(parentWindowToken === undefined ? {} : { parentWindowToken }),
        ...(parentWindowName === undefined ? {} : { parentWindowName }),
        ...(parentScriptedGui === undefined ? {} : { parentScriptedGui }),
        ...(visible === undefined ? {} : { visibleExpression: raw(document, visible) }),
        effects: effects.sort((a, b) => compareCodeUnits(a, b)),
        effectDefinitions: effectDefinitions.sort((a, b) => compareCodeUnits(a.name, b.name)),
        triggers: triggers.sort((a, b) => compareCodeUnits(a, b)),
        triggerDefinitions: triggerDefinitions.sort((a, b) => compareCodeUnits(a.name, b.name)),
        properties: properties.sort((a, b) => compareCodeUnits(a, b)),
        propertyDefinitions: propertyDefinitions.sort((a, b) =>
          compareCodeUnits(a.elementName, b.elementName),
        ),
        dynamicLists: dynamicLists.sort((a, b) => compareCodeUnits(a, b)),
        dynamicListDefinitions: dynamicListDefinitions.sort((left, right) =>
          compareCodeUnits(left.name, right.name),
        ),
        aiWeights: aiWeights.sort((a, b) => compareCodeUnits(a, b)),
        aiEnabled:
          childBlocks(block, 'ai_enabled').length > 0 || childBlocks(block, 'ai_check').length > 0,
        rawSource: raw(document, assignment),
      };
      addDomainEntry(scriptedGuis, definition, 'scripted GUI');
      addNode(nodes, {
        id,
        kind: 'scripted_gui',
        name,
        path: file.displayPath,
        ...(definition.location === undefined ? {} : { location: definition.location }),
        metadata: {
          effects: definition.effects,
          triggers: definition.triggers,
          constantTriggers: definition.triggerDefinitions.flatMap(
            ({ name: trigger, elementName, constantResult }) =>
              constantResult === undefined ? [] : [{ trigger, elementName, constantResult }],
          ),
          properties: definition.properties,
          dynamicLists: definition.dynamicLists,
          dynamicListEntryContainers: definition.dynamicListDefinitions.flatMap(
            ({ name: dynamicList, entryContainer, countryScopeEntryContainer }) => [
              ...(entryContainer === undefined
                ? []
                : [{ dynamicList, scope: 'generic', container: entryContainer }]),
              ...(countryScopeEntryContainer === undefined
                ? []
                : [
                    {
                      dynamicList,
                      scope: 'country',
                      container: countryScopeEntryContainer,
                    },
                  ]),
            ],
          ),
          aiWeights: definition.aiWeights,
          aiEnabled: definition.aiEnabled,
        },
      });
      addEdge(edges, 'contains', fileNodeId, id, true, {}, definition.location);
      if (contextType !== undefined) {
        const target = deterministicId('gui_context', contextType);
        if (!nodes.some((node) => node.id === target)) {
          addNode(nodes, {
            id: target,
            kind: 'context',
            name: contextType,
            path: file.displayPath,
            metadata: {},
          });
        }
        addEdge(edges, 'context', id, target, true, {}, definition.location);
      }
      for (const effect of effects) {
        const effectId = deterministicId('gui_effect', { id, effect });
        addNode(nodes, {
          id: effectId,
          kind: 'scripted_effect',
          name: effect,
          path: file.displayPath,
          metadata: { scriptedGui: name, element: actionElementName(effect) },
        });
        addEdge(edges, 'contains', id, effectId, true);
      }
      for (const trigger of triggers) {
        const triggerId = deterministicId('gui_trigger', { id, trigger });
        addNode(nodes, {
          id: triggerId,
          kind: 'scripted_trigger',
          name: trigger,
          path: file.displayPath,
          metadata: { scriptedGui: name, element: actionElementName(trigger) },
        });
        addEdge(edges, 'contains', id, triggerId, true);
      }
    }
  }
}

function indexAnimationSourceManifest(
  file: ScannedFile,
  fileNodeId: string,
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  manifests: GuiAnimationSourceManifest[],
  diagnostics: DiagnosticCollector,
): void {
  const text = file.bytes.toString('utf8');
  const location = locationFor(file.displayPath, text, 0, text.length);
  let value: unknown;
  try {
    value = JSON.parse(text) as unknown;
  } catch (error) {
    diagnostics.push({
      code: 'GUI_ANIMATION_SOURCE_MANIFEST_INVALID',
      severity: 'error',
      category: 'syntax',
      message: `Animation source manifest is not valid JSON: ${error instanceof Error ? error.message : String(error)}`,
      location,
    });
    return;
  }
  const parsed = GuiAnimationSourceManifestSchema.safeParse(value);
  if (!parsed.success) {
    diagnostics.push({
      code: 'GUI_ANIMATION_SOURCE_MANIFEST_INVALID',
      severity: 'error',
      category: 'syntax',
      message: `Animation source manifest does not match schema v1: ${parsed.error.issues
        .map((issue) => `${issue.path.join('.') || '<root>'}: ${issue.message}`)
        .join('; ')}`,
      location,
    });
    return;
  }
  const id = deterministicId('gui_animation_source_manifest', {
    path: file.displayPath,
    sprite: parsed.data.sprite,
  });
  const manifest: GuiAnimationSourceManifest = {
    ...parsed.data,
    id,
    sourcePath: file.displayPath,
    relativePath: file.relativePath,
    location,
  };
  addDomainEntry(manifests, manifest, 'animation source manifest');
  addNode(nodes, {
    id,
    kind: 'animation_source_manifest',
    name: parsed.data.sprite,
    path: file.displayPath,
    location,
    metadata: {
      schemaVersion: parsed.data.schemaVersion,
      projectOwned: parsed.data.projectOwned,
      sheet: parsed.data.sheet.path,
      frameCount: parsed.data.sourceFrames.length,
    },
  });
  addEdge(edges, 'contains', fileNodeId, id, true, {}, location);
}

function linkAnimationSources(
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  manifests: readonly GuiAnimationSourceManifest[],
  sprites: readonly GuiSpriteDefinition[],
  textureNodes: ReadonlyMap<string, string>,
  frameNodes: ReadonlyMap<string, string>,
): void {
  const spritesByName = new Map(
    sprites.map((sprite) => [sprite.name.toLocaleLowerCase('en-US'), sprite]),
  );
  for (const manifest of manifests) {
    const sprite = spritesByName.get(manifest.sprite.toLocaleLowerCase('en-US'));
    addEdge(
      edges,
      'animation_provenance',
      sprite?.id ?? `sprite:${manifest.sprite}`,
      manifest.id,
      sprite !== undefined,
      { sprite: manifest.sprite },
      manifest.location,
    );
    const sheet = textureNodes.get(normalizeAssetPath(manifest.sheet.path));
    addEdge(
      edges,
      'animation_sheet',
      manifest.id,
      sheet ?? `texture:${normalizeAssetPath(manifest.sheet.path)}`,
      sheet !== undefined,
      { texturePath: manifest.sheet.path },
      manifest.location,
    );
    for (const frame of manifest.sourceFrames) {
      const normalized = normalizeAssetPath(frame.path);
      const target = frameNodes.get(normalized);
      addEdge(
        edges,
        'animation_source_frame',
        manifest.id,
        target ?? `animation_source_frame:${normalized}`,
        target !== undefined,
        { texturePath: frame.path },
        manifest.location,
      );
    }
  }
}

function indexScriptedLocalisation(
  document: SourceDocument,
  file: ScannedFile,
  fileNodeId: string,
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  definitions: GuiScriptedLocalisationDefinition[],
): void {
  for (const assignment of assignments(document.root, 'defined_text')) {
    if (assignment.value.type !== 'block') continue;
    const name = firstScalar(assignment.value, 'name')?.value;
    if (name === undefined) continue;
    const choices = childBlocks(assignment.value, 'text').flatMap((textBlock) => {
      const localisationKey = firstScalarInsensitive(
        textBlock,
        'localisation_key',
        'localization_key',
      );
      if (localisationKey === undefined) return [];
      const trigger = childBlocks(textBlock, 'trigger')[0];
      return [
        {
          localisationKey,
          ...(trigger === undefined ? {} : { triggerExpression: raw(document, trigger) }),
          rawSource: raw(document, textBlock),
        },
      ];
    });
    const localisationKeys = choices
      .map(({ localisationKey }) => localisationKey)
      .sort((left, right) => compareCodeUnits(left, right));
    const id = deterministicId('scripted_localisation', { path: file.displayPath, name });
    const location = nodeLocation(document, assignment, name);
    addDomainEntry(
      definitions,
      {
        id,
        name,
        sourcePath: file.displayPath,
        location,
        localisationKeys,
        choices,
        rawSource: raw(document, assignment),
      },
      'scripted localisation',
    );
    addNode(nodes, {
      id,
      kind: 'scripted_localisation',
      name,
      path: file.displayPath,
      location,
      metadata: {
        localisationKeys,
        choices: choices.map(({ localisationKey, triggerExpression }) => ({
          localisationKey,
          ...(triggerExpression === undefined ? {} : { triggerExpression }),
        })),
      },
    });
    addEdge(edges, 'contains', fileNodeId, id, true, {}, location);
  }
}

function indexDecisionEntries(
  document: SourceDocument,
  file: ScannedFile,
  nodes: GuiSourceNode[],
  pendingDecisionEdges: { from: string; target: string; location: SourceLocation }[],
): void {
  if (file.relativePath.toLowerCase().includes('common/scripted_guis/')) return;
  const walk = (block: BlockNode, owner?: string): void => {
    for (const assignment of assignments(block)) {
      const nextOwner =
        assignment.value.type === 'block'
          ? (firstScalar(assignment.value, 'id')?.value ?? assignment.key.value)
          : owner;
      if (assignment.key.value === 'scripted_gui' && assignment.value.type === 'scalar') {
        const category = owner ?? `${file.displayPath}:${assignment.start}`;
        const categoryId = deterministicId('decision_category', {
          path: file.displayPath,
          category,
        });
        if (!nodes.some((node) => node.id === categoryId)) {
          addNode(nodes, {
            id: categoryId,
            kind: 'decision_category',
            name: category,
            path: file.displayPath,
            location: nodeLocation(document, assignment, category),
            metadata: {},
          });
        }
        addDomainEntry(
          pendingDecisionEdges,
          {
            from: categoryId,
            target: assignment.value.value,
            location: nodeLocation(document, assignment, category),
          },
          'pending decision edge',
          GUI_GRAPH_MAX_EDGES,
        );
      }
      if (assignment.value.type === 'block') walk(assignment.value, nextOwner);
    }
  };
  walk(document.root);
}

function linkGraph(
  nodes: GuiSourceNode[],
  edges: GuiSourceEdge[],
  elements: GuiElementDefinition[],
  sprites: GuiSpriteDefinition[],
  fonts: GuiFontDefinition[],
  scriptedGuis: ScriptedGuiDefinition[],
  scriptedLocalisation: GuiScriptedLocalisationDefinition[],
  localisation: GuiLocalisationValue[],
  textureNodes: ReadonlyMap<string, string>,
  fontAssetNodes: ReadonlyMap<string, string>,
  pendingDecisionEdges: { from: string; target: string; location: SourceLocation }[],
): void {
  const spriteByName = new Map(
    sprites.map((sprite) => [sprite.name.toLocaleLowerCase('en-US'), sprite]),
  );
  const fontByName = new Map<string, GuiFontDefinition>();
  for (const font of fonts) {
    const key = font.name.toLocaleLowerCase('en-US');
    const existing = fontByName.get(key);
    const declared = font.kind === 'bitmapfont' || font.kind === 'truetypefont';
    const existingDeclared = existing?.kind === 'bitmapfont' || existing?.kind === 'truetypefont';
    if (
      existing === undefined ||
      (!existingDeclared && declared) ||
      (existingDeclared === declared &&
        ((existing.override && !font.override) ||
          (existing.languages.length > 0 && font.languages.length === 0)))
    )
      fontByName.set(key, font);
  }
  const elementByName = new Map<string, GuiElementDefinition>();
  for (const element of [...elements].sort((a, b) => a.definitionOrder - b.definitionOrder)) {
    if (!elementByName.has(element.name)) elementByName.set(element.name, element);
  }
  const scriptedByName = new Map(scriptedGuis.map((gui) => [gui.name, gui]));
  const localisationByKey = new Map<string, GuiLocalisationValue>();
  for (const entry of localisation)
    if (!localisationByKey.has(entry.key)) localisationByKey.set(entry.key, entry);
  for (const definition of scriptedLocalisation) {
    for (const key of definition.localisationKeys) {
      const entry = localisationByKey.get(key);
      // Vanilla returns sprite names from defined_text (`localization_key = GFX_...`) to pick a
      // sprite or frame at runtime, so a key that names a sprite is a sprite reference.
      const sprite =
        entry === undefined ? spriteByName.get(key.toLocaleLowerCase('en-US')) : undefined;
      if (sprite !== undefined) {
        addEdge(
          edges,
          'uses_sprite',
          definition.id,
          sprite.id,
          true,
          { spriteName: key },
          definition.location,
        );
        continue;
      }
      addEdge(
        edges,
        'uses_localisation',
        definition.id,
        entry === undefined ? `localisation:${key}` : deterministicId('gui_loc', entry),
        entry !== undefined,
        { key },
        definition.location,
      );
    }
  }

  for (const sprite of sprites) {
    for (const [index, texturePath] of [sprite.texturePath, sprite.texturePath2].entries()) {
      if (texturePath === undefined) continue;
      const textureId = textureNodeFor(textureNodes, texturePath);
      addEdge(
        edges,
        'uses_texture',
        sprite.id,
        textureId ?? `texture:${normalizeAssetPath(texturePath)}`,
        textureId !== undefined,
        { texturePath, slot: index + 1 },
        sprite.location,
      );
    }
    const candidates = [
      sprite.staticFallback,
      `${sprite.name}_static`,
      `${sprite.name}_fallback`,
    ].filter((value): value is string => value !== undefined);
    const fallback = candidates
      .map((name) => spriteByName.get(name.toLocaleLowerCase('en-US')))
      .find((value) => value !== undefined);
    if (fallback !== undefined)
      addEdge(edges, 'static_fallback', sprite.id, fallback.id, true, {}, sprite.location);
    else if (sprite.staticFallback !== undefined)
      addEdge(
        edges,
        'static_fallback',
        sprite.id,
        `sprite:${sprite.staticFallback}`,
        false,
        { spriteName: sprite.staticFallback },
        sprite.location,
      );
  }

  for (const font of fonts) {
    for (const assetPath of font.assetPaths) {
      const normalizedAssetPath = normalizeAssetPath(assetPath);
      const assetId =
        fontAssetNodes.get(normalizedAssetPath) ??
        fontAssetNodes.get(`${normalizedAssetPath}.fnt`) ??
        fontAssetNodes.get(`${normalizedAssetPath}.ttf`) ??
        fontAssetNodes.get(`${normalizedAssetPath}.otf`);
      addEdge(
        edges,
        'uses_font',
        font.id,
        assetId ?? `font_asset:${normalizedAssetPath}`,
        assetId !== undefined,
        { assetPath },
        font.location,
      );
    }
  }

  for (const element of elements) {
    const spriteName = [element.attributes.spriteType, element.attributes.quadTextureSprite].find(
      (value): value is string => typeof value === 'string' && value.trim().length > 0,
    );
    if (spriteName !== undefined) {
      const sprite = spriteByName.get(spriteName.toLocaleLowerCase('en-US'));
      addEdge(
        edges,
        'uses_sprite',
        element.id,
        sprite?.id ?? `sprite:${spriteName}`,
        sprite !== undefined,
        { spriteName },
        element.location,
      );
    }
    const fontName = [element.attributes.font, element.attributes.buttonFont].find(
      (value): value is string => typeof value === 'string' && value.trim().length > 0,
    );
    if (fontName !== undefined) {
      const font = fontByName.get(fontName.toLocaleLowerCase('en-US'));
      addEdge(
        edges,
        'uses_font',
        element.id,
        font?.id ?? `font:${fontName}`,
        font !== undefined,
        { fontName },
        element.location,
      );
    }
    for (const key of localisationAttributeNames) {
      const value = localisationAttributeValue(element.attributes, key);
      if (
        typeof value !== 'string' ||
        value.trim().length === 0 ||
        !isStaticGuiLocalisationReference(value)
      )
        continue;
      const entry = localisationByKey.get(value);
      // The game shows a text that matches no key as it is written, so a text that is not in key
      // form ("Title text here!", "--") is plain text, not a missing localisation key.
      if (entry === undefined && !guiTextLooksLikeLocalisationKey(value)) continue;
      addEdge(
        edges,
        'uses_localisation',
        element.id,
        entry === undefined ? `localisation:${value}` : deterministicId('gui_loc', entry),
        entry !== undefined,
        { field: key, key: value },
        element.location,
      );
    }
  }

  for (const gui of scriptedGuis) {
    for (const image of gui.imageDefinitions ?? []) {
      for (const choice of image.choices) {
        const sprite = spriteByName.get(choice.spriteName.toLocaleLowerCase('en-US'));
        addEdge(
          edges,
          'uses_sprite',
          gui.id,
          sprite?.id ?? `sprite:${choice.spriteName}`,
          sprite !== undefined,
          { elementName: image.elementName, spriteName: choice.spriteName },
          choice.location,
        );
      }
    }
    if (gui.windowName !== undefined) {
      const window = elementByName.get(gui.windowName);
      addEdge(
        edges,
        'window',
        gui.id,
        window?.id ?? `gui_element:${gui.windowName}`,
        window !== undefined,
        { windowName: gui.windowName },
        gui.location,
      );
    }
    const parentName = gui.parentWindowName ?? gui.parentWindowToken;
    if (parentName !== undefined) {
      const parent = elementByName.get(parentName);
      const parentId = parent?.id ?? deterministicId('parent_window', parentName);
      if (parent === undefined && !nodes.some((node) => node.id === parentId)) {
        addNode(nodes, {
          id: parentId,
          kind: 'parent_window',
          name: parentName,
          path: gui.sourcePath,
          metadata: {},
        });
      }
      addEdge(
        edges,
        'parent_window',
        gui.id,
        parentId,
        true,
        { token: parent === undefined },
        gui.location,
      );
    }
    if (gui.parentScriptedGui !== undefined) {
      const parent = scriptedByName.get(gui.parentScriptedGui);
      addEdge(
        edges,
        'parent_scripted_gui',
        gui.id,
        parent?.id ?? `scripted_gui:${gui.parentScriptedGui}`,
        parent !== undefined,
        {},
        gui.location,
      );
    }
    for (const effect of gui.effects) {
      const elementName = actionElementName(effect);
      const element = elementByName.get(elementName);
      const effectNode = deterministicId('gui_effect', { id: gui.id, effect });
      addEdge(
        edges,
        'button_effect',
        effectNode,
        element?.id ?? `gui_element:${elementName}`,
        element !== undefined,
        { action: effect },
        gui.location,
      );
    }
    for (const trigger of gui.triggers) {
      const elementName = actionElementName(trigger);
      const element = elementByName.get(elementName);
      const triggerNode = deterministicId('gui_trigger', { id: gui.id, trigger });
      addEdge(
        edges,
        'button_trigger',
        triggerNode,
        element?.id ?? `gui_element:${elementName}`,
        element !== undefined,
        { action: trigger },
        gui.location,
      );
    }
    for (const property of gui.properties) {
      const element = elementByName.get(property);
      addEdge(
        edges,
        'property_target',
        gui.id,
        element?.id ?? `gui_element:${property}`,
        element !== undefined,
        { property },
        gui.location,
      );
    }
    for (const dynamicList of gui.dynamicListDefinitions) {
      for (const [scope, containerName] of [
        ['generic', dynamicList.entryContainer],
        ['country', dynamicList.countryScopeEntryContainer],
      ] as const) {
        if (containerName === undefined) continue;
        const element = elementByName.get(containerName);
        addEdge(
          edges,
          'dynamic_list_template',
          gui.id,
          element?.id ?? `gui_element:${containerName}`,
          element !== undefined,
          { dynamicList: dynamicList.name, scope, containerName },
          dynamicList.location,
        );
      }
    }
  }

  for (const pending of pendingDecisionEdges) {
    const target = scriptedByName.get(pending.target);
    addEdge(
      edges,
      'decision_category_entry',
      pending.from,
      target?.id ?? `scripted_gui:${pending.target}`,
      target !== undefined,
      { scriptedGui: pending.target },
      pending.location,
    );
  }
}

const localisationAttributeNames = [
  'text',
  'context_aware_text',
  'buttonText',
  'pdx_tooltip',
  'pdx_tooltip_delayed',
  'hint_tag',
] as const;

/** Clausewitz keys are case-insensitive: vanilla spells the button label `buttontext`. */
function localisationAttributeValue(attributes: Record<string, unknown>, name: string): unknown {
  const lowered = name.toLowerCase();
  for (const [key, value] of Object.entries(attributes))
    if (key.toLowerCase() === lowered) return value;
  return undefined;
}

/**
 * Whether a GUI text that matches no localisation entry still reads as a key. The game looks a
 * static text up as a key and draws the text itself when nothing matches, without an error.
 * Only a text in the form of a key (the characters a localisation file allows in a key, at least
 * one letter, and an underscore or all capitals, as `MY_WINDOW_TITLE` or `OK`) is reported as a
 * missing key; anything else (`Title text here!`, `--`, `close`) is drawn literally.
 */
export function guiTextLooksLikeLocalisationKey(value: string): boolean {
  return (
    /^[A-Za-z0-9_.-]+$/u.test(value) &&
    /[A-Za-z]/u.test(value) &&
    (value.includes('_') || value === value.toUpperCase())
  );
}

function isStaticGuiLocalisationReference(value: string): boolean {
  const trimmed = value.trim();
  return !(trimmed.startsWith('[') && trimmed.endsWith(']'));
}

function referencedGuiLocalisationKeys(
  elements: readonly GuiElementDefinition[],
  scriptedLocalisation: readonly GuiScriptedLocalisationDefinition[],
): Set<string> {
  const keys = new Set(scriptedLocalisation.flatMap(({ localisationKeys }) => localisationKeys));
  for (const element of elements) {
    for (const attribute of localisationAttributeNames) {
      const value = localisationAttributeValue(element.attributes, attribute);
      if (
        typeof value === 'string' &&
        value.trim().length > 0 &&
        isStaticGuiLocalisationReference(value)
      )
        keys.add(value);
    }
  }
  return keys;
}

function skippedInventoryCouldResolve(edge: GuiSourceEdge, sharedIndex: SymbolIndex): boolean {
  switch (edge.kind) {
    case 'uses_sprite':
    case 'static_fallback':
      return sharedIndex.hasSkippedSourceForKind('sprite');
    case 'uses_localisation':
      return sharedIndex.hasSkippedSourceForKind('localisation');
    case 'uses_font':
      // GFX definition files can contain both sprite and bitmap/outline font definitions.
      return sharedIndex.hasSkippedSourceForKind('sprite');
    case 'window':
    case 'button_effect':
    case 'button_trigger':
    case 'property_target':
    case 'dynamic_list_template':
      return sharedIndex.hasSkippedSourceForKind('gui_element');
    case 'parent_scripted_gui':
    case 'decision_category_entry':
      return sharedIndex.hasSkippedSourceForKind('scripted_gui');
    default:
      return false;
  }
}

function markPartialReferenceEdges(edges: GuiSourceEdge[], sharedIndex: SymbolIndex): void {
  for (const edge of edges) {
    if (!edge.resolved && skippedInventoryCouldResolve(edge, sharedIndex)) {
      edge.partialInventory = true;
    }
  }
}

function* referenceDiagnostics(edges: readonly GuiSourceEdge[]): Iterable<Diagnostic> {
  for (const edge of edges) {
    if (
      edge.resolved ||
      edge.kind === 'uses_texture' ||
      edge.kind === 'animation_sheet' ||
      edge.kind === 'animation_source_frame' ||
      (edge.kind === 'uses_font' && edge.metadata.assetPath !== undefined)
    )
      continue;
    if (
      edge.location !== undefined &&
      !edge.location.path.startsWith('mod:') &&
      !edge.location.path.startsWith('fixture:')
    )
      continue;
    const partial = edge.partialInventory === true;
    yield {
      code: partial ? 'GUI_REFERENCE_UNRESOLVED_PARTIAL' : 'GUI_REFERENCE_UNRESOLVED',
      severity: partial ? ('warning' as const) : ('error' as const),
      category: 'reference' as const,
      message: partial
        ? `The partial GUI inventory cannot resolve ${edge.kind.replaceAll('_', ' ')} reference ${referenceLabel(edge)}; a skipped source could define it`
        : `Unresolved GUI ${edge.kind.replaceAll('_', ' ')} reference: ${referenceLabel(edge)}`,
      ...(edge.location === undefined ? {} : { location: edge.location }),
      details: {
        edgeId: edge.id,
        edgeKind: edge.kind,
        from: edge.from,
        to: edge.to,
        ...(partial ? { partialInventory: true } : {}),
      },
    };
  }
}

function referenceLabel(edge: GuiSourceEdge): string {
  const value =
    edge.metadata.texturePath ??
    edge.metadata.spriteName ??
    edge.metadata.fontName ??
    edge.metadata.key;
  if (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean')
    return String(value);
  return value === undefined ? edge.to : JSON.stringify(value);
}

/** `localisation/replace/**` or `localisation/<language>/replace/**`. */
function inLocalisationReplaceFolder(relativePath: string): boolean {
  const segments = relativePath.replaceAll('\\', '/').toLowerCase().split('/');
  return (
    segments[0] === 'localisation' &&
    ((segments[1] === 'replace' && segments.length > 2) ||
      (segments[2] === 'replace' && segments.length > 3))
  );
}

export function buildGuiSourceGraph(
  files: readonly ScannedFile[],
  providedIndex?: SymbolIndex,
  additionalLocalisationKeys: readonly string[] = [],
  limits: { maximumLocalisationCandidates?: number } = {},
): GuiSourceGraph {
  const sharedIndex = providedIndex ?? new SymbolIndex();
  const activeFiles = files.filter(({ shadowedBy }) => shadowedBy === undefined);
  const nodes: GuiSourceNode[] = [];
  const edges: GuiSourceEdge[] = [];
  const elements: GuiElementDefinition[] = [];
  const sprites: GuiSpriteDefinition[] = [];
  const fonts: GuiFontDefinition[] = [];
  const textColours: Record<string, string> = {};
  const scriptedGuis: ScriptedGuiDefinition[] = [];
  const animationSources: GuiAnimationSourceManifest[] = [];
  const scriptedLocalisation: GuiScriptedLocalisationDefinition[] = [];
  const localisation: GuiLocalisationValue[] = [];
  const diagnostics = new DiagnosticCollector(2_000, {
    code: 'GUI_GRAPH_DIAGNOSTICS_TRUNCATED',
    category: 'layout',
    message: 'GUI source graph diagnostics exceeded the fixed global result ceiling',
  });
  const sourceHashes: Record<string, string> = {};
  const textureNodes = new Map<string, string>();
  const fontAssetNodes = new Map<string, string>();
  const animationFrameNodes = new Map<string, string>();
  const pendingDecisionEdges: { from: string; target: string; location: SourceLocation }[] = [];
  const localisationFiles: Array<{ file: ScannedFile; fileNodeId: string }> = [];
  const fontSets = fontFileGroupSets(activeFiles);

  for (const file of [...activeFiles].sort((a, b) =>
    compareCodeUnits(a.displayPath, b.displayPath),
  )) {
    sourceHashes[file.displayPath] = file.sha256;
    if (sharedIndex.isSourceSkipped(file.displayPath)) continue;
    const kind = fileKind(file);
    let fileNodeId: string | undefined;
    if (kind !== undefined) {
      fileNodeId = deterministicId('gui_file', { kind, path: file.displayPath });
      addNode(nodes, {
        id: fileNodeId,
        kind,
        name: path.posix.basename(file.relativePath),
        path: file.displayPath,
        metadata: { rootKind: file.rootKind, loadOrder: file.loadOrder, sha256: file.sha256 },
      });
    }
    const normalized = normalizeAssetPath(file.relativePath);
    if (normalized.startsWith('hoi4_agent/animation_sources/') && !normalized.endsWith('.json')) {
      const id = deterministicId('gui_animation_source_frame', { path: file.displayPath });
      animationFrameNodes.set(normalized, id);
      addNode(nodes, {
        id,
        kind: 'animation_source_frame',
        name: path.posix.basename(normalized),
        path: file.displayPath,
        metadata: { relativePath: file.relativePath, sha256: file.sha256 },
      });
    }
    if (/\.(?:png|tga|bmp|dds)$/u.test(normalized)) {
      const id = deterministicId('gui_texture', { path: file.displayPath });
      textureNodes.set(normalized, id);
      addNode(nodes, {
        id,
        kind: 'texture',
        name: path.posix.basename(normalized),
        path: file.displayPath,
        metadata: {
          relativePath: file.relativePath,
          format: path.posix.extname(normalized).slice(1),
        },
      });
    }
    if (/\.(?:ttf|otf|ttc|woff|woff2|fnt)$/u.test(normalized)) {
      const id = deterministicId('gui_font_asset', { path: file.displayPath });
      fontAssetNodes.set(normalized, id);
      addNode(nodes, {
        id,
        kind: 'font',
        name: path.posix.basename(normalized),
        path: file.displayPath,
        metadata: { asset: true, relativePath: file.relativePath },
      });
      if (normalized.endsWith('.fnt')) {
        addDomainEntry(
          fonts,
          {
            id,
            name: path.posix.basename(normalized, '.fnt'),
            sourcePath: file.displayPath,
            kind: 'bmfont',
            override: false,
            languages: [],
            assetPaths: [file.relativePath],
          },
          'font',
        );
      }
    }
    if (kind === 'localisation_file' && fileNodeId !== undefined) {
      localisationFiles.push({ file, fileNodeId });
      continue;
    }
    if (kind === 'animation_source_manifest' && fileNodeId !== undefined) {
      indexAnimationSourceManifest(file, fileNodeId, nodes, edges, animationSources, diagnostics);
      continue;
    }
    if (kind === undefined || fileNodeId === undefined) {
      if (/\.(?:txt|gui|gfx)$/u.test(normalized)) {
        const document = parseClausewitz(file.bytes, file.displayPath);
        if (
          providedIndex === undefined &&
          !sharedIndex.recordSourceCoverage(file, document.diagnostics)
        )
          continue;
        if (file.rootKind === 'mod' || file.rootKind === 'fixture')
          diagnostics.pushMany(document.diagnostics);
        if (/^common\/decision(?:s|_categories)\//u.test(normalized))
          indexDecisionEntries(document, file, nodes, pendingDecisionEdges);
      }
      continue;
    }
    const document = parseClausewitz(file.bytes, file.displayPath);
    if (
      providedIndex === undefined &&
      !sharedIndex.recordSourceCoverage(file, document.diagnostics)
    )
      continue;
    if (file.rootKind === 'mod' || file.rootKind === 'fixture')
      diagnostics.pushMany(document.diagnostics);
    if (kind === 'gui_file') indexGuiElements(document, file, fileNodeId, nodes, edges, elements);
    if (kind === 'gfx_file') {
      indexSpritesAndFonts(
        document,
        file,
        fileNodeId,
        nodes,
        edges,
        sprites,
        fonts,
        textColours,
        fontSets,
      );
    }
    if (kind === 'scripted_gui_file') {
      if (normalized.startsWith('common/focus_inlay_windows/'))
        indexFocusInlays(document, file, fileNodeId, nodes, edges, scriptedGuis);
      else indexScriptedGuis(document, file, fileNodeId, nodes, edges, scriptedGuis);
    }
    if (kind === 'scripted_localisation_file') {
      indexScriptedLocalisation(document, file, fileNodeId, nodes, edges, scriptedLocalisation);
    }
    indexDecisionEntries(document, file, nodes, pendingDecisionEdges);
  }

  const referencedLocalisationKeys = referencedGuiLocalisationKeys(elements, scriptedLocalisation);
  for (const key of additionalLocalisationKeys) referencedLocalisationKeys.add(key);
  const maximumCandidates = Math.min(
    GUI_GRAPH_MAX_NODES,
    limits.maximumLocalisationCandidates ?? GUI_GRAPH_MAX_NODES,
  );
  if (!Number.isSafeInteger(maximumCandidates) || maximumCandidates < 1)
    throw new ServiceError(
      'GUI_LOCALISATION_BUDGET_INVALID',
      'Localisation candidate limit must be a positive safe integer',
    );
  let candidateCount = 0;
  const localisationCandidates = new Map<
    string,
    Array<{ value: GuiLocalisationValue; fileNodeId: string }>
  >();
  // The first candidate of a key is the one the game shows: higher load order first, and within
  // one root a file in a `replace` folder before the root's other files.
  for (const { file, fileNodeId } of localisationFiles.sort(
    (left, right) =>
      right.file.loadOrder - left.file.loadOrder ||
      Number(inLocalisationReplaceFolder(right.file.relativePath)) -
        Number(inLocalisationReplaceFolder(left.file.relativePath)) ||
      compareCodeUnits(left.file.displayPath, right.file.displayPath),
  )) {
    const document = parseLocalisation(file.bytes, file.displayPath);
    if (
      providedIndex === undefined &&
      !sharedIndex.recordSourceCoverage(file, document.diagnostics)
    )
      continue;
    if (file.rootKind === 'mod' || file.rootKind === 'fixture')
      diagnostics.pushMany(document.diagnostics);
    for (const entry of document.entries) {
      if (++candidateCount > maximumCandidates)
        throw new ServiceError(
          'GUI_LOCALISATION_BUDGET_BLOCKED',
          'Localisation dependency inventory exceeds the fixed candidate ceiling',
          { maximumCandidates },
        );
      const value: GuiLocalisationValue = {
        key: entry.key,
        language: entry.language,
        value: entry.value,
        sourcePath: file.displayPath,
        location: locationFor(file.displayPath, document.lineIndex, entry.start, entry.end),
      };
      const candidates = localisationCandidates.get(entry.key) ?? [];
      candidates.push({ value, fileNodeId });
      localisationCandidates.set(entry.key, candidates);
    }
  }
  const pendingKeys = [...referencedLocalisationKeys];
  for (const key of pendingKeys) {
    for (const { value, fileNodeId } of localisationCandidates.get(key) ?? []) {
      addDomainEntry(localisation, value, 'localisation');
      const id = deterministicId('gui_loc', value);
      addNode(nodes, {
        id,
        kind: 'localisation',
        name: key,
        path: value.sourcePath,
        ...(value.location === undefined ? {} : { location: value.location }),
        metadata: { language: value.language, value: value.value },
      });
      addEdge(edges, 'contains', fileNodeId, id, true, {}, value.location);
      for (const match of value.value.matchAll(/\$([A-Za-z0-9_.-]+)(?:\|[^$]*)?\$/gu)) {
        const dependency = match[1]!;
        if (!referencedLocalisationKeys.has(dependency)) {
          referencedLocalisationKeys.add(dependency);
          pendingKeys.push(dependency);
        }
      }
    }
  }

  linkGraph(
    nodes,
    edges,
    elements,
    sprites,
    fonts,
    scriptedGuis,
    scriptedLocalisation,
    localisation,
    textureNodes,
    fontAssetNodes,
    pendingDecisionEdges,
  );
  linkAnimationSources(nodes, edges, animationSources, sprites, textureNodes, animationFrameNodes);
  diagnostics.pushMany(sharedIndex.diagnostics);
  if (!sharedIndex.complete) {
    diagnostics.push({
      code: 'GUI_INVENTORY_PARTIAL',
      severity: 'warning',
      category: 'reference',
      message:
        sharedIndex.skippedSourceCount === 0
          ? 'The GUI inventory is incomplete because the shared index reached a fixed record limit'
          : `The GUI inventory skipped ${sharedIndex.skippedSourceCount} over-limit source${sharedIndex.skippedSourceCount === 1 ? '' : 's'}`,
      details: {
        skippedSourceCount: sharedIndex.skippedSourceCount,
        retainedSkippedSources: sharedIndex.skippedSources.length,
        skippedSources: sharedIndex.skippedSources.slice(0, 10).map(({ path, reasonCodes }) => ({
          path,
          reasonCodes,
        })),
      },
    });
  }
  markPartialReferenceEdges(edges, sharedIndex);
  diagnostics.pushMany(referenceDiagnostics(edges));
  if (
    nodes.length > GUI_GRAPH_MAX_NODES ||
    edges.length > GUI_GRAPH_MAX_EDGES ||
    elements.length > GUI_GRAPH_MAX_ELEMENTS
  ) {
    diagnostics.push({
      code: 'GUI_GRAPH_BUDGET_BLOCKED',
      severity: 'blocker',
      category: 'layout',
      message: 'GUI source graph exceeds the fixed graph work ceiling',
      details: {
        nodes: nodes.length,
        maximumNodes: GUI_GRAPH_MAX_NODES,
        edges: edges.length,
        maximumEdges: GUI_GRAPH_MAX_EDGES,
        elements: elements.length,
        maximumElements: GUI_GRAPH_MAX_ELEMENTS,
      },
    });
  }
  nodes.sort((a, b) => compareCodeUnits(a.id, b.id));
  edges.sort((a, b) => compareCodeUnits(a.id, b.id));
  elements.sort((a, b) => a.definitionOrder - b.definitionOrder || compareCodeUnits(a.id, b.id));
  sprites.sort(
    (a, b) => compareCodeUnits(a.name, b.name) || compareCodeUnits(a.sourcePath, b.sourcePath),
  );
  fonts.sort(
    (a, b) => compareCodeUnits(a.name, b.name) || compareCodeUnits(a.sourcePath, b.sourcePath),
  );
  scriptedGuis.sort((a, b) => compareCodeUnits(a.name, b.name));
  animationSources.sort(
    (a, b) => compareCodeUnits(a.sprite, b.sprite) || compareCodeUnits(a.sourcePath, b.sourcePath),
  );
  scriptedLocalisation.sort((a, b) => compareCodeUnits(a.name, b.name));
  localisation.sort(
    (a, b) => compareCodeUnits(a.language, b.language) || compareCodeUnits(a.key, b.key),
  );
  return {
    complete: sharedIndex.complete,
    skippedSourceCount: sharedIndex.skippedSourceCount,
    skippedSources: sharedIndex.skippedSources,
    skippedPossibleSymbolKinds: sharedIndex.skippedPossibleSymbolKinds,
    nodes,
    edges,
    elements,
    sprites,
    fonts,
    textColours: Object.fromEntries(
      Object.entries(textColours).sort(([left], [right]) => compareCodeUnits(left, right)),
    ),
    scriptedGuis,
    animationSources,
    scriptedLocalisation,
    localisation,
    sourceHashes: Object.fromEntries(
      Object.entries(sourceHashes).sort(([left], [right]) => compareCodeUnits(left, right)),
    ),
    filesScanned: [...activeFiles]
      .map(({ displayPath }) => displayPath)
      .sort((a, b) => compareCodeUnits(a, b)),
    diagnostics: sortDiagnostics(diagnostics.values()),
  };
}

/** One key written on a GUI element, or inside one of its nested blocks, as the game reads it. */
export interface GuiElementKeyUse {
  /** The element type as written, for example `iconType`. */
  elementType: string;
  elementName: string;
  /** The element's own location, the same one {@link GuiElementDefinition.location} records. */
  elementLocation: SourceLocation;
  /**
   * The keys of the nested blocks that hold this key, outermost first: empty for a key written
   * on the element itself, `['slider']` inside a scrollbar's slider, `['size']` for the `width`
   * of `size = { width = 1 height = 1 }`, `['background', 'size']` inside a background.
   */
  parents: string[];
  key: string;
  location: SourceLocation;
  /** Whether the key's value is a block (`slider = { ... }`) rather than a value. */
  block: boolean;
  /** A bare word (no `= value`) inside a point block such as `size = { width height }`. */
  bareWord?: boolean;
  /** The value as written without its quotes, when it is not a block. */
  value?: string;
  /** Whether that value is quoted: the game reads some words only bare or in upper case. */
  quoted?: boolean;
  /** Whether the element stands directly in `guiTypes`, not inside another element. */
  topLevel?: boolean;
}

/** Blocks whose entries are coordinates (`x`/`y` or `width`/`height`). */
export const GUI_POINT_BLOCK_KEYS: ReadonlySet<string> = new Set([
  'size',
  'position',
  'bordersize',
  'spacing',
  'margin',
  'slotsize',
  'tilesize',
]);

/**
 * Every key written on each GUI element of a document, with the nested non-element blocks that
 * hold it, in source order. Nested elements are walked as elements of their own; their type key
 * is not a key of the parent. Local constants (`@name = value`) are not keys. A bare word inside a
 * point block is reported with `bareWord`.
 */
export function guiElementKeyUses(document: SourceDocument): GuiElementKeyUse[] {
  const uses: GuiElementKeyUse[] = [];
  const walkKeys = (
    block: BlockNode,
    element: Pick<GuiElementKeyUse, 'elementType' | 'elementName' | 'elementLocation' | 'topLevel'>,
    parents: string[],
  ): void => {
    const pointBlock =
      parents.length > 0 && GUI_POINT_BLOCK_KEYS.has(parents.at(-1)!.toLowerCase());
    for (const entry of block.entries) {
      if (entry.type === 'scalar') {
        if (pointBlock && !/^-?(?:\d+\.?\d*|\.\d+)%?$/u.test(entry.value))
          uses.push({
            ...element,
            parents,
            key: entry.value,
            location: nodeLocation(document, entry),
            block: false,
            bareWord: true,
          });
        continue;
      }
      if (entry.type !== 'assignment') continue;
      if (isGuiElement(entry, element.elementType)) {
        walkElement(entry, element.elementType);
        continue;
      }
      if (entry.key.value.startsWith('@')) continue;
      uses.push({
        ...element,
        parents,
        key: entry.key.value,
        location: nodeLocation(document, entry.key),
        block: entry.value.type === 'block',
        ...(entry.value.type === 'scalar'
          ? { value: entry.value.value, quoted: entry.value.quoted }
          : {}),
      });
      if (entry.value.type === 'block')
        walkKeys(entry.value, element, [...parents, entry.key.value]);
    }
  };
  const walkElement = (assignment: AssignmentNode, parentType?: string): void => {
    if (assignment.value.type !== 'block') return;
    const name = firstScalar(assignment.value, 'name')?.value;
    if (name === undefined || !isGuiElement(assignment, parentType)) {
      walk(assignment.value, parentType);
      return;
    }
    walkKeys(
      assignment.value,
      {
        elementType: assignment.key.value,
        elementName: name,
        elementLocation: nodeLocation(document, assignment, name),
        topLevel: parentType === undefined,
      },
      [],
    );
  };
  const walk = (block: BlockNode, parentType?: string): void => {
    for (const assignment of assignments(block)) walkElement(assignment, parentType);
  };
  walk(document.root);
  return uses;
}
