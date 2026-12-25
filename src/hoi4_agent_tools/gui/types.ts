import type { Diagnostic, SourceLocation } from '../core/diagnostics.js';
import type { ConditionScopeBinding, TriState } from '../core/condition-model.js';
import type { StoredArtifact } from '../core/artifacts.js';
import type { IndexSkippedSource, SymbolKind } from '../core/index.js';
import type { GuiAnimationSourceManifestDocument } from './animation-manifest.js';

export type GuiSourceKind =
  | 'gui_file'
  | 'gfx_file'
  | 'scripted_gui_file'
  | 'scripted_localisation_file'
  | 'localisation_file'
  | 'gui_element'
  | 'sprite'
  | 'texture'
  | 'font'
  | 'localisation'
  | 'scripted_gui'
  | 'scripted_localisation'
  | 'scripted_effect'
  | 'scripted_trigger'
  | 'context'
  | 'parent_window'
  | 'decision_category'
  | 'animation_source_manifest'
  | 'animation_source_frame';

export type GuiEdgeKind =
  | 'contains'
  | 'parent'
  | 'uses_sprite'
  | 'uses_texture'
  | 'uses_font'
  | 'uses_localisation'
  | 'window'
  | 'context'
  | 'parent_window'
  | 'parent_scripted_gui'
  | 'button_effect'
  | 'button_trigger'
  | 'property_target'
  | 'dynamic_list_template'
  | 'decision_category_entry'
  | 'static_fallback'
  | 'animation_provenance'
  | 'animation_source_frame'
  | 'animation_sheet';

export type GuiPropertyValue =
  string | number | boolean | GuiPropertyValue[] | { [key: string]: GuiPropertyValue };

export interface GuiSourceNode {
  id: string;
  kind: GuiSourceKind;
  name: string;
  path: string;
  location?: SourceLocation;
  metadata: Record<string, GuiPropertyValue>;
}

export interface GuiSourceEdge {
  id: string;
  kind: GuiEdgeKind;
  from: string;
  to: string;
  resolved: boolean;
  partialInventory?: boolean;
  location?: SourceLocation;
  metadata: Record<string, GuiPropertyValue>;
}

export interface GuiSpriteDefinition {
  id: string;
  name: string;
  sourcePath: string;
  location?: SourceLocation;
  spriteType: string;
  texturePath?: string;
  texturePath2?: string;
  primaryColour?: string;
  secondaryColour?: string;
  pieRadius?: number;
  pieColours?: string[];
  frameCount: number;
  frameAnimated: boolean;
  animationRateFps?: number;
  looping?: boolean;
  playOnShow?: boolean;
  pauseOnLoop?: number;
  effectFile?: string;
  shaderFeatures?: string[];
  staticFallback?: string;
  declaredSize?: GuiSize;
  borderSize?: GuiSize;
  tilingCenter?: boolean;
  horizontal?: boolean;
  steps?: number;
  rawSource: string;
}

export type GuiFontKind = 'outline' | 'bmfont' | 'bitmapfont' | 'truetypefont' | 'unknown';

export interface GuiFontDefinition {
  id: string;
  name: string;
  sourcePath: string;
  location?: SourceLocation;
  kind: GuiFontKind;
  override: boolean;
  languages: string[];
  assetPaths: string[];
  size?: number;
  colour?: string;
  borderColour?: string;
  textColours?: Record<string, string>;
  rawSource?: string;
  /** `truetypefont`: the name of the `fontfiles` set of `gfx/fonts/*.font` it draws with. */
  fontFiles?: string;
  /** `truetypefont`: the groups of that set, each with its languages and files in order. */
  fontFileGroups?: GuiFontFileGroup[];
  /** `truetypefont`: declared line height and baseline (from the line's top), in pixels. */
  lineHeight?: number;
  baseline?: number;
  /** `antialias = no` draws hard-edged glyphs. */
  antialias?: boolean;
  languageOverrides?: GuiFontLanguageOverride[];
}

export interface GuiFontFileGroup {
  languages: string[];
  files: string[];
}

export interface GuiFontLanguageOverride {
  languages: string[];
  size?: number;
  lineHeight?: number;
  baseline?: number;
  antialias?: boolean;
  colour?: string;
  borderColour?: string;
}

export interface GuiPoint {
  x: number;
  y: number;
}

export interface GuiSize {
  width: number;
  height: number;
}

export interface GuiInsets {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export interface GuiElementDefinition {
  id: string;
  /** Source owner for renderer-instantiated native background/control parts. */
  sourceOwnerId?: string;
  name: string;
  elementType: string;
  sourcePath: string;
  location?: SourceLocation;
  parentId?: string;
  childIds: string[];
  attributes: Record<string, GuiPropertyValue>;
  unsupportedAttributes: string[];
  rawSource: string;
  definitionOrder: number;
}

export interface ScriptedGuiDefinition {
  id: string;
  name: string;
  sourcePath: string;
  location?: SourceLocation;
  contextType?: string;
  windowName?: string;
  parentWindowToken?: string;
  parentWindowName?: string;
  parentScriptedGui?: string;
  visibleExpression?: string;
  effects: string[];
  effectDefinitions: ScriptedGuiEffectDefinition[];
  triggers: string[];
  triggerDefinitions: ScriptedGuiTriggerDefinition[];
  properties: string[];
  propertyDefinitions: ScriptedGuiPropertyDefinition[];
  dynamicLists: string[];
  dynamicListDefinitions: ScriptedGuiDynamicListDefinition[];
  aiWeights: string[];
  aiEnabled: boolean;
  rawSource: string;
  interfaceKind?: 'focus-inlay';
  internal?: boolean;
  imageDefinitions?: {
    elementName: string;
    choices: { spriteName: string; conditionExpression: string; location?: SourceLocation }[];
    location?: SourceLocation;
  }[];
}

export interface ScriptedGuiPropertyDefinition {
  elementName: string;
  attributes: Record<string, GuiPropertyValue>;
  rawSource: string;
  location?: SourceLocation;
}

export interface ScriptedGuiDynamicListDefinition {
  name: string;
  entryContainer?: string;
  countryScopeEntryContainer?: string;
  rawSource: string;
  location?: SourceLocation;
}

export interface ScriptedGuiEffectDefinition {
  name: string;
  elementName: string;
  costs: Record<string, number>;
  rawSource: string;
  location?: SourceLocation;
}

export interface ScriptedGuiTriggerDefinition {
  name: string;
  elementName: string;
  constantResult?: boolean;
  rawSource: string;
  conditionExpression?: string;
  location?: SourceLocation;
}

export interface GuiAnimationSourceManifest extends GuiAnimationSourceManifestDocument {
  id: string;
  sourcePath: string;
  relativePath: string;
  location?: SourceLocation;
}

export interface GuiLocalisationValue {
  key: string;
  language: string;
  value: string;
  sourcePath: string;
  location?: SourceLocation;
}

export interface GuiScriptedLocalisationDefinition {
  id: string;
  name: string;
  sourcePath: string;
  location?: SourceLocation;
  localisationKeys: string[];
  choices: GuiScriptedLocalisationChoice[];
  rawSource: string;
}

export interface GuiScriptedLocalisationChoice {
  localisationKey: string;
  triggerExpression?: string;
  rawSource: string;
}

export interface GuiSourceGraph {
  complete: boolean;
  skippedSourceCount: number;
  skippedSources: readonly IndexSkippedSource[];
  skippedPossibleSymbolKinds: readonly SymbolKind[];
  nodes: GuiSourceNode[];
  edges: GuiSourceEdge[];
  elements: GuiElementDefinition[];
  sprites: GuiSpriteDefinition[];
  fonts: GuiFontDefinition[];
  textColours: Record<string, string>;
  scriptedGuis: ScriptedGuiDefinition[];
  animationSources: GuiAnimationSourceManifest[];
  scriptedLocalisation: GuiScriptedLocalisationDefinition[];
  localisation: GuiLocalisationValue[];
  sourceHashes: Record<string, string>;
  filesScanned: string[];
  diagnostics: Diagnostic[];
}

export type GuiPreviewState =
  | 'normal'
  | 'hover'
  | 'selected'
  | 'locked'
  | 'disabled'
  | 'warning'
  | 'active'
  | 'completed'
  | 'empty-list'
  | 'full-list'
  | 'minimum-value'
  | 'maximum-value'
  | 'long-text'
  | 'missing-localisation';

export interface GuiScenarioExpectations {
  visible: string[];
  hidden: string[];
  containedBy: Record<string, string>;
  centeredOn: Record<string, string>;
}

export interface GuiPreviewScenario {
  id: string;
  /** Caller-declared immediate tooltip preview; coordinates, width and padding are viewport pixels. */
  tooltip?: { target: string; x: number; y: number; width: number; padding: number };
  date?: string;
  controls?: Record<string, string>;
  description?: string;
  resolution: GuiSize;
  uiScale: number;
  state: GuiPreviewState;
  language: string;
  animationTimeSeconds: number;
  visibleTimeSeconds?: number;
  country?: Record<string, string | number | boolean>;
  stateValues?: Record<string, string | number | boolean>;
  scopes?: Record<string, ConditionScopeBinding>;
  conditionResults?: {
    token: string;
    sourcePath: string;
    state: TriState;
    localisationKey?: string;
    unresolved: string[];
  }[];
  variables: Record<string, number>;
  flags: Record<string, boolean>;
  /** Undeclared flags are unset, as on a country that never received them, instead of unknown. */
  closedFlags?: boolean;
  /** `transparent` renders without the preview backdrop, for compositing. */
  background?: 'scene' | 'transparent';
  lists: Record<string, Record<string, string | number | boolean>[]>;
  localisation: Record<string, string>;
  values: Record<string, string | number | boolean>;
  scriptedGui: Record<string, string | number | boolean>;
  visibility: Record<string, boolean>;
  elementStates: Record<string, GuiPreviewState>;
  selectedFrames: Record<string, number>;
  scrollOffsets: Record<string, number>;
  guiCosts: Record<string, number>;
  scriptCosts: Record<string, number>;
  expectations: GuiScenarioExpectations;
}

export interface GuiGeneratedScenarioOptions {
  enabled: boolean;
  count: number;
  seed: string;
  idPrefix: string;
  preservePlaceholder: boolean;
  numericMinimum: number;
  numericMaximum: number;
  integerValues: boolean;
  listRowsMinimum: number;
  listRowsMaximum: number;
  trueProbability: number;
  visibility: 'show-all' | 'varied';
  elementStates: 'normal' | 'varied';
  textSamples: string[];
}

export interface GuiRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface GuiTextLayout {
  text: string;
  lines: string[];
  lineWidths: number[];
  lineHeight: number;
  fontSize: number;
  measuredWidth: number;
  measuredHeight: number;
  metricSource: 'fontkit' | 'bmfont' | 'approximation';
  horizontalAlignment: 'left' | 'center' | 'right';
  verticalAlignment: 'top' | 'center' | 'bottom';
  fontName?: string;
  colour?: string;
  borderColour?: string;
  glyphLines: GuiTextGlyphLine[];
  overflowX: boolean;
  overflowY: boolean;
  fixedSize: boolean;
  unresolvedTokens: string[];
  colourRuns?: GuiTextColourRun[][];
  inlineIcons?: GuiTextInlineIcon[];
}

export interface GuiTextInlineIcon {
  token: string;
  spriteName: string;
  lineIndex: number;
  offsetX: number;
  width: number;
  height: number;
  sprite?: GuiTextureFrame;
}

export interface GuiTextColourRun {
  text: string;
  colour: string;
  offsetX: number;
  width: number;
}

export interface GuiOutlineTextGlyph {
  kind: 'outline';
  key: string;
  path: string;
  x: number;
  y: number;
  scale: number;
}

export interface GuiBitmapTextGlyph {
  kind: 'bitmap';
  key: string;
  dataUri: string;
  borderDataUri?: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface GuiTextGlyphLine {
  source: 'fontkit-path' | 'bmfont-atlas' | 'deterministic-fallback';
  sourceHash: string;
  width: number;
  baseline: number;
  baselineModelled: boolean;
  glyphs: Array<GuiOutlineTextGlyph | GuiBitmapTextGlyph>;
  missingGlyphs: number[];
}

export interface GuiTextureFrame {
  spriteName: string;
  texturePath: string;
  frame: number;
  frameCount: number;
  width: number;
  height: number;
  dataUri?: string;
  format: string;
  supported: boolean;
  reason?: string;
  /** How a frame width that is not a whole number of pixels was rounded. */
  rounding?: string;
}

export type GuiSpriteRenderMode =
  'stretch' | 'cornered-tile' | 'progressbar' | 'masked-shield' | 'piechart';

export interface GuiSpriteShader {
  sourcePath: string;
  sourceHash: string;
  effect: 'Up' | 'Over' | 'Down' | 'Disable';
  entryPoint: string;
  textureFiltering: { magnification: 'linear' | 'nearest'; minification: 'linear' | 'nearest' };
  /** Four row-major affine RGBA rows, each with a fifth constant coefficient. */
  colourMatrix: number[];
}

export interface GuiProgressShader {
  sourcePath: string;
  sourceHash: string;
  effect: 'Color' | 'Texture';
  entryPoint: string;
  composition: 'threshold';
  textureFiltering?: GuiSpriteShader['textureFiltering'];
}

export interface GuiSceneElement {
  id: string;
  sourceId: string;
  name: string;
  elementType: string;
  parentId?: string;
  depth: number;
  zIndex: number;
  visible: boolean;
  visibilityReason?: 'visible' | 'parent_hidden' | 'visibility_false' | 'outside_clip';
  /** Visibility established by the scenario; preview appearance can remain visible when unresolved. */
  visibilityStatus?: 'shown' | 'hidden' | 'unresolved';
  visibilityStatusReason?: string;
  clickable: boolean;
  /** Confirmed scenario availability; unresolved source triggers never verify a click. */
  enablement?: 'enabled' | 'disabled' | 'unresolved';
  enablementReason?: string;
  disabledReason?: 'hidden' | 'click_through' | 'scenario_state' | 'scripted_enabled_false';
  clickThrough: boolean;
  rect: GuiRect;
  unclippedRect: GuiRect;
  clipRect?: GuiRect;
  clipped: boolean;
  scale: number;
  state: GuiPreviewState;
  progressRatio?: number;
  scroll?: {
    viewport: GuiRect;
    contentWidth: number;
    contentHeight: number;
    offsetX: number;
    offsetY: number;
    maximumX: number;
    maximumY: number;
  };
  sprite?: GuiTextureFrame;
  secondarySprite?: GuiTextureFrame;
  spriteRenderMode?: GuiSpriteRenderMode;
  spriteShader?: GuiSpriteShader;
  progressShader?: GuiProgressShader;
  progressColours?: { first: string; second: string };
  pieSlices?: { share: number; colour: string }[];
  /** Where the sprite is drawn when that is not the element's rectangle, such as on a button. */
  spriteRect?: GuiRect;
  spriteBorderSize?: GuiSize;
  spriteTilingCenter?: boolean;
  progressHorizontal?: boolean;
  text?: GuiTextLayout;
  sourcePath: string;
  location?: SourceLocation;
  unsupportedAttributes: string[];
  rowIndex?: number;
}

export type FidelityCategory =
  'modelled' | 'approximated' | 'ignored' | 'missing' | 'unsupported' | 'unresolved';

export interface FidelityItem {
  field: string;
  detail: string;
  elementId?: string;
  sourcePath?: string;
}

export type FidelityReport = Record<FidelityCategory, FidelityItem[]>;

export interface GuiScene {
  windowName: string;
  scenario: GuiPreviewScenario;
  resolution: GuiSize;
  elements: GuiSceneElement[];
  tooltipPreview?: {
    targetId: string;
    localisationKey: string;
    placement: 'caller-declared';
    /** Background rectangle and sprite, sized from the measured text plus caller padding. */
    element: GuiSceneElement;
    /** Text in the background's caller-declared inset, using the existing text layout. */
    textElement: GuiSceneElement;
  };
  bounds: GuiRect;
  fidelity: FidelityReport;
  diagnostics: Diagnostic[];
  sourceRevision: string;
}

export type GuiRenderVariant = 'full' | 'cropped' | 'annotated' | 'click-regions' | 'source-map';

export interface GuiRenderedImage {
  variant: GuiRenderVariant;
  svg: string;
  png: Buffer;
  width: number;
  height: number;
}

export interface GuiRenderResult {
  scene: GuiScene;
  images: GuiRenderedImage[];
  hierarchySvg: string;
  layoutJson: string;
  scenarioJson: string;
  diagnostics: Diagnostic[];
  fidelity: FidelityReport;
}

export interface GuiComparisonResult {
  width: number;
  height: number;
  changedPixels: number;
  changedRatio: number;
  png: Buffer;
  json: string;
}

export interface GuiArtifactSet {
  artifacts: StoredArtifact[];
  filesScanned: string[];
  render: GuiRenderResult;
  scenarioScenes: GuiScene[];
  stateScenes: GuiScene[];
  resolutionScenes: GuiScene[];
  comparison: GuiComparisonResult;
  sourceComparison?: GuiComparisonResult;
  validation: GuiValidationResult;
}

export interface GuiValidationResult {
  diagnostics: Diagnostic[];
  checks: { id: string; passed: boolean; message: string }[];
}

export const fidelityCategories: readonly FidelityCategory[] = [
  'modelled',
  'approximated',
  'ignored',
  'missing',
  'unsupported',
  'unresolved',
];

export function emptyFidelityReport(): FidelityReport {
  return {
    modelled: [],
    approximated: [],
    ignored: [],
    missing: [],
    unsupported: [],
    unresolved: [],
  };
}
