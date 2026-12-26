import sharp from '../core/lazy-native.js';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import {
  ArtifactStore,
  boundedSourceHashEvidence,
  publicArtifactLink,
  type ArtifactProvenance,
  type ArtifactWrite,
  type StoredArtifact,
} from '../core/artifacts.js';
import {
  compareCodeUnits,
  canonicalJson,
  deterministicId,
  hashCanonical,
  sha256Bytes,
} from '../core/canonical.js';
import { DiagnosticCollector } from '../core/diagnostic-collector.js';
import type { Diagnostic } from '../core/diagnostics.js';
import { sortDiagnostics } from '../core/diagnostics.js';
import { CoreEngine } from '../core/engine.js';
import type { SymbolIndex } from '../core/index.js';
import { ClausewitzEvaluationDefinitions } from '../core/clausewitz-evaluation.js';
import { assertRenderDimensions, RenderBudget, RENDER_MAX_PIXELS } from '../core/render-budget.js';
import { escapeFileGlob } from '../core/file-glob.js';
import { renderStage, type RenderProgress } from '../core/render-progress.js';
import { ServiceError, type ArtifactLink } from '../core/result.js';
import type { ScannedFile } from '../core/scanner.js';
import { WorkspaceScanner } from '../core/scanner.js';
import {
  applyReplacements,
  decodeSource,
  encodeSource,
  parseClausewitz,
  parseLocalisation,
  SOURCE_MAX_BYTES,
  sourcePartialLimitDiagnostics,
  type SourceReplacement,
} from '../core/source/index.js';
import {
  readDependenciesFromScannedFiles,
  type TransactionManager,
  type TransactionManifest,
} from '../core/transactions.js';
import { TRANSACTION_MAX_DIAGNOSTICS } from '../core/transaction-limits.js';
import type { ResolvedWorkspace, WorkspaceResolver } from '../core/workspace.js';
import { PACKAGE_VERSION } from '../version.js';
import { isSafeAnimationSourcePath } from './animation-manifest.js';
import { GuiAssetCatalog, parseBmFont } from './assets.js';
import {
  resolveNativeCountryState,
  scenarioCountryTag,
  scenarioDate,
  scenarioNeedsCountryHistory,
} from './native-state.js';
import {
  countryLeaderPortrait,
  countrySlots,
  countrySlotSourcePatterns,
  ideologyIconSpriteName,
} from './country-slots.js';
import { projectGuiGraphForArtifact } from './inspection-artifact.js';
import { buildGuiScene } from './layout.js';
import {
  GUI_TEXT_PACKAGE_MAX_BYTES,
  GUI_TEXT_PACKAGE_MAX_FILES,
  GUI_VALIDATION_MAX_DIAGNOSTICS,
} from './limits.js';
import {
  compareGuiImages,
  galleryDimensions,
  HIERARCHY_MAX_ROWS,
  renderGallerySvg,
  renderGuiScene,
  type GalleryItem,
} from './renderer.js';
import {
  generatedCountryTags,
  generateGuiPreviewScenarios,
  resolveScenarioScriptedLocalisation,
} from './scenario-generator.js';
import { parseGeneratedScenarioOptions, parsePreviewScenario } from './scenario.js';
import { buildGuiSourceGraph } from './source-graph.js';
import { trueTypeForLanguage } from './font-catalog.js';
import {
  guiEngineKeyDiagnostics,
  guiEngineKeyInventory,
  guiScrollbarTypes,
} from './engine-keys.js';
import { assertGuiSourcePatchesSafe } from './source-patch.js';
import type {
  GuiArtifactSet,
  GuiComparisonResult,
  GuiPreviewScenario,
  GuiPreviewState,
  GuiRenderResult,
  GuiScene,
  GuiSourceGraph,
  GuiValidationResult,
} from './types.js';
import { validateGuiScene, validateResolutionDrift, validateStateMatrix } from './validators.js';

const staticGuiDefinitionPatterns = [
  'common/focus_inlay_windows/**/*.txt',
  'common/scripted_triggers/**/*.txt',
  'common/script_constants/**/*.txt',
  'common/scripted_localisation/**/*.txt',
  'common/decisions/**/*.txt',
  'common/decision_categories/**/*.txt',
  'fonts/**/*.{gfx,txt}',
  // Game 1.20.3 and later: the font file sets that `truetypefont` entries name.
  'gfx/fonts/*.font',
  'hoi4_agent/animation_sources/**/*.json',
] as const;

const GUI_TRANSACTION_PHASE_DIAGNOSTIC_BUDGET = Math.floor(TRANSACTION_MAX_DIAGNOSTICS / 3);

type GuiTextPackageFileKind = 'gui' | 'gfx' | 'scripted-gui' | 'localisation';

export interface GuiTextPackageFileInput {
  relativePath: string;
  source: string;
}

interface PreparedGuiTextPackageFile {
  relativePath: string;
  kind: GuiTextPackageFileKind;
  bytes: Buffer;
  absolutePath: string;
  loadOrder: number;
}

function hardDiagnostic(diagnostic: Diagnostic): boolean {
  return diagnostic.severity === 'error' || diagnostic.severity === 'blocker';
}

export function boundedGuiTransactionDiagnostics(
  diagnostics: readonly Diagnostic[],
  maximumDiagnostics: number,
  evidenceArtifactName?: string,
): Diagnostic[] {
  if (diagnostics.length <= maximumDiagnostics) return [...diagnostics];
  if (maximumDiagnostics <= 0) return [];
  const retainedLimit = maximumDiagnostics - 1;
  const hard = diagnostics.filter(hardDiagnostic);
  const retainedHard = hard.slice(0, retainedLimit);
  const retainedHardSet = new Set(retainedHard);
  const retainedSoft = diagnostics
    .filter((diagnostic) => !hardDiagnostic(diagnostic) && !retainedHardSet.has(diagnostic))
    .slice(0, retainedLimit - retainedHard.length);
  const omittedHard = hard.length - retainedHard.length;
  return [
    ...retainedHard,
    ...retainedSoft,
    {
      code: 'GUI_REWRITE_DIAGNOSTICS_TRUNCATED',
      severity: omittedHard > 0 ? 'blocker' : 'warning',
      category: 'validation',
      message:
        evidenceArtifactName === undefined
          ? `GUI rewrite validation produced ${diagnostics.length} diagnostics; transaction evidence retains the highest-priority ${maximumDiagnostics}`
          : `GUI rewrite validation produced ${diagnostics.length} diagnostics; complete evidence is stored in ${evidenceArtifactName}`,
      details: {
        total: diagnostics.length,
        returned: maximumDiagnostics,
        omitted: diagnostics.length - retainedLimit,
        omittedHard,
        ...(evidenceArtifactName === undefined ? {} : { evidenceArtifactName }),
      },
    },
  ];
}

function normalizeConfiguredRoot(value: string): string {
  const normalized = value.replaceAll('\\', '/').replace(/^\.\//u, '').replace(/\/$/u, '');
  if (!isSafeAnimationSourcePath(normalized)) {
    throw new ServiceError(
      'GUI_CONFIGURED_ROOT_INVALID',
      `GUI source root must be a safe workspace-relative path: ${value}`,
    );
  }
  return normalized;
}

function portableSourcePathKey(value: string): string {
  return value.toLocaleLowerCase('en-US');
}

function pathIsUnder(relativePath: string, roots: readonly string[]): boolean {
  const candidate = portableSourcePathKey(relativePath);
  return roots.some((root) => {
    const normalizedRoot = portableSourcePathKey(normalizeConfiguredRoot(root));
    return candidate.startsWith(`${normalizedRoot}/`);
  });
}

function guiTextPackageFileKind(
  workspace: ResolvedWorkspace,
  relativePath: string,
  main: boolean,
): GuiTextPackageFileKind {
  if (
    !isSafeAnimationSourcePath(relativePath) ||
    relativePath.split('/').some((segment) => segment === '.')
  ) {
    throw new ServiceError(
      'GUI_TEXT_PACKAGE_PATH_INVALID',
      'GUI text-package paths must be safe workspace-relative paths using forward slashes',
      { relativePath },
    );
  }
  const lower = relativePath.toLocaleLowerCase('en-US');
  const roots = workspace.registration.roots;
  const kind =
    lower.endsWith('.gui') && pathIsUnder(relativePath, roots.interface)
      ? 'gui'
      : lower.endsWith('.gfx') && pathIsUnder(relativePath, [...roots.interface, ...roots.gfx])
        ? 'gfx'
        : lower.endsWith('.txt') && pathIsUnder(relativePath, roots.scriptedGui)
          ? 'scripted-gui'
          : lower.endsWith('.yml') && pathIsUnder(relativePath, roots.localisation)
            ? 'localisation'
            : undefined;
  if (kind === undefined || (main && kind !== 'gui')) {
    throw new ServiceError(
      'GUI_TEXT_PACKAGE_PATH_UNSUPPORTED',
      main
        ? 'The main GUI text-package file must be a .gui file under a configured interface root'
        : 'Additional GUI text-package files must be interface .gui/.gfx, configured GFX .gfx, common/scripted_guis .txt, or localisation .yml files',
      { relativePath },
    );
  }
  return kind;
}

function parseGuiTextPackageFile(
  file: Pick<PreparedGuiTextPackageFile, 'bytes' | 'kind' | 'relativePath'>,
) {
  const sourcePath = `mod:${file.relativePath}`;
  return file.kind === 'localisation'
    ? parseLocalisation(file.bytes, sourcePath)
    : parseClausewitz(file.bytes, sourcePath);
}

function overlayGuiTextPackageFiles(
  files: readonly ScannedFile[],
  prepared: readonly PreparedGuiTextPackageFile[],
): ScannedFile[] {
  const replacements = new Map(
    prepared.map((file) => [portableSourcePathKey(file.relativePath), file] as const),
  );
  const replaced = new Set<string>();
  const proposed = files.map((file) => {
    const key = portableSourcePathKey(file.relativePath);
    const replacement = replacements.get(key);
    if (replacement === undefined) return file;
    const displayPath = `mod:${replacement.relativePath}`;
    if (file.rootKind !== 'mod') return { ...file, shadowedBy: displayPath };
    replaced.add(key);
    const { shadowedBy: _shadowedBy, ...activeFile } = file;
    void _shadowedBy;
    return {
      ...activeFile,
      absolutePath: replacement.absolutePath,
      displayPath,
      relativePath: replacement.relativePath,
      bytes: replacement.bytes,
      size: replacement.bytes.length,
      modifiedMs: 0,
      sha256: sha256Bytes(replacement.bytes),
    };
  });
  for (const replacement of prepared) {
    const key = portableSourcePathKey(replacement.relativePath);
    if (replaced.has(key)) continue;
    proposed.push({
      absolutePath: replacement.absolutePath,
      displayPath: `mod:${replacement.relativePath}`,
      relativePath: replacement.relativePath,
      rootKind: 'mod',
      loadOrder: replacement.loadOrder,
      size: replacement.bytes.length,
      modifiedMs: 0,
      sha256: sha256Bytes(replacement.bytes),
      bytes: replacement.bytes,
    });
  }
  return mergeScannedFiles(proposed);
}

function under(roots: readonly string[], suffixes: readonly string[]): string[] {
  return roots.flatMap((root) => {
    const normalized = normalizeConfiguredRoot(root);
    return suffixes.map((suffix) => `${normalized}/${suffix}`);
  });
}

function guiDefinitionPatterns(workspace: ResolvedWorkspace): string[] {
  const roots = workspace.registration.roots;
  return [
    ...new Set([
      ...under(roots.interface, ['**/*.gui', '**/*.gfx']),
      ...under(roots.gfx, ['**/*.gfx']),
      ...under(roots.scriptedGui, ['**/*.txt']),
      ...staticGuiDefinitionPatterns,
    ]),
  ].sort((left, right) => compareCodeUnits(left, right));
}

function guiLayoutPatterns(workspace: ResolvedWorkspace): string[] {
  return [...new Set(under(workspace.registration.roots.interface, ['**/*.gui']))].sort(
    (left, right) => compareCodeUnits(left, right),
  );
}

function guiLinkedDefinitionPatterns(workspace: ResolvedWorkspace): string[] {
  const roots = workspace.registration.roots;
  return [
    ...new Set([
      ...under(roots.interface, ['**/*.gfx']),
      ...under(roots.gfx, ['**/*.gfx']),
      ...under(roots.scriptedGui, ['**/*.txt']),
      ...staticGuiDefinitionPatterns,
    ]),
  ].sort((left, right) => compareCodeUnits(left, right));
}

function guiLocalisationPatterns(
  workspace: ResolvedWorkspace,
  languages: readonly string[] = ['l_english'],
): string[] {
  const roots = workspace.registration.roots;
  const languageDirectories = [...new Set(languages)].map((language) => {
    if (!/^l_[a-z_]+$/u.test(language)) {
      throw new ServiceError('GUI_LANGUAGE_INVALID', `Invalid GUI preview language: ${language}`);
    }
    return language.slice(2);
  });
  return [
    ...new Set([
      ...under(roots.localisation, [
        '*.{yml,yaml}',
        ...languageDirectories.flatMap((directory) => [
          // The game reads `localisation/replace/` over every other definition. Only the files
          // of the preview's languages count: a mod with replace files in many languages would
          // otherwise fill the candidate ceiling with text the preview never shows.
          `replace/**/*_l_${directory}.yml`,
          `replace/**/*_l_${directory}.yaml`,
          `${directory}/**/*.yml`,
          `${directory}/**/*.yaml`,
        ]),
      ]),
    ]),
  ].sort((left, right) => compareCodeUnits(left, right));
}

function normalizedAssetReference(value: string): string | undefined {
  const normalized = value
    .replaceAll('\\', '/')
    .replace(/^\/+|^\.\//u, '')
    .replace(/\/+/gu, '/');
  return isSafeAnimationSourcePath(normalized) ? normalized : undefined;
}

function referenceVariants(value: string): string[] {
  const normalized = normalizedAssetReference(value);
  if (normalized === undefined) return [];
  const extension = path.posix.extname(normalized);
  const rasterExtensions = ['.png', '.bmp', '.tga', '.dds', '.svg'];
  const candidates =
    extension.length === 0
      ? ['.fnt', '.ttf', '.otf', '.woff', '.woff2', ...rasterExtensions].map(
          (suffix) => `${normalized}${suffix}`,
        )
      : rasterExtensions.includes(extension.toLowerCase())
        ? [
            normalized,
            ...rasterExtensions
              .filter((candidate) => candidate !== extension.toLowerCase())
              .map((candidate) => `${normalized.slice(0, -extension.length)}${candidate}`),
          ]
        : [normalized];
  return candidates;
}

const FALLBACK_NAMES_PER_PATTERN = 100;

function basenameFallbackPatterns(
  exactPaths: readonly string[],
  exactFiles: readonly ScannedFile[],
  assetRoots: readonly string[] = ['gfx', 'interface', 'fonts'],
): string[] {
  const resolved = new Set(
    exactFiles
      .filter(({ shadowedBy }) => shadowedBy === undefined)
      .map(({ relativePath }) => relativePath.replaceAll('\\', '/').toLowerCase()),
  );
  const stem = (value: string) =>
    value.toLowerCase().replace(/\.(?:png|bmp|tga|dds|svg|fnt|ttf|otf|woff2?)$/u, '');
  const resolvedStems = new Set([...resolved].map(stem));
  const names = [
    ...new Set(
      exactPaths
        .filter(
          (candidate) =>
            !/[*?[\]{}!]/u.test(candidate) &&
            !resolved.has(candidate.toLowerCase()) &&
            !resolvedStems.has(stem(candidate)),
        )
        .map((candidate) => path.posix.basename(candidate)),
    ),
  ].sort((left, right) => compareCodeUnits(left, right));
  // One brace group searches many names in a single bounded wildcard pattern, so a window
  // with hundreds of unresolved assets stays inside the scanner's wildcard-pattern ceiling.
  const grouped = names.filter((name) => !/[,{}]/u.test(name));
  const patterns = names
    .filter((name) => /[,{}]/u.test(name))
    .map((name) => `**/${escapeFileGlob(name)}`);
  for (let start = 0; start < grouped.length; start += FALLBACK_NAMES_PER_PATTERN) {
    const chunk = grouped.slice(start, start + FALLBACK_NAMES_PER_PATTERN).map(escapeFileGlob);
    patterns.push(chunk.length === 1 ? `**/${chunk[0]!}` : `**/{${chunk.join(',')}}`);
  }
  return [...new Set(assetRoots)]
    .flatMap((root) =>
      patterns.map((pattern) => `${escapeFileGlob(normalizeConfiguredRoot(root))}/${pattern}`),
    )
    .sort(compareCodeUnits);
}

function selectedElements(
  graph: GuiSourceGraph,
  windowName: string,
  additionalTemplateNames: readonly string[] = [],
): GuiSourceGraph['elements'] {
  const byId = new Map(graph.elements.map((element) => [element.id, element]));
  const byName = new Map<string, GuiSourceGraph['elements']>();
  for (const element of graph.elements) {
    const definitions = byName.get(element.name) ?? [];
    definitions.push(element);
    byName.set(element.name, definitions);
  }
  const relatedScriptedGuiNames = new Set(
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
        !relatedScriptedGuiNames.has(definition.parentScriptedGui) ||
        relatedScriptedGuiNames.has(definition.name)
      )
        continue;
      relatedScriptedGuiNames.add(definition.name);
      addedRelatedScriptedGui = true;
    }
  }
  const selectedRootNames = new Set([windowName, ...additionalTemplateNames]);
  for (const scripted of graph.scriptedGuis.filter(({ name }) =>
    relatedScriptedGuiNames.has(name),
  )) {
    if (scripted.windowName !== undefined) selectedRootNames.add(scripted.windowName);
    for (const dynamicList of scripted.dynamicListDefinitions) {
      if (dynamicList.entryContainer !== undefined)
        selectedRootNames.add(dynamicList.entryContainer);
      if (dynamicList.countryScopeEntryContainer !== undefined)
        selectedRootNames.add(dynamicList.countryScopeEntryContainer);
    }
  }
  const pending = graph.elements
    .filter(({ name }) => selectedRootNames.has(name))
    .map(({ id }) => id);
  const selected = new Map<string, GuiSourceGraph['elements'][number]>();
  while (pending.length > 0) {
    const id = pending.pop();
    if (id === undefined || selected.has(id)) continue;
    const element = byId.get(id);
    if (element === undefined) continue;
    selected.set(id, element);
    pending.push(...element.childIds);
    const referenced = new Set<string>();
    collectNamedAttributes(
      element.attributes,
      new Set(['verticalScrollbar', 'horizontalScrollbar', 'scrollbarType', 'scrollbartype']),
      referenced,
    );
    for (const name of referenced)
      for (const candidate of byName.get(name) ?? []) pending.push(candidate.id);
  }
  return [...selected.values()];
}

const definitionReferenceKinds = new Set(['uses_sprite', 'uses_font', 'static_fallback']);

/**
 * A window graph keeps whole .gui files, so it also holds the other windows of the selected
 * window's file, and it keeps every script file. The graph checks the references of all of them.
 * Adds the .gfx file of every sprite and font that a kept source names and the full inventory
 * resolves, so a sprite of a sibling window, a sprite a defined_text returns or a static
 * fallback is not reported as missing because its .gfx file was left out of the window graph.
 */
function keepReferencedDefinitionSources(graph: GuiSourceGraph, selectedPaths: Set<string>): void {
  const definitionPaths = new Map<string, string>();
  for (const { id, sourcePath } of [...graph.sprites, ...graph.fonts])
    definitionPaths.set(id, sourcePath);
  const nodePaths = new Map(graph.nodes.map(({ id, path: nodePath }) => [id, nodePath]));
  const kept = (id: string) => {
    const nodePath = nodePaths.get(id);
    return (
      nodePath !== undefined && (!/\.(?:gui|gfx)$/iu.test(nodePath) || selectedPaths.has(nodePath))
    );
  };
  const references = graph.edges.filter(
    ({ kind, resolved, to }) =>
      resolved && definitionReferenceKinds.has(kind) && definitionPaths.has(to),
  );
  let added = true;
  while (added) {
    added = false;
    for (const edge of references) {
      const target = definitionPaths.get(edge.to)!;
      if (selectedPaths.has(target) || !kept(edge.from)) continue;
      selectedPaths.add(target);
      added = true;
    }
  }
}

function assertTargetWindowAvailable(graph: GuiSourceGraph, windowName: string): void {
  if (graph.elements.some(({ name }) => name === windowName)) return;
  if (!graph.skippedPossibleSymbolKinds.includes('gui_element')) return;
  const possibleSources = graph.skippedSources.filter(({ possibleSymbolKinds }) =>
    possibleSymbolKinds.includes('gui_element'),
  );
  throw new ServiceError(
    'GUI_TARGET_SOURCE_SKIPPED_LIMIT',
    `The partial GUI inventory cannot determine whether skipped source defines window ${windowName}`,
    {
      windowName,
      skippedSourceCount: graph.skippedSourceCount,
      skippedSourceSamplesRetained: possibleSources.length,
      skippedSources: possibleSources.slice(0, 10).map(({ path, reasonCodes }) => ({
        path,
        reasonCodes,
      })),
    },
  );
}

const lowerCaseKeySets = new WeakMap<ReadonlySet<string>, ReadonlySet<string>>();

function collectNamedAttributes(
  value: unknown,
  keys: ReadonlySet<string>,
  output: Set<string>,
): void {
  let lowered = lowerCaseKeySets.get(keys);
  if (lowered === undefined) {
    lowered = new Set([...keys].map((key) => key.toLowerCase()));
    lowerCaseKeySets.set(keys, lowered);
  }
  if (Array.isArray(value)) {
    for (const entry of value) collectNamedAttributes(entry, keys, output);
    return;
  }
  if (typeof value !== 'object' || value === null) return;
  for (const [key, entry] of Object.entries(value)) {
    if (lowered.has(key.toLowerCase()) && typeof entry === 'string') output.add(entry);
    collectNamedAttributes(entry, keys, output);
  }
}

function localisationIconTokens(value: string): string[] {
  return [...value.matchAll(/£([A-Za-z0-9_.:+-]+)/gu)]
    .map((match) => match[1])
    .filter((token): token is string => token !== undefined && token.length > 0);
}

function localisationIconSpriteCandidates(token: string): string[] {
  const normalized = token.startsWith('GFX_') ? token : `GFX_${token}`;
  return [...new Set([normalized, `${normalized}_texticon`, `${normalized}_text_icon`])];
}

export function referencedAssetPatternsForWindow(
  graph: GuiSourceGraph,
  windowName: string,
  additionalSpriteNames: readonly string[] = [],
  languages: readonly string[] = ['l_english'],
  additionalTemplateNames: readonly string[] = [],
  includeImmediateTooltip = false,
): string[] {
  const spriteNames = new Set<string>(additionalSpriteNames);
  const fontNames = new Set<string>();
  const textValues = new Set<string>();
  if (includeImmediateTooltip) {
    spriteNames.add('ToolTip');
    fontNames.add('cg_16b');
  }
  for (const element of selectedElements(graph, windowName, additionalTemplateNames)) {
    collectNamedAttributes(
      element.attributes,
      new Set(['spriteType', 'quadTextureSprite']),
      spriteNames,
    );
    collectNamedAttributes(element.attributes, new Set(['font', 'buttonFont']), fontNames);
    collectNamedAttributes(
      element.attributes,
      new Set(['text', 'buttonText', 'context_aware_text']),
      textValues,
    );
    if (includeImmediateTooltip)
      collectNamedAttributes(element.attributes, new Set(['pdx_tooltip']), textValues);
  }
  for (const localisation of graph.localisation) {
    if (textValues.has(localisation.key)) textValues.add(localisation.value);
  }
  const dynamicTextNames = new Set<string>();
  for (const value of textValues) {
    for (const match of value.matchAll(/\[(?:\?[^\]]*\.)?([A-Za-z_][A-Za-z0-9_.:-]*)[^\]]*\]/gu)) {
      const token = match[1];
      if (token === undefined) continue;
      dynamicTextNames.add(token);
      dynamicTextNames.add(token.slice(token.lastIndexOf('.') + 1));
    }
  }
  const dynamicTextLocalisationKeys = new Set(
    graph.scriptedLocalisation
      .filter(({ name }) => dynamicTextNames.has(name))
      .flatMap(({ localisationKeys }) => localisationKeys),
  );
  for (const localisation of graph.localisation)
    if (dynamicTextLocalisationKeys.has(localisation.key)) textValues.add(localisation.value);
  for (const value of textValues) {
    for (const token of localisationIconTokens(value)) {
      for (const candidate of localisationIconSpriteCandidates(token)) spriteNames.add(candidate);
    }
  }
  const relatedScriptedGuiNames = new Set(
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
        !relatedScriptedGuiNames.has(definition.parentScriptedGui) ||
        relatedScriptedGuiNames.has(definition.name)
      )
        continue;
      relatedScriptedGuiNames.add(definition.name);
      addedRelatedScriptedGui = true;
    }
  }
  const dynamicImageTokens = new Set(
    graph.scriptedGuis
      .filter(({ name }) => relatedScriptedGuiNames.has(name))
      .flatMap(({ propertyDefinitions }) => propertyDefinitions)
      .flatMap(({ attributes }) => {
        const image = Object.entries(attributes).find(
          ([key]) => key.toLocaleLowerCase('en-US') === 'image',
        )?.[1];
        if (typeof image !== 'string') return [];
        const match = /^\[([^\]]+)\]$/u.exec(image);
        return match?.[1] === undefined ? [] : [match[1]];
      }),
  );
  for (const gui of graph.scriptedGuis.filter(({ name }) => relatedScriptedGuiNames.has(name)))
    for (const image of gui.imageDefinitions ?? [])
      for (const choice of image.choices) spriteNames.add(choice.spriteName);
  const usesCountryFlags = graph.scriptedGuis
    .filter(({ name }) => relatedScriptedGuiNames.has(name))
    .flatMap(({ propertyDefinitions }) => propertyDefinitions)
    .some(({ attributes }) =>
      Object.entries(attributes).some(
        ([key, value]) =>
          key.toLocaleLowerCase('en-US') === 'image' &&
          typeof value === 'string' &&
          /(?:^|\.)GetFlag\]$/u.test(value),
      ),
    );
  for (const definition of graph.scriptedLocalisation) {
    if (!dynamicImageTokens.has(definition.name)) continue;
    for (const candidate of definition.localisationKeys) spriteNames.add(candidate);
  }
  const spritesByName = new Map(
    graph.sprites.map((sprite) => [sprite.name.toLocaleLowerCase('en-US'), sprite]),
  );
  const selectedSprites = new Map<string, GuiSourceGraph['sprites'][number]>();
  const pendingSprites = [...spriteNames];
  while (pendingSprites.length > 0) {
    const name = pendingSprites.pop();
    if (name === undefined) continue;
    const key = name.toLocaleLowerCase('en-US');
    if (selectedSprites.has(key)) continue;
    const sprite = spritesByName.get(key);
    if (sprite === undefined) continue;
    selectedSprites.set(key, sprite);
    if (sprite.staticFallback !== undefined) pendingSprites.push(sprite.staticFallback);
  }
  const selectedManifests = graph.animationSources.filter(({ sprite }) =>
    selectedSprites.has(sprite.toLocaleLowerCase('en-US')),
  );
  const selectedFontNames = new Set([...fontNames].map((name) => name.toLocaleLowerCase('en-US')));
  const normalizedLanguages = new Set(
    languages.flatMap((language) => {
      const normalized = language.toLocaleLowerCase('en-US');
      return [normalized, normalized.replace(/^l_/u, '')];
    }),
  );
  const selectedFonts = graph.fonts.filter(
    ({ name, languages: fontLanguages }) =>
      selectedFontNames.has(name.toLocaleLowerCase('en-US')) &&
      (fontLanguages.length === 0 ||
        fontLanguages.some((language) => {
          const normalized = language.toLocaleLowerCase('en-US');
          return (
            normalizedLanguages.has(normalized) ||
            normalizedLanguages.has(normalized.replace(/^l_/u, ''))
          );
        })),
  );
  const references = [
    ...[...selectedSprites.values()].flatMap(({ texturePath, texturePath2, effectFile }) =>
      [texturePath, texturePath2, effectFile, effectFile?.replace(/\.lua$/iu, '.shader')].filter(
        (value): value is string => value !== undefined,
      ),
    ),
    // A `truetypefont` draws with the group of each requested language.
    ...selectedFonts.flatMap((font) =>
      font.kind === 'truetypefont'
        ? [
            font.assetPaths,
            ...languages.map(
              (language) =>
                trueTypeForLanguage(font, /^l_/iu.test(language) ? language : `l_${language}`)
                  .assetPaths,
            ),
          ].flat()
        : font.assetPaths,
    ),
    ...selectedManifests.flatMap((manifest) => [
      manifest.sheet.path,
      manifest.staticFallback.path,
      ...manifest.sourceFrames.map(({ path: framePath }) => framePath),
    ]),
  ];
  return [
    ...new Set([
      ...references.flatMap(referenceVariants),
      ...(usesCountryFlags
        ? [
            'gfx/flags/*.{bmp,dds,png,tga}',
            'gfx/flags/medium/*.{bmp,dds,png,tga}',
            'gfx/flags/small/*.{bmp,dds,png,tga}',
          ]
        : []),
    ]),
  ].sort((left, right) => compareCodeUnits(left, right));
}

function scenarioSpriteNames(
  scenarios: readonly GuiPreviewScenario[],
  additionalText: readonly string[] = [],
): string[] {
  const sprites = new Set<string>();
  const pending: unknown[] = [...scenarios, ...additionalText];
  while (pending.length > 0) {
    const value = pending.pop();
    if (typeof value === 'string') {
      if (/^GFX_[A-Za-z0-9_.:+-]+$/u.test(value)) sprites.add(value);
      for (const token of localisationIconTokens(value))
        for (const candidate of localisationIconSpriteCandidates(token)) sprites.add(candidate);
      continue;
    }
    if (value === null || typeof value !== 'object') continue;
    if (Array.isArray(value)) pending.push(...(value as unknown[]));
    else pending.push(...Object.values(value as Record<string, unknown>));
  }
  return [...sprites].sort((left, right) => compareCodeUnits(left, right));
}

function scenarioTemplateNames(scenarios: readonly GuiPreviewScenario[]): string[] {
  return [
    ...new Set(
      scenarios.flatMap(({ lists }) =>
        Object.values(lists).flatMap((rows) =>
          rows.flatMap(({ entryContainer }) =>
            typeof entryContainer === 'string' && entryContainer.length > 0 ? [entryContainer] : [],
          ),
        ),
      ),
    ),
  ].sort(compareCodeUnits);
}

function scenarioLocalisationKeys(scenarios: readonly GuiPreviewScenario[]): string[] {
  const keys = new Set<string>();
  const pending: unknown[] = [...scenarios];
  while (pending.length > 0) {
    const value = pending.pop();
    if (typeof value === 'string') {
      if (/^[A-Za-z0-9_.-]{1,512}$/u.test(value)) keys.add(value);
      for (const match of value.matchAll(/\$([A-Za-z0-9_.-]+)\$/gu)) keys.add(match[1]!);
    } else if (Array.isArray(value)) pending.push(...(value as unknown[]));
    else if (value !== null && typeof value === 'object')
      pending.push(...Object.values(value as Record<string, unknown>));
  }
  return [...keys].sort(compareCodeUnits);
}

/** Native row bindings admit only bounded country tokens, never caller-supplied paths or globs. */
export function scenarioCountryFlagPatterns(scenarios: readonly GuiPreviewScenario[]): string[] {
  const tags = new Set<string>();
  for (const scenario of scenarios) {
    for (const values of [
      scenario.values,
      scenario.scriptedGui,
      scenario.country ?? {},
      ...Object.values(scenario.lists).flat(),
    ]) {
      for (const [key, value] of Object.entries(values)) {
        if (
          (key.endsWith('.countryTag') ||
            key.endsWith('.tag') ||
            /(?:^|\.)GetFlag$/u.test(key) ||
            ['countryTag', 'GetTag', 'tag'].includes(key)) &&
          typeof value === 'string' &&
          /^[A-Za-z0-9_]{2,64}$/u.test(value)
        )
          tags.add(value.toUpperCase());
      }
    }
  }
  return [...tags]
    .sort(compareCodeUnits)
    .flatMap((tag) =>
      ['', 'medium/', 'small/'].flatMap((directory) => [
        `gfx/flags/${directory}${tag}.{bmp,dds,png,tga}`,
        `gfx/flags/${directory}${tag}_*.{bmp,dds,png,tga}`,
      ]),
    );
}

/**
 * Engine-controlled windows read the scenario country's faction, balance of power and ruling
 * party from country history; the faction facts also live in other countries' histories.
 */
function scenarioCountryHistoryPatterns(scenarios: readonly GuiPreviewScenario[]): string[] {
  return scenarios.some(scenarioNeedsCountryHistory) ? ['history/countries/*.txt'] : [];
}

function scenarioCountryAssetPatterns(
  scenarios: readonly GuiPreviewScenario[],
  generated = false,
): string[] {
  const flags = generated
    ? [
        ...scenarios,
        ...generatedCountryTags.map((tag) =>
          parsePreviewScenario({ id: `generated-${tag}`, country: { tag } }),
        ),
      ]
    : scenarios;
  const tags = scenarioCountryTags(scenarios);
  return [
    ...new Set([
      ...scenarioCountryFlagPatterns(flags),
      ...scenarioCountryHistoryPatterns(scenarios),
      ...countrySlotSourcePatterns(tags),
    ]),
  ];
}

function scenarioCountryTags(scenarios: readonly GuiPreviewScenario[]): string[] {
  return [
    ...new Set(
      scenarios.flatMap((scenario) => {
        const tag = scenarioCountryTag(scenario);
        return tag === undefined ? [] : [tag];
      }),
    ),
  ].sort(compareCodeUnits);
}

/**
 * The leader portrait and ideology icon textures of the countries whose slot sources were
 * requested. They are known only once history and characters have been read.
 */
export function countrySlotAssets(
  requested: readonly string[],
  files: readonly ScannedFile[],
  sprites: GuiSourceGraph['sprites'],
): { spriteNames: string[]; patterns: string[] } {
  const spriteNames = new Set<string>();
  const patterns = new Set<string>();
  for (const pattern of requested) {
    const tag = /^gfx\/leaders\/([A-Z0-9_]{2,64})\//u.exec(pattern)?.[1];
    if (tag === undefined) continue;
    const scenario = parsePreviewScenario({ id: `country-${tag}`, country: { tag } });
    const state = resolveNativeCountryState(scenario, files);
    const portrait = countryLeaderPortrait(tag, state.ideology, files, scenarioDate(scenario));
    if (portrait?.startsWith('GFX_') === true) spriteNames.add(portrait);
    else if (portrait !== undefined && !portrait.includes('..'))
      patterns.add(escapeFileGlob(portrait));
    if (state.ideology !== undefined) spriteNames.add(ideologyIconSpriteName(state.ideology));
  }
  for (const sprite of sprites)
    if (spriteNames.has(sprite.name) && sprite.texturePath !== undefined)
      patterns.add(escapeFileGlob(sprite.texturePath));
  return {
    spriteNames: [...spriteNames].sort(compareCodeUnits),
    patterns: [...patterns].sort(compareCodeUnits),
  };
}

function bmFontPagePatterns(files: readonly ScannedFile[]): string[] {
  const references = files.flatMap((file) => {
    if (!file.relativePath.toLowerCase().endsWith('.fnt') || file.shadowedBy !== undefined)
      return [];
    const metrics = parseBmFont(file.bytes.toString('utf8'));
    if (metrics === undefined) return [];
    const directory = path.posix.dirname(file.relativePath);
    const sourceStem = file.relativePath.slice(0, -path.posix.extname(file.relativePath).length);
    return [...metrics.pages.map((page) => path.posix.join(directory, page)), `${sourceStem}.dds`];
  });
  return [...new Set(references.flatMap(referenceVariants))].sort((left, right) =>
    compareCodeUnits(left, right),
  );
}

function mergeScannedFiles(...groups: readonly ScannedFile[][]): ScannedFile[] {
  const byDisplayPath = new Map<string, ScannedFile>();
  for (const file of groups.flat()) byDisplayPath.set(file.displayPath, file);
  return [...byDisplayPath.values()].sort(
    (left, right) =>
      left.loadOrder - right.loadOrder || compareCodeUnits(left.displayPath, right.displayPath),
  );
}

function withGraphDiagnostics(
  graph: GuiSourceGraph,
  validation: GuiValidationResult,
  selectedSourceIds: readonly string[] = [],
): GuiValidationResult {
  const graphDiagnostics =
    selectedSourceIds.length === 0
      ? graph.diagnostics
      : projectGuiGraphForArtifact(graph, selectedSourceIds).graph.diagnostics;
  const hard = graphDiagnostics.filter(
    ({ severity }) => severity === 'error' || severity === 'blocker',
  );
  const diagnostics = new DiagnosticCollector(GUI_VALIDATION_MAX_DIAGNOSTICS, {
    code: 'GUI_VALIDATION_DIAGNOSTICS_TRUNCATED',
    category: 'layout',
    message: 'Combined GUI source and validation diagnostics exceeded the fixed result ceiling',
  });
  diagnostics.pushMany(graphDiagnostics);
  diagnostics.pushMany(validation.diagnostics);
  return {
    diagnostics: sortDiagnostics(diagnostics.values()),
    checks: [
      {
        id: 'gui-source-graph',
        passed: hard.length === 0,
        message:
          hard.length === 0
            ? 'GUI source graph parsed and linked without blocking diagnostics'
            : `GUI source graph has ${hard.length} blocking diagnostic${hard.length === 1 ? '' : 's'}`,
      },
      ...validation.checks,
    ],
  };
}

const PICTURES_PER_CATALOG = 10;

const galleryStates: readonly GuiPreviewState[] = [
  'normal',
  'hover',
  'selected',
  'locked',
  'disabled',
  'warning',
  'active',
  'completed',
  'empty-list',
  'full-list',
  'minimum-value',
  'maximum-value',
  'long-text',
  'missing-localisation',
];

export interface GuiStudioScanResult {
  files: ScannedFile[];
  graph: GuiSourceGraph;
  /** The symbol index the graph was built from, reused when the same scope is rebuilt. */
  index?: SymbolIndex;
  /**
   * Links and junctions in the mod or a dependency that the asset scan skipped (it never
   * follows them), as `<root kind>:<relative path>`, so a texture behind one can say why it is
   * missing.
   */
  linkedFolders?: string[];
  /**
   * Keys of the window's own elements that the game refuses at load (`GUI_KEY_REFUSED_BY_ENGINE`,
   * `GUI_VALUE_MALFORMED`), from {@link guiEngineKeyDiagnostics}.
   */
  engineKeyDiagnostics?: Diagnostic[];
}

export interface GuiStudioRenderInput extends RenderProgress {
  workspaceId: string;
  windowName: string;
  scenario: unknown;
  states?: GuiPreviewState[];
  resolutions?: { width: number; height: number; uiScale?: number }[];
  relatedScenarios?: unknown[];
  generatedScenarios?: unknown;
  comparisonScenario?: unknown;
  sourceBaseline?: GuiTextPackageFileInput;
  principal?: string;
  signal?: AbortSignal;
}

export interface GuiStudioPicturesInput {
  workspaceId: string;
  windowName: string;
  /** One picture each, in this order. */
  scenarios: readonly { name: string; scenario: unknown }[];
  principal?: string;
  signal?: AbortSignal;
}

export interface GuiStudioPicture {
  name: string;
  scene: GuiScene;
  width: number;
  height: number;
  png: Buffer;
  artifact: StoredArtifact;
}

export interface GuiStudioLintInput extends RenderProgress {
  workspaceId: string;
  windowName: string;
  scenario: unknown;
  relatedScenarios?: unknown[];
  generatedScenarios?: unknown;
  principal?: string;
  signal?: AbortSignal;
}

export interface GuiStudioCompareInput {
  workspaceId: string;
  windowName: string;
  before: unknown;
  after: unknown;
  principal?: string;
  signal?: AbortSignal;
}

export interface GuiStudioCompareResult {
  before: GuiScene;
  after: GuiScene;
  comparison: GuiComparisonResult;
  evidenceJson: string;
  graph: GuiSourceGraph;
}

export interface PlanGuiSourceInput {
  workspaceId: string;
  relativePath: string;
  source?: string;
  additionalFiles?: GuiTextPackageFileInput[];
  expectedSourceHash?: string;
  patches?: (SourceReplacement & {
    expectedText: string;
  })[];
  windowName?: string;
  scenario?: unknown;
  principal?: string;
  signal?: AbortSignal;
}

function safeSlug(value: string): string {
  return (
    value
      .replace(/[^A-Za-z0-9._-]+/gu, '-')
      .replace(/^-+|-+$/gu, '')
      .slice(0, 48) || 'gui'
  );
}

function scenarioWith(
  base: GuiPreviewScenario,
  patch: Partial<GuiPreviewScenario>,
): GuiPreviewScenario {
  return parsePreviewScenario({ ...base, ...patch });
}

function assertUniqueScenarioIds(scenarios: readonly GuiPreviewScenario[]): void {
  const seen = new Set<string>();
  for (const scenario of scenarios) {
    if (seen.has(scenario.id)) {
      throw new ServiceError(
        'GUI_SCENARIO_ID_DUPLICATE',
        `GUI scenario id must be unique within one request: ${scenario.id}`,
        { scenarioId: scenario.id },
      );
    }
    seen.add(scenario.id);
  }
}

export function scenarioMatrixEvidence(
  graph: GuiSourceGraph,
  scenes: readonly GuiScene[],
): Record<string, unknown> {
  const primary = scenes[0];
  if (primary === undefined) return { offline: true, scenarios: [], changes: [] };
  const visibilityNames = new Set<string>();
  const enabledNames = new Set<string>();
  for (const scripted of graph.scriptedGuis) {
    for (const trigger of scripted.triggerDefinitions) {
      if (trigger.name.endsWith('_visible')) visibilityNames.add(trigger.elementName);
      if (trigger.name.endsWith('_click_enabled')) enabledNames.add(trigger.elementName);
    }
    for (const property of scripted.propertyDefinitions) {
      if (Object.keys(property.attributes).some((name) => name.toLowerCase() === 'visible'))
        visibilityNames.add(property.elementName);
      if (Object.keys(property.attributes).some((name) => name.toLowerCase() === 'enabled'))
        enabledNames.add(property.elementName);
    }
  }
  for (const scene of scenes) {
    for (const name of Object.keys(scene.scenario.visibility)) visibilityNames.add(name);
    for (const name of [
      ...Object.keys(scene.scenario.values),
      ...Object.keys(scene.scenario.scriptedGui),
    ]) {
      if (name.endsWith('.visible')) visibilityNames.add(name.slice(0, -'.visible'.length));
      if (name.endsWith('.enabled')) enabledNames.add(name.slice(0, -'.enabled'.length));
    }
  }
  const branchCoverage = [...new Set([...visibilityNames, ...enabledNames])]
    .sort(compareCodeUnits)
    .flatMap((name) => {
      const matches = scenes
        .map((scene) => ({
          scene,
          elements: scene.elements.filter((element) => element.name === name),
        }))
        .filter(({ elements }) => elements.length > 0);
      if (matches.length === 0) return [];
      const shown = matches
        .filter(
          ({ elements }) =>
            elements.every(({ visibilityStatus }) => visibilityStatus !== 'unresolved') &&
            elements.some(({ visibilityStatus }) => visibilityStatus === 'shown'),
        )
        .map(({ scene }) => scene.scenario.id);
      const hidden = matches
        .filter(({ elements }) =>
          elements.every(({ visibilityStatus }) => visibilityStatus === 'hidden'),
        )
        .map(({ scene }) => scene.scenario.id);
      const unresolvedVisibility = matches
        .filter(({ elements }) =>
          elements.some(({ visibilityStatus }) => visibilityStatus === 'unresolved'),
        )
        .map(({ scene }) => scene.scenario.id);
      const enabled = matches
        .filter(({ elements }) => elements.some(({ enablement }) => enablement === 'enabled'))
        .map(({ scene }) => scene.scenario.id);
      const disabled = matches
        .filter(({ elements }) => elements.every(({ enablement }) => enablement === 'disabled'))
        .map(({ scene }) => scene.scenario.id);
      const unresolved = matches
        .filter(({ elements }) => elements.some(({ enablement }) => enablement === 'unresolved'))
        .map(({ scene }) => scene.scenario.id);
      return [
        {
          element: name,
          sourcePaths: [
            ...new Set(
              matches.flatMap(({ elements }) => elements.map(({ sourcePath }) => sourcePath)),
            ),
          ].sort(compareCodeUnits),
          ...(visibilityNames.has(name)
            ? {
                visibility: {
                  shown,
                  hidden,
                  unresolved: unresolvedVisibility,
                  covered: shown.length > 0 && hidden.length > 0,
                },
              }
            : {}),
          ...(enabledNames.has(name)
            ? {
                enabled: {
                  enabled,
                  disabled,
                  unresolved,
                  covered: enabled.length > 0 && disabled.length > 0,
                },
              }
            : {}),
        },
      ];
    });
  const elementKey = (element: GuiScene['elements'][number]) =>
    `${element.sourceId}#${element.rowIndex ?? 0}`;
  const primaryByKey = new Map(primary.elements.map((element) => [elementKey(element), element]));
  return {
    offline: true,
    branchCoverage,
    branchCoverageSummary: {
      elements: branchCoverage.length,
      uncoveredVisibility: branchCoverage.filter(
        (entry) => 'visibility' in entry && !entry.visibility.covered,
      ).length,
      uncoveredEnabled: branchCoverage.filter(
        (entry) => 'enabled' in entry && !entry.enabled.covered,
      ).length,
    },
    scenarios: scenes.map((scene) => ({
      scenario: scene.scenario,
      sourceRevision: scene.sourceRevision,
      fidelity: scene.fidelity,
      labelMeasurements: scene.elements
        .filter(({ visible, text }) => visible && text !== undefined)
        .map(({ id, name, sourcePath, rect, unclippedRect, text }) => ({
          id,
          name,
          sourcePath,
          box: rect,
          unclippedBox: unclippedRect,
          measuredText: {
            width: text!.measuredWidth,
            height: text!.measuredHeight,
            metricSource: text!.metricSource,
            overflowX: text!.overflowX,
            overflowY: text!.overflowY,
          },
        })),
      backgroundMeasurements: scene.elements
        .filter(
          ({ visible, sprite, secondarySprite, elementType }) =>
            visible &&
            (sprite !== undefined || secondarySprite !== undefined) &&
            /(?:containerwindow|windowtype|buttontype|icontype|progressbar)/iu.test(elementType),
        )
        .map(
          ({ id, name, parentId, sourcePath, rect, unclippedRect, sprite, secondarySprite }) => ({
            id,
            name,
            parentId,
            sourcePath,
            box: rect,
            unclippedBox: unclippedRect,
            sprite: sprite?.spriteName ?? secondarySprite?.spriteName,
            texture: sprite?.texturePath ?? secondarySprite?.texturePath,
          }),
        ),
      visibleElements: scene.elements
        .filter(({ visible }) => visible)
        .map(({ id, name, visibilityStatus }) => ({ id, name, visibilityStatus })),
      hiddenElements: scene.elements
        .filter(({ visible }) => !visible)
        .map(({ id, name, visibilityReason, visibilityStatus }) => ({
          id,
          name,
          reason: visibilityReason,
          visibilityStatus,
        })),
      unresolvedVisibility: scene.elements
        .filter(({ visibilityStatus }) => visibilityStatus === 'unresolved')
        .map(({ id, name, visible, visibilityStatusReason }) => ({
          id,
          name,
          previewVisible: visible,
          reason: visibilityStatusReason,
        })),
      disabledElements: scene.elements
        .filter(
          ({ disabledReason, enablement }) =>
            disabledReason !== undefined && enablement === 'disabled',
        )
        .map(({ id, name, disabledReason }) => ({ id, name, reason: disabledReason })),
      unresolvedClickRegions: scene.elements
        .filter(({ visible, enablement }) => visible && enablement === 'unresolved')
        .map(({ id, name, rect, enablementReason }) => ({
          id,
          name,
          rect,
          reason: enablementReason,
        })),
    })),
    changes: scenes.slice(1).map((scene) => {
      const currentByKey = new Map(scene.elements.map((element) => [elementKey(element), element]));
      const keys = [...new Set([...primaryByKey.keys(), ...currentByKey.keys()])].sort(
        (left, right) => compareCodeUnits(left, right),
      );
      const shown: string[] = [];
      const hidden: string[] = [];
      const moved: string[] = [];
      const resized: string[] = [];
      const textChanged: string[] = [];
      const frameChanged: string[] = [];
      const disabled: string[] = [];
      const enabled: string[] = [];
      for (const key of keys) {
        const before = primaryByKey.get(key);
        const after = currentByKey.get(key);
        if (before?.visibilityStatus === 'hidden' && after?.visibilityStatus === 'shown')
          shown.push(after.name);
        if (before?.visibilityStatus === 'shown' && after?.visibilityStatus === 'hidden')
          hidden.push(before.name);
        if (before?.enablement === 'enabled' && after?.enablement === 'disabled')
          disabled.push(after.name);
        if (before?.enablement === 'disabled' && after?.enablement === 'enabled')
          enabled.push(after.name);
        if (before === undefined || after === undefined) continue;
        if (
          before.unclippedRect.x !== after.unclippedRect.x ||
          before.unclippedRect.y !== after.unclippedRect.y
        )
          moved.push(after.name);
        if (
          before.unclippedRect.width !== after.unclippedRect.width ||
          before.unclippedRect.height !== after.unclippedRect.height
        )
          resized.push(after.name);
        if (before.text?.text !== after.text?.text) textChanged.push(after.name);
        if (before.sprite?.frame !== after.sprite?.frame) frameChanged.push(after.name);
      }
      return {
        scenarioId: scene.scenario.id,
        shown,
        hidden,
        moved,
        resized,
        textChanged,
        frameChanged,
        disabled,
        enabled,
      };
    }),
  };
}

function fullImage(render: GuiRenderResult): GuiRenderResult['images'][number] {
  const image = render.images.find(({ variant }) => variant === 'full') ?? render.images[0];
  if (image === undefined) throw new Error('GUI render did not produce an image.');
  return image;
}

function visualSceneKey(scene: GuiScene): string {
  const { id: _id, description: _description, ...scenario } = scene.scenario;
  return hashCanonical({
    windowName: scene.windowName,
    sourceRevision: scene.sourceRevision,
    scenario,
  });
}

export function guiArtifactProvenance(
  graph: GuiSourceGraph,
  kind: string,
  primaryScene: GuiScene,
  scenarioScenes: readonly GuiScene[] = [primaryScene],
  metadata: Record<string, unknown> = {},
): ArtifactProvenance {
  const { scenario } = primaryScene;
  const sourceEvidence = boundedSourceHashEvidence(graph.sourceHashes);
  const fidelitySummary = (report: GuiScene['fidelity']) =>
    Object.fromEntries(
      Object.entries(report).map(([category, items]) => {
        const fields = [...new Set(items.map(({ field }) => field))].sort((left, right) =>
          compareCodeUnits(left, right),
        );
        return [
          category,
          {
            count: items.length,
            fields: fields.slice(0, 256),
            fieldsTruncated: fields.length > 256,
          },
        ];
      }),
    );
  const scenarioSummary = (value: GuiScene['scenario']) => ({
    id: value.id,
    resolution: value.resolution,
    uiScale: value.uiScale,
    state: value.state,
    animationTimeSeconds: value.animationTimeSeconds,
  });
  return {
    kind,
    toolVersion: PACKAGE_VERSION,
    schemaVersion: 'gui-studio.v1',
    sourceHashes: sourceEvidence.sourceHashes,
    renderProfile: {
      offline: true,
      scenarioId: scenario.id,
      sourceRevision: primaryScene.sourceRevision,
      resolution: scenario.resolution,
      uiScale: scenario.uiScale,
      state: scenario.state,
      animationTimeSeconds: scenario.animationTimeSeconds,
      fidelity: fidelitySummary(primaryScene.fidelity),
      scenarios: scenarioScenes.map((scene) => ({
        scenario: scenarioSummary(scene.scenario),
        sourceRevision: scene.sourceRevision,
        fidelity: fidelitySummary(scene.fidelity),
      })),
    },
    metadata: {
      rendererLabel: 'HOI4 Agent Tools deterministic GUI render',
      ...metadata,
      sourceHashInventory: sourceEvidence.inventory,
    },
  };
}

/** Add the refused-key findings of a window scan, and a check for them, to its validation. */
function addEngineKeyValidation(
  validation: GuiValidationResult,
  diagnostics: readonly Diagnostic[] | undefined,
): void {
  if (diagnostics === undefined) return;
  validation.diagnostics.push(...diagnostics);
  validation.checks.push({
    id: 'gui-engine-keys',
    passed: diagnostics.length === 0,
    message:
      diagnostics.length === 0
        ? "Every key of the window's own elements is one the installed game's interface files write at the same place, with a value the game reads"
        : `${diagnostics.length} key${diagnostics.length === 1 ? '' : 's'} or values of the window's own elements are refused by the game at load (GUI_KEY_REFUSED_BY_ENGINE, GUI_VALUE_MALFORMED, GUI_VALUE_REFUSED_BY_ENGINE, GUI_TEXT_SCROLLBAR_CRASHES_GAME)`,
  });
}

const sharedGuiGraphs = new WeakMap<CoreEngine, Map<string, GuiStudioScanResult>>();
/** Graphs kept per engine: one for each scope a preview builds, across a few workspaces. */
const GUI_GRAPH_CACHE_SCOPES = 6;

export class ScriptedGuiStudio {
  private readonly engine: CoreEngine;
  private readonly resolver: WorkspaceResolver;
  private readonly transactions: TransactionManager;
  private readonly scanner: WorkspaceScanner;
  private readonly artifacts: ArtifactStore;
  readonly #graphCache: Map<string, GuiStudioScanResult>;

  public constructor(engine: CoreEngine);
  public constructor(
    resolver: WorkspaceResolver,
    transactions?: TransactionManager,
    scanner?: WorkspaceScanner,
    artifacts?: ArtifactStore,
  );
  public constructor(
    engineOrResolver: CoreEngine | WorkspaceResolver,
    transactions?: TransactionManager,
    scanner = new WorkspaceScanner(),
    artifacts = new ArtifactStore(),
  ) {
    this.engine =
      engineOrResolver instanceof CoreEngine
        ? engineOrResolver
        : new CoreEngine(engineOrResolver, {
            scanner,
            artifacts,
            ...(transactions === undefined ? {} : { transactions }),
          });
    this.resolver = this.engine.resolver;
    this.#graphCache = sharedGuiGraphs.get(this.engine) ?? new Map<string, GuiStudioScanResult>();
    sharedGuiGraphs.set(this.engine, this.#graphCache);
    this.transactions = this.engine.transactions;
    this.scanner = this.engine.scanner;
    this.artifacts = this.engine.artifacts;
  }

  private graphForFiles(
    files: readonly ScannedFile[],
    scope: string,
    additionalLocalisationKeys: readonly string[] = [],
  ): GuiStudioScanResult {
    const key = `${scope}:${hashCanonical(additionalLocalisationKeys)}:${hashCanonical(
      files.map(({ displayPath, sha256, shadowedBy }) => ({
        displayPath,
        sha256,
        ...(shadowedBy === undefined ? {} : { shadowedBy }),
      })),
    )}`;
    const cached = this.#graphCache.get(key);
    if (cached !== undefined) {
      this.#graphCache.delete(key);
      this.#graphCache.set(key, cached);
      return cached;
    }
    const retainedFiles = [...files];
    const scanned = {
      files: retainedFiles,
      graph: buildGuiSourceGraph(retainedFiles, undefined, additionalLocalisationKeys),
    };
    // One graph per scope: a preview builds layout, game-layout and definition graphs, and a
    // single shared slot made each repeat call rebuild all of them.
    for (const existing of this.#graphCache.keys())
      if (existing.startsWith(`${scope}:`)) this.#graphCache.delete(existing);
    this.#graphCache.set(key, scanned);
    while (this.#graphCache.size > GUI_GRAPH_CACHE_SCOPES) {
      const oldest = this.#graphCache.keys().next().value;
      if (oldest === undefined) break;
      this.#graphCache.delete(oldest);
    }
    return scanned;
  }

  /** Release parsed GUI graphs after a bounded batch job has finished using the studio. */
  public clearCaches(): void {
    this.#graphCache.clear();
    this.engine.releaseScanCaches();
  }

  public async scan(
    workspaceId: string,
    principal?: string,
    signal?: AbortSignal,
    languages: readonly string[] = ['l_english'],
  ): Promise<GuiStudioScanResult> {
    signal?.throwIfAborted();
    const workspace = this.resolver.get(workspaceId, principal);
    const [snapshot, localisationFiles] = await Promise.all([
      this.scanner.scan(workspace, {
        patterns: guiDefinitionPatterns(workspace),
        ...(signal === undefined ? {} : { signal }),
      }),
      this.scanner.scan(workspace, {
        patterns: guiLocalisationPatterns(workspace, languages),
        ...(signal === undefined ? {} : { signal }),
      }),
    ]);
    signal?.throwIfAborted();
    const files = mergeScannedFiles(snapshot, localisationFiles);
    return this.graphForFiles(files, `workspace:${workspaceId}`);
  }

  /**
   * The refusal for a window name no source defines. A name that is a `.gui` file name (for
   * example `frontendmainview` for `frontendmainview.gui`) lists the windows that file holds.
   */
  private async windowNotFound(
    workspaceId: string,
    windowName: string,
    principal?: string,
    signal?: AbortSignal,
  ): Promise<ServiceError> {
    const workspace = this.resolver.get(workspaceId, principal);
    const files = (
      await this.scanner.scan(workspace, {
        patterns: guiLayoutPatterns(workspace),
        rootKinds: ['mod', 'dependency', 'fixture', 'game', 'dlc'],
        ...(signal === undefined ? {} : { signal }),
      })
    ).filter(
      ({ relativePath }) =>
        path.posix.basename(relativePath.replaceAll('\\', '/'), '.gui').toLowerCase() ===
        windowName.toLowerCase(),
    );
    const fileWindows =
      files.length === 0
        ? []
        : [
            ...new Set(
              this.graphForFiles(files, `not-found:${workspaceId}`)
                .graph.elements.filter(({ parentId }) => parentId === undefined)
                .map(({ name }) => name),
            ),
          ].slice(0, 50);
    const shortName = windowName.slice(0, 256);
    return new ServiceError(
      'GUI_WINDOW_NOT_FOUND',
      fileWindows.length === 0
        ? `No GUI window named ${shortName} is defined; hoi4.reference_search or hoi4.source_lookup can find window names`
        : `No GUI window named ${shortName} is defined. It is the name of a .gui file, not of a window. That file defines these windows: ${fileWindows.join(', ')}`,
      {
        windowName: shortName,
        ...(fileWindows.length === 0
          ? {}
          : { fileName: `${shortName}.gui`, windowsInFile: fileWindows }),
      },
    );
  }

  private async scanWindow(
    workspaceId: string,
    windowName: string,
    principal?: string,
    signal?: AbortSignal,
    languages: readonly string[] = ['l_english'],
    additionalSpriteNames: readonly string[] = [],
    additionalTemplateNames: readonly string[] = [],
    additionalAssetPatterns: readonly string[] = [],
    additionalLocalisationKeys: readonly string[] = [],
    includeImmediateTooltip = false,
    progress?: RenderProgress['progress'],
  ): Promise<GuiStudioScanResult> {
    const stage = (phase: string) =>
      renderStage(
        {
          ...(signal === undefined ? {} : { signal }),
          ...(progress === undefined ? {} : { progress }),
        },
        phase,
      );
    await stage('Scanning GUI layouts');
    const workspace = this.resolver.get(workspaceId, principal);
    const layoutPatterns = guiLayoutPatterns(workspace);
    const overlayLayouts = await this.scanner.scan(workspace, {
      patterns: layoutPatterns,
      rootKinds: ['mod', 'dependency', 'fixture'],
      ...(signal === undefined ? {} : { signal }),
    });
    let layoutFiles = overlayLayouts;
    let layoutGraph = this.graphForFiles(layoutFiles, `layout:${workspaceId}`).graph;
    const selectedLayoutElements = selectedElements(
      layoutGraph,
      windowName,
      additionalTemplateNames,
    );
    const requiredNames = new Set([windowName, ...additionalTemplateNames]);
    for (const element of selectedLayoutElements)
      collectNamedAttributes(
        element.attributes,
        new Set(['verticalScrollbar', 'horizontalScrollbar', 'scrollbarType', 'scrollbartype']),
        requiredNames,
      );
    // Scrollbar and row references name public templates, not private controls with the same name.
    const availableNames = new Set(
      layoutGraph.elements.filter(({ parentId }) => parentId === undefined).map(({ name }) => name),
    );
    if (layoutGraph.elements.some(({ name }) => name === windowName))
      availableNames.add(windowName);
    if ([...requiredNames].some((name) => !availableNames.has(name))) {
      const gameLayouts = await this.scanner.scan(workspace, {
        patterns: layoutPatterns,
        rootKinds: ['game', 'dlc'],
        ...(signal === undefined ? {} : { signal }),
      });
      const gameGraph = this.graphForFiles(gameLayouts, `game-layout:${workspaceId}`).graph;
      const selectedPaths = new Set(
        selectedElements(gameGraph, windowName, [...requiredNames]).map(
          ({ sourcePath }) => sourcePath,
        ),
      );
      layoutFiles = mergeScannedFiles(
        layoutFiles,
        gameLayouts.filter(({ displayPath }) => selectedPaths.has(displayPath)),
      );
      layoutGraph = this.graphForFiles(layoutFiles, `merged-layout:${workspaceId}`).graph;
    }
    if (!layoutGraph.elements.some(({ name }) => name === windowName))
      assertTargetWindowAvailable(layoutGraph, windowName);
    await stage('Scanning GUI definitions and localisation');
    const [linkedDefinitions, localisation] = await Promise.all([
      this.scanner.scan(workspace, {
        patterns: guiLinkedDefinitionPatterns(workspace),
        ...(signal === undefined ? {} : { signal }),
      }),
      this.scanner.scan(workspace, {
        patterns: guiLocalisationPatterns(workspace, languages),
        ...(signal === undefined ? {} : { signal }),
      }),
    ]);
    const definitionFiles = mergeScannedFiles(layoutFiles, linkedDefinitions, localisation);
    await stage('Building GUI source graph');
    const definitions = this.graphForFiles(
      definitionFiles,
      `definitions:${workspaceId}`,
      additionalLocalisationKeys,
    );
    assertTargetWindowAvailable(definitions.graph, windowName);
    // Keys the game refuses at load, checked against the game's own .gui files (issue 220).
    const gameLayoutFiles = await this.scanner.scan(workspace, {
      patterns: layoutPatterns,
      rootKinds: ['game', 'dlc'],
      ...(signal === undefined ? {} : { signal }),
    });
    // Without an installed game there is no evidence of what the game parses: no check.
    const engineKeyInventory = guiEngineKeyInventory(gameLayoutFiles);
    const engineKeyDiagnostics =
      engineKeyInventory === undefined
        ? undefined
        : guiEngineKeyDiagnostics(
            definitionFiles,
            selectedElements(definitions.graph, windowName, additionalTemplateNames),
            engineKeyInventory,
            guiScrollbarTypes([...overlayLayouts, ...gameLayoutFiles]),
          );
    // Only a window with country-bound slots reads the leader and ideology sources.
    const windowAssetPatterns =
      countrySlots(windowName) === undefined
        ? additionalAssetPatterns.filter(
            (pattern) => !/^(?:common\/(?:characters|ideologies)|gfx\/leaders)\//u.test(pattern),
          )
        : additionalAssetPatterns;
    const referencedPatterns = [
      ...referencedAssetPatternsForWindow(
        definitions.graph,
        windowName,
        additionalSpriteNames,
        languages,
        additionalTemplateNames,
        includeImmediateTooltip,
      ).filter((pattern) => !pattern.startsWith('gfx/flags/')),
      ...windowAssetPatterns,
    ];
    await stage('Loading selected GUI assets');
    const linkedFolders = new Set<string>();
    const onSkippedLink = ({
      rootKind,
      relativePath,
    }: {
      rootKind: string;
      relativePath: string;
    }) => linkedFolders.add(`${rootKind}:${relativePath}`);
    const exactReferenced =
      referencedPatterns.length === 0
        ? []
        : await this.scanner.scan(workspace, {
            patterns: referencedPatterns,
            onSkippedLink,
            ...(signal === undefined ? {} : { signal }),
          });
    signal?.throwIfAborted();
    const fallbackPatterns = basenameFallbackPatterns(referencedPatterns, exactReferenced, [
      ...workspace.registration.roots.gfx,
      ...workspace.registration.roots.interface,
      'fonts',
    ]);
    const fallbackReferenced =
      fallbackPatterns.length === 0
        ? []
        : await this.scanner.scan(workspace, {
            patterns: fallbackPatterns,
            onSkippedLink,
            ...(signal === undefined ? {} : { signal }),
          });
    const slotAssets = countrySlotAssets(
      windowAssetPatterns,
      exactReferenced,
      definitions.graph.sprites,
    );
    const slotFiles =
      slotAssets.patterns.length === 0
        ? []
        : await this.scanner.scan(workspace, {
            patterns: slotAssets.patterns,
            onSkippedLink,
            ...(signal === undefined ? {} : { signal }),
          });
    const referenced = mergeScannedFiles(exactReferenced, fallbackReferenced, slotFiles);
    const fontPagePatterns = bmFontPagePatterns(referenced);
    const exactFontPages =
      fontPagePatterns.length === 0
        ? []
        : await this.scanner.scan(workspace, {
            patterns: fontPagePatterns,
            ...(signal === undefined ? {} : { signal }),
          });
    signal?.throwIfAborted();
    const fontPageFallbackPatterns = basenameFallbackPatterns(fontPagePatterns, exactFontPages, [
      ...workspace.registration.roots.gfx,
      ...workspace.registration.roots.interface,
      'fonts',
    ]);
    const fallbackFontPages =
      fontPageFallbackPatterns.length === 0
        ? []
        : await this.scanner.scan(workspace, {
            patterns: fontPageFallbackPatterns,
            ...(signal === undefined ? {} : { signal }),
          });
    const fontPages = mergeScannedFiles(exactFontPages, fallbackFontPages);
    signal?.throwIfAborted();
    const windowElements = selectedElements(definitions.graph, windowName, additionalTemplateNames);
    const selectedPaths = new Set(windowElements.map(({ sourcePath }) => sourcePath));
    const namedSprites = new Set([...additionalSpriteNames, ...slotAssets.spriteNames]);
    const namedFonts = new Set<string>();
    for (const element of windowElements) {
      collectNamedAttributes(
        element.attributes,
        new Set(['spriteType', 'quadTextureSprite']),
        namedSprites,
      );
      collectNamedAttributes(element.attributes, new Set(['font', 'buttonFont']), namedFonts);
    }
    const assetPaths = new Set(referencedPatterns.map((value) => value.toLowerCase()));
    for (const sprite of definitions.graph.sprites)
      if (
        namedSprites.has(sprite.name) ||
        [sprite.texturePath, sprite.texturePath2, sprite.effectFile].some(
          (value) =>
            value !== undefined &&
            referenceVariants(value).some((variant) => assetPaths.has(variant.toLowerCase())),
        )
      )
        selectedPaths.add(sprite.sourcePath);
    for (const font of definitions.graph.fonts)
      if (
        namedFonts.has(font.name) ||
        font.assetPaths.some((value) =>
          referenceVariants(value).some((variant) => assetPaths.has(variant.toLowerCase())),
        )
      )
        selectedPaths.add(font.sourcePath);
    keepReferencedDefinitionSources(definitions.graph, selectedPaths);
    const files = mergeScannedFiles(
      definitions.files.filter(
        (file) =>
          !/\.(?:gui|gfx)$/iu.test(file.relativePath) || selectedPaths.has(file.displayPath),
      ),
      referenced,
      fontPages,
    );
    await stage('Resolving selected GUI assets');
    const scanned = this.graphForFiles(
      files,
      `window:${workspaceId}:${windowName}`,
      additionalLocalisationKeys,
    );
    return {
      ...scanned,
      ...(linkedFolders.size === 0
        ? {}
        : { linkedFolders: [...linkedFolders].sort(compareCodeUnits) }),
      ...(engineKeyDiagnostics === undefined ? {} : { engineKeyDiagnostics }),
    };
  }

  public async lint(
    input: GuiStudioLintInput,
  ): Promise<{ scene: GuiScene; graph: GuiSourceGraph; validation: GuiValidationResult }> {
    input.signal?.throwIfAborted();
    const placeholderScenario = parsePreviewScenario(input.scenario);
    const explicitRelatedScenarios = (input.relatedScenarios ?? []).map(parsePreviewScenario);
    const generatedOptions =
      input.generatedScenarios === undefined
        ? undefined
        : parseGeneratedScenarioOptions(input.generatedScenarios);
    const scanned = await this.scanWindow(
      input.workspaceId,
      input.windowName,
      input.principal,
      input.signal,
      [placeholderScenario.language, ...explicitRelatedScenarios.map(({ language }) => language)],
      scenarioSpriteNames(
        [placeholderScenario, ...explicitRelatedScenarios],
        generatedOptions?.textSamples,
      ),
      scenarioTemplateNames([placeholderScenario, ...explicitRelatedScenarios]),
      scenarioCountryAssetPatterns(
        [placeholderScenario, ...explicitRelatedScenarios],
        generatedOptions?.enabled === true,
      ),
      scenarioLocalisationKeys([placeholderScenario, ...explicitRelatedScenarios]),
      [placeholderScenario, ...explicitRelatedScenarios].some(
        ({ tooltip }) => tooltip !== undefined,
      ),
      input.progress,
    );
    let builtDefinitions: ClausewitzEvaluationDefinitions | undefined;
    const evaluationDefinitions = () =>
      (builtDefinitions ??= ClausewitzEvaluationDefinitions.build(scanned));
    const resolveLocalisation = (target: GuiPreviewScenario) =>
      resolveScenarioScriptedLocalisation(
        scanned.graph,
        input.windowName,
        target,
        evaluationDefinitions,
      );
    const suppliedScenario = resolveLocalisation(placeholderScenario);
    const generatedScenarios =
      generatedOptions === undefined
        ? []
        : generateGuiPreviewScenarios(
            scanned.graph,
            input.windowName,
            placeholderScenario,
            generatedOptions,
            evaluationDefinitions(),
          );
    const scenario = generatedScenarios[0] ?? suppliedScenario;
    const relatedScenarios = [
      ...(generatedOptions?.preservePlaceholder === true && generatedScenarios.length > 0
        ? [suppliedScenario]
        : []),
      ...generatedScenarios.slice(1),
      ...explicitRelatedScenarios.map(resolveLocalisation),
    ];
    assertUniqueScenarioIds([scenario, ...relatedScenarios]);
    const budget = new RenderBudget();
    const catalog = new GuiAssetCatalog(
      scanned.graph,
      scanned.files,
      budget,
      scenario.language,
      scanned.linkedFolders,
    );
    await renderStage(input, 'Laying out GUI and decoding visible assets');
    const scene = await buildGuiScene(
      scanned.graph,
      scanned.files,
      input.windowName,
      scenario,
      catalog,
    );
    const relatedScenes: GuiScene[] = [];
    for (const related of relatedScenarios) {
      input.signal?.throwIfAborted();
      relatedScenes.push(
        await buildGuiScene(scanned.graph, scanned.files, input.windowName, related, catalog),
      );
    }
    const validationGraph = projectGuiGraphForArtifact(
      scanned.graph,
      [scene, ...relatedScenes].flatMap(({ elements }) => elements.map(({ sourceId }) => sourceId)),
    ).graph;
    const validation = withGraphDiagnostics(
      validationGraph,
      await validateGuiScene(validationGraph, scene, scanned.files, relatedScenes, catalog),
    );
    addEngineKeyValidation(validation, scanned.engineKeyDiagnostics);
    return { scene, graph: scanned.graph, validation };
  }

  public async compare(input: GuiStudioCompareInput): Promise<GuiStudioCompareResult> {
    input.signal?.throwIfAborted();
    const budget = new RenderBudget();
    const beforeScenario = parsePreviewScenario(input.before);
    const afterScenario = parsePreviewScenario(input.after);
    const scanned = await this.scanWindow(
      input.workspaceId,
      input.windowName,
      input.principal,
      input.signal,
      [beforeScenario.language, afterScenario.language],
      scenarioSpriteNames([beforeScenario, afterScenario]),
      scenarioTemplateNames([beforeScenario, afterScenario]),
      scenarioCountryAssetPatterns([beforeScenario, afterScenario]),
      scenarioLocalisationKeys([beforeScenario, afterScenario]),
      [beforeScenario, afterScenario].some(({ tooltip }) => tooltip !== undefined),
    );
    const beforeCatalog = new GuiAssetCatalog(
      scanned.graph,
      scanned.files,
      budget,
      beforeScenario.language,
    );
    const afterCatalog = new GuiAssetCatalog(
      scanned.graph,
      scanned.files,
      budget,
      afterScenario.language,
    );
    const before = await buildGuiScene(
      scanned.graph,
      scanned.files,
      input.windowName,
      beforeScenario,
      beforeCatalog,
    );
    const after = await buildGuiScene(
      scanned.graph,
      scanned.files,
      input.windowName,
      afterScenario,
      afterCatalog,
    );
    // One full raster at a time keeps the peak native memory of a comparison to a single render.
    const beforeRender = await renderGuiScene(before, ['full'], input.signal, budget);
    const afterRender = await renderGuiScene(after, ['full'], input.signal, budget);
    const comparison = await compareGuiImages(
      fullImage(beforeRender).png,
      fullImage(afterRender).png,
      budget,
      input.signal,
    );
    const evidenceJson = `${canonicalJson({
      offline: true,
      kind: 'gui-comparison',
      windowName: input.windowName,
      sourceHashes: scanned.graph.sourceHashes,
      before: {
        scenario: before.scenario,
        sourceRevision: before.sourceRevision,
        fidelity: before.fidelity,
      },
      after: {
        scenario: after.scenario,
        sourceRevision: after.sourceRevision,
        fidelity: after.fidelity,
      },
      comparison: JSON.parse(comparison.json) as unknown,
    })}\n`;
    return { before, after, comparison, evidenceJson, graph: scanned.graph };
  }

  /**
   * One window drawn once per scenario, cropped to the window. The sources are scanned once for
   * all of them, and each picture is stored before the next one is drawn, so a long list holds
   * one picture in memory.
   */
  public async renderPictures(
    input: GuiStudioPicturesInput,
  ): Promise<{ filesScanned: readonly string[]; pictures: GuiStudioPicture[] }> {
    const workspace = this.resolver.get(input.workspaceId, input.principal);
    const requested = input.scenarios.map(({ name, scenario }) => ({
      name,
      scenario: parsePreviewScenario(scenario),
    }));
    const scenarios = requested.map(({ scenario }) => scenario);
    const scanned = await this.scanWindow(
      input.workspaceId,
      input.windowName,
      input.principal,
      input.signal,
      scenarios.map(({ language }) => language),
      scenarioSpriteNames(scenarios),
      scenarioTemplateNames(scenarios),
      scenarioCountryAssetPatterns(scenarios),
      scenarioLocalisationKeys(scenarios),
      scenarios.some(({ tooltip }) => tooltip !== undefined),
    );
    let definitions: ClausewitzEvaluationDefinitions | undefined;
    let catalog: GuiAssetCatalog | undefined;
    const pictures: GuiStudioPicture[] = [];
    for (const [index, { name, scenario }] of requested.entries()) {
      input.signal?.throwIfAborted();
      // Decoded textures count against a catalog's budget, so a long list starts a new one.
      if (catalog === undefined || index % PICTURES_PER_CATALOG === 0)
        catalog = new GuiAssetCatalog(
          scanned.graph,
          scanned.files,
          new RenderBudget(),
          scenario.language,
          scanned.linkedFolders,
        );
      const scene = await buildGuiScene(
        scanned.graph,
        scanned.files,
        input.windowName,
        resolveScenarioScriptedLocalisation(
          scanned.graph,
          input.windowName,
          scenario,
          () => (definitions ??= ClausewitzEvaluationDefinitions.build(scanned)),
        ),
        catalog,
      );
      const render = await renderGuiScene(
        scene,
        ['full', 'cropped'],
        input.signal,
        new RenderBudget(),
      );
      const image = render.images.find(({ variant }) => variant === 'cropped') ?? fullImage(render);
      const artifact = await this.artifacts.putChunked(
        workspace,
        `${safeSlug(name)}.png`,
        'image/png',
        image.png,
        guiArtifactProvenance(scanned.graph, 'gui-window-picture', scene),
        undefined,
        input.signal,
      );
      pictures.push({
        name,
        scene,
        width: image.width,
        height: image.height,
        png: image.png,
        artifact,
      });
    }
    return { filesScanned: scanned.graph.filesScanned, pictures };
  }

  public async renderAndStore(input: GuiStudioRenderInput): Promise<GuiArtifactSet> {
    input.signal?.throwIfAborted();
    const budget = new RenderBudget();
    const workspace = this.resolver.get(input.workspaceId, input.principal);
    const placeholderScenario = parsePreviewScenario(input.scenario);
    const explicitRelatedScenarios = (input.relatedScenarios ?? []).map(parsePreviewScenario);
    const requestedBaselineScenario =
      input.comparisonScenario === undefined
        ? undefined
        : parsePreviewScenario(input.comparisonScenario);
    const generatedOptions =
      input.generatedScenarios === undefined
        ? undefined
        : parseGeneratedScenarioOptions(input.generatedScenarios);
    const scanned = await this.scanWindow(
      input.workspaceId,
      input.windowName,
      input.principal,
      input.signal,
      [
        placeholderScenario.language,
        ...(requestedBaselineScenario === undefined ? [] : [requestedBaselineScenario.language]),
        ...explicitRelatedScenarios.map(({ language }) => language),
      ],
      scenarioSpriteNames(
        [
          placeholderScenario,
          ...(requestedBaselineScenario === undefined ? [] : [requestedBaselineScenario]),
          ...explicitRelatedScenarios,
        ],
        generatedOptions?.textSamples,
      ),
      scenarioTemplateNames([
        placeholderScenario,
        ...(requestedBaselineScenario === undefined ? [] : [requestedBaselineScenario]),
        ...explicitRelatedScenarios,
      ]),
      scenarioCountryAssetPatterns(
        [
          placeholderScenario,
          ...(requestedBaselineScenario === undefined ? [] : [requestedBaselineScenario]),
          ...explicitRelatedScenarios,
        ],
        generatedOptions?.enabled === true,
      ),
      scenarioLocalisationKeys([
        placeholderScenario,
        ...(requestedBaselineScenario === undefined ? [] : [requestedBaselineScenario]),
        ...explicitRelatedScenarios,
      ]),
      [
        placeholderScenario,
        ...(requestedBaselineScenario === undefined ? [] : [requestedBaselineScenario]),
        ...explicitRelatedScenarios,
      ].some(({ tooltip }) => tooltip !== undefined),
      input.progress,
    );
    let builtDefinitions: ClausewitzEvaluationDefinitions | undefined;
    const evaluationDefinitions = () =>
      (builtDefinitions ??= ClausewitzEvaluationDefinitions.build(scanned));
    const resolveLocalisation = (target: GuiPreviewScenario) =>
      resolveScenarioScriptedLocalisation(
        scanned.graph,
        input.windowName,
        target,
        evaluationDefinitions,
      );
    const suppliedScenario = resolveLocalisation(placeholderScenario);
    const generatedScenarios =
      generatedOptions === undefined
        ? []
        : generateGuiPreviewScenarios(
            scanned.graph,
            input.windowName,
            placeholderScenario,
            generatedOptions,
            evaluationDefinitions(),
          );
    const scenario = generatedScenarios[0] ?? suppliedScenario;
    const relatedScenarios = [
      ...(generatedOptions?.preservePlaceholder === true && generatedScenarios.length > 0
        ? [suppliedScenario]
        : []),
      ...generatedScenarios.slice(1),
      ...explicitRelatedScenarios.map(resolveLocalisation),
    ];
    assertUniqueScenarioIds([scenario, ...relatedScenarios]);
    const baselineScenario =
      requestedBaselineScenario ??
      parsePreviewScenario({ ...scenario, id: `${scenario.id}-comparison`, state: 'normal' });
    const catalog = new GuiAssetCatalog(
      scanned.graph,
      scanned.files,
      budget,
      scenario.language,
      scanned.linkedFolders,
    );
    await renderStage(input, 'Laying out GUI and decoding visible assets');
    const scene = await buildGuiScene(
      scanned.graph,
      scanned.files,
      input.windowName,
      scenario,
      catalog,
    );
    // A name that is no window draws nothing: refuse before any picture or artifact exists.
    if (scene.diagnostics.some(({ code }) => code === 'GUI_WINDOW_MISSING'))
      throw await this.windowNotFound(
        input.workspaceId,
        input.windowName,
        input.principal,
        input.signal,
      );
    await renderStage(input, 'Rasterizing GUI views');
    const render = await renderGuiScene(scene, undefined, input.signal, budget);
    const fullRenderCache = new Map<string, GuiRenderResult['images'][number]>([
      [visualSceneKey(scene), fullImage(render)],
    ]);
    const renderFull = async (target: GuiScene): Promise<GuiRenderResult['images'][number]> => {
      const key = visualSceneKey(target);
      const cached = fullRenderCache.get(key);
      if (cached !== undefined) return cached;
      const image = fullImage(await renderGuiScene(target, ['full'], input.signal, budget));
      fullRenderCache.set(key, image);
      return image;
    };
    const scenarioScenes: GuiScene[] = [scene];
    const scenarioItems: GalleryItem[] = [];
    for (const variantScenario of [scenario, ...relatedScenarios]) {
      input.signal?.throwIfAborted();
      const variantScene =
        variantScenario.id === scenario.id
          ? scene
          : await buildGuiScene(
              scanned.graph,
              scanned.files,
              input.windowName,
              variantScenario,
              catalog,
            );
      if (variantScene !== scene) scenarioScenes.push(variantScene);
      const image = variantScene === scene ? fullImage(render) : await renderFull(variantScene);
      scenarioItems.push({
        label: variantScenario.description ?? variantScenario.id,
        png: image.png,
        width: image.width,
        height: image.height,
      });
    }
    const stateScenes: GuiScene[] = [];
    const stateItems: GalleryItem[] = [];
    for (const state of input.states ?? [...galleryStates]) {
      input.signal?.throwIfAborted();
      const stateScenario = scenarioWith(scenario, { id: `${scenario.id}-${state}`, state });
      const stateScene = await buildGuiScene(
        scanned.graph,
        scanned.files,
        input.windowName,
        stateScenario,
        catalog,
      );
      stateScenes.push(stateScene);
      const image = await renderFull(stateScene);
      stateItems.push({ label: state, png: image.png, width: image.width, height: image.height });
    }
    const resolutionScenes: GuiScene[] = [];
    const resolutionItems: GalleryItem[] = [];
    const resolutions = input.resolutions ?? [
      { width: 1280, height: 720, uiScale: 1 },
      { width: 1920, height: 1080, uiScale: 1 },
      { width: 2560, height: 1440, uiScale: 1 },
      { width: 1920, height: 1080, uiScale: 1.25 },
    ];
    for (const resolution of resolutions) {
      input.signal?.throwIfAborted();
      const uiScale = resolution.uiScale ?? scenario.uiScale;
      const resolutionScenario = scenarioWith(scenario, {
        id: `${scenario.id}-${resolution.width}x${resolution.height}-${uiScale}`,
        resolution: { width: resolution.width, height: resolution.height },
        uiScale,
      });
      const resolutionScene = await buildGuiScene(
        scanned.graph,
        scanned.files,
        input.windowName,
        resolutionScenario,
        catalog,
      );
      resolutionScenes.push(resolutionScene);
      const image = await renderFull(resolutionScene);
      resolutionItems.push({
        label: `${resolution.width}×${resolution.height} · UI ${uiScale}`,
        png: image.png,
        width: image.width,
        height: image.height,
      });
    }
    const baselineScene = await buildGuiScene(
      scanned.graph,
      scanned.files,
      input.windowName,
      baselineScenario,
      catalog,
    );
    const baselineImage = await renderFull(baselineScene);
    const comparison = await compareGuiImages(
      baselineImage.png,
      fullImage(render).png,
      budget,
      input.signal,
    );
    let sourceBaselineScene: GuiScene | undefined;
    let sourceBaselineImage: GuiRenderResult['images'][number] | undefined;
    let sourceComparison: GuiComparisonResult | undefined;
    if (input.sourceBaseline !== undefined) {
      const { relativePath, source } = input.sourceBaseline;
      guiTextPackageFileKind(workspace, relativePath, true);
      const original = scanned.files.find(
        (file) =>
          file.rootKind === 'mod' &&
          portableSourcePathKey(file.relativePath) === portableSourcePathKey(relativePath),
      );
      if (original === undefined)
        throw new ServiceError(
          'GUI_SOURCE_BASELINE_FILE_MISSING',
          'Source baseline must identify a scanned mod-owned GUI file',
          { relativePath },
        );
      const bytes = Buffer.from(source, 'utf8');
      if (bytes.length > SOURCE_MAX_BYTES)
        throw new ServiceError(
          'GUI_SOURCE_BASELINE_TOO_LARGE',
          'Source baseline exceeds the file byte limit',
        );
      const baselineFiles = overlayGuiTextPackageFiles(scanned.files, [
        {
          relativePath,
          kind: 'gui',
          bytes,
          absolutePath: original.absolutePath,
          loadOrder: original.loadOrder,
        },
      ]);
      const baselineGraph = this.graphForFiles(
        baselineFiles,
        `source-baseline:${input.workspaceId}`,
        scenarioLocalisationKeys([scenario]),
      ).graph;
      if (!baselineGraph.elements.some(({ name }) => name === input.windowName))
        throw new ServiceError(
          'GUI_SOURCE_BASELINE_WINDOW_MISSING',
          'Source baseline does not define the requested GUI window',
          { relativePath, windowName: input.windowName },
        );
      sourceBaselineScene = await buildGuiScene(
        baselineGraph,
        baselineFiles,
        input.windowName,
        scenario,
        new GuiAssetCatalog(baselineGraph, baselineFiles, budget, scenario.language),
      );
      sourceBaselineImage = await renderFull(sourceBaselineScene);
      sourceComparison = await compareGuiImages(
        sourceBaselineImage.png,
        fullImage(render).png,
        budget,
        input.signal,
      );
    }
    const renderedSourceIds = [
      ...scenarioScenes,
      ...stateScenes,
      ...resolutionScenes,
      baselineScene,
    ].flatMap(({ elements }) => elements.map(({ sourceId }) => sourceId));
    const validationGraph = projectGuiGraphForArtifact(scanned.graph, renderedSourceIds).graph;
    const validation = await validateGuiScene(
      validationGraph,
      scene,
      scanned.files,
      scenarioScenes.slice(1),
      catalog,
    );
    const stateValidation = validateStateMatrix(stateScenes);
    const resolutionValidation = validateResolutionDrift(resolutionScenes);
    validation.diagnostics.push(
      ...stateValidation.diagnostics,
      ...resolutionValidation.diagnostics,
    );
    validation.checks.push(...stateValidation.checks, ...resolutionValidation.checks);
    if (scene.elements.length > HIERARCHY_MAX_ROWS)
      validation.diagnostics.push({
        code: 'GUI_HIERARCHY_PICTURE_TRUNCATED',
        severity: 'info',
        category: 'rendering',
        message: `The hierarchy picture draws ${HIERARCHY_MAX_ROWS - 1} of ${scene.elements.length} elements; the layout JSON lists every one`,
      });
    addEngineKeyValidation(validation, scanned.engineKeyDiagnostics);
    const completeValidation = withGraphDiagnostics(validationGraph, validation);

    await renderStage(input, 'Writing GUI galleries and evidence');
    const scenarioGallerySvg = renderGallerySvg(
      `${input.windowName} scripted scenario matrix`,
      scenarioItems,
    );
    const stateGallerySvg = renderGallerySvg(`${input.windowName} state matrix`, stateItems);
    const resolutionGallerySvg = renderGallerySvg(
      `${input.windowName} resolution and UI-scale matrix`,
      resolutionItems,
    );
    const scenarioGallerySize = galleryDimensions(scenarioItems);
    const stateGallerySize = galleryDimensions(stateItems);
    const resolutionGallerySize = galleryDimensions(resolutionItems);
    const galleryBudget = new RenderBudget();
    galleryBudget.reserve(
      scenarioGallerySize.width,
      scenarioGallerySize.height,
      'GUI scripted scenario gallery PNG',
    );
    galleryBudget.reserve(stateGallerySize.width, stateGallerySize.height, 'GUI state gallery PNG');
    galleryBudget.reserve(
      resolutionGallerySize.width,
      resolutionGallerySize.height,
      'GUI resolution gallery PNG',
    );
    galleryBudget.reserveRasterOperation(
      `gui-gallery:${sha256Bytes(scenarioGallerySvg)}`,
      'GUI scripted scenario gallery SVG rasterization',
    );
    galleryBudget.reserveRasterOperation(
      `gui-gallery:${sha256Bytes(stateGallerySvg)}`,
      'GUI state gallery SVG rasterization',
    );
    galleryBudget.reserveRasterOperation(
      `gui-gallery:${sha256Bytes(resolutionGallerySvg)}`,
      'GUI resolution gallery SVG rasterization',
    );
    const rasterizeGallery = (svg: string): Promise<Buffer> =>
      sharp(Buffer.from(svg), { limitInputPixels: RENDER_MAX_PIXELS })
        .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
        .toBuffer();
    // Gallery canvases are large and independent; rasterize them one at a time.
    const scenarioGalleryPng = await rasterizeGallery(scenarioGallerySvg);
    const stateGalleryPng = await rasterizeGallery(stateGallerySvg);
    const resolutionGalleryPng = await rasterizeGallery(resolutionGallerySvg);
    const slug = safeSlug(input.windowName);
    const projectedArtifactGraph = projectGuiGraphForArtifact(scanned.graph, [
      ...new Set(
        [...scenarioScenes, ...stateScenes, ...resolutionScenes, baselineScene].flatMap(
          ({ elements }) => elements.map(({ sourceId }) => sourceId),
        ),
      ),
    ]);
    const writes: ArtifactWrite[] = [];
    const add = (
      name: string,
      mimeType: string,
      content: Buffer | string,
      kind: string,
      scenarioScenes: readonly GuiScene[] = [scene],
      metadata: Record<string, unknown> = {},
    ): void => {
      input.signal?.throwIfAborted();
      writes.push({
        name,
        mimeType,
        content,
        provenance: guiArtifactProvenance(
          scanned.graph,
          kind,
          scenarioScenes[0] ?? scene,
          scenarioScenes,
          metadata,
        ),
      });
    };
    for (const image of render.images) {
      add(`${slug}-${image.variant}.svg`, 'image/svg+xml', image.svg, `gui-${image.variant}-svg`);
      add(`${slug}-${image.variant}.png`, 'image/png', image.png, `gui-${image.variant}-png`);
    }
    add(`${slug}-hierarchy.svg`, 'image/svg+xml', render.hierarchySvg, 'gui-hierarchy');
    add(`${slug}-layout.json`, 'application/json', render.layoutJson, 'gui-layout-json');
    add(`${slug}-scenario.json`, 'application/json', render.scenarioJson, 'gui-preview-scenario');
    add(
      `${slug}-fidelity.json`,
      'application/json',
      `${canonicalJson({ offline: true, fidelity: render.fidelity })}\n`,
      'gui-fidelity-report',
    );
    add(
      `${slug}-source-graph.json`,
      'application/json',
      `${canonicalJson({
        schemaVersion: 1,
        graph: projectedArtifactGraph.graph,
        ...(projectedArtifactGraph.projection === undefined
          ? {}
          : { graphProjection: projectedArtifactGraph.projection }),
      })}\n`,
      'gui-source-graph',
    );
    add(
      `${slug}-validation.json`,
      'application/json',
      `${canonicalJson(completeValidation)}\n`,
      'gui-validation-report',
      [...scenarioScenes, ...stateScenes, ...resolutionScenes],
    );
    add(
      `${slug}-scenario-matrix.svg`,
      'image/svg+xml',
      scenarioGallerySvg,
      'gui-scripted-scenario-matrix',
      scenarioScenes,
    );
    add(
      `${slug}-scenario-matrix.png`,
      'image/png',
      scenarioGalleryPng,
      'gui-scripted-scenario-matrix',
      scenarioScenes,
    );
    add(
      `${slug}-scenario-matrix.json`,
      'application/json',
      `${canonicalJson(scenarioMatrixEvidence(scanned.graph, scenarioScenes))}\n`,
      'gui-scripted-scenario-matrix-json',
      scenarioScenes,
    );
    add(
      `${slug}-state-matrix.svg`,
      'image/svg+xml',
      stateGallerySvg,
      'gui-state-matrix',
      stateScenes,
    );
    add(`${slug}-state-matrix.png`, 'image/png', stateGalleryPng, 'gui-state-matrix', stateScenes);
    add(
      `${slug}-state-matrix.json`,
      'application/json',
      `${canonicalJson({ offline: true, scenarios: stateScenes.map(({ scenario: stateScenario, fidelity }) => ({ scenario: stateScenario, fidelity })) })}\n`,
      'gui-state-matrix-json',
      stateScenes,
    );
    add(
      `${slug}-resolution-scale.svg`,
      'image/svg+xml',
      resolutionGallerySvg,
      'gui-resolution-scale-matrix',
      resolutionScenes,
    );
    add(
      `${slug}-resolution-scale.png`,
      'image/png',
      resolutionGalleryPng,
      'gui-resolution-scale-matrix',
      resolutionScenes,
    );
    add(
      `${slug}-resolution-scale.json`,
      'application/json',
      `${canonicalJson({ offline: true, scenarios: resolutionScenes.map(({ scenario: resolutionScenario, fidelity }) => ({ scenario: resolutionScenario, fidelity })) })}\n`,
      'gui-resolution-scale-json',
      resolutionScenes,
    );
    add(`${slug}-comparison.png`, 'image/png', comparison.png, 'gui-before-after-comparison', [
      scene,
      baselineScene,
    ]);
    add(
      `${slug}-comparison.json`,
      'application/json',
      comparison.json,
      'gui-before-after-comparison',
      [scene, baselineScene],
    );
    if (
      sourceBaselineScene !== undefined &&
      sourceBaselineImage !== undefined &&
      sourceComparison !== undefined
    ) {
      add(
        `${slug}-source-baseline.png`,
        'image/png',
        sourceBaselineImage.png,
        'gui-source-baseline',
        [sourceBaselineScene],
      );
      add(
        `${slug}-source-comparison.png`,
        'image/png',
        sourceComparison.png,
        'gui-source-comparison',
        [sourceBaselineScene, scene],
      );
      add(
        `${slug}-source-comparison.json`,
        'application/json',
        `${canonicalJson({
          kind: 'gui-source-comparison',
          scenario,
          before: {
            sourceRevision: sourceBaselineScene.sourceRevision,
            sourcePath: input.sourceBaseline!.relativePath,
            sourceHash: sha256Bytes(Buffer.from(input.sourceBaseline!.source, 'utf8')),
          },
          after: { sourceRevision: scene.sourceRevision },
          comparison: JSON.parse(sourceComparison.json) as unknown,
        })}\n`,
        'gui-source-comparison',
        [sourceBaselineScene, scene],
      );
    }
    const stored = await this.artifacts.withAtomicChunkedWrites(
      workspace,
      writes,
      (artifacts) => Promise.resolve([...artifacts]),
      input.signal,
    );
    return {
      artifacts: stored,
      filesScanned: scanned.graph.filesScanned,
      render,
      scenarioScenes,
      stateScenes,
      resolutionScenes,
      comparison,
      ...(sourceComparison === undefined ? {} : { sourceComparison }),
      validation: completeValidation,
    };
  }

  public async planSource(input: PlanGuiSourceInput): Promise<TransactionManifest> {
    input.signal?.throwIfAborted();
    const workspace = this.resolver.get(input.workspaceId, input.principal);
    guiTextPackageFileKind(workspace, input.relativePath, true);
    if ((input.source === undefined) === (input.patches === undefined))
      throw new ServiceError(
        'GUI_SOURCE_MODE_INVALID',
        'Provide either a new source file or targeted source patches',
      );
    if (input.patches !== undefined && (input.additionalFiles?.length ?? 0) > 0) {
      throw new ServiceError(
        'GUI_TEXT_PACKAGE_PATCH_MODE_INVALID',
        'Additional GUI text-package files are accepted only with whole-source or helper rewrites',
      );
    }

    let prepared: PreparedGuiTextPackageFile[];
    if (input.patches !== undefined) {
      if (
        input.expectedSourceHash === undefined ||
        !/^[a-f0-9]{64}$/u.test(input.expectedSourceHash)
      )
        throw new ServiceError(
          'GUI_EXPECTED_SOURCE_HASH_REQUIRED',
          'Targeted GUI patches require the exact expected source hash',
        );
      const existing = await this.resolver.resolvePath(
        input.workspaceId,
        input.relativePath,
        'read',
        ['mod'],
        input.principal,
      );
      const before = await readFile(existing.path);
      if (sha256Bytes(before) !== input.expectedSourceHash)
        throw new ServiceError(
          'GUI_SOURCE_STALE',
          'GUI source changed after the patch was prepared',
        );
      const document = parseClausewitz(before, `mod:${input.relativePath}`);
      const limitDiagnostics = sourcePartialLimitDiagnostics(document.diagnostics);
      if (limitDiagnostics.length > 0) {
        throw new ServiceError(
          'GUI_TARGET_SOURCE_SKIPPED_LIMIT',
          'The targeted GUI source exceeds a parser limit and cannot be patched safely',
          {
            path: `mod:${input.relativePath}`,
            reasonCodes: [...new Set(limitDiagnostics.map(({ code }) => code))],
          },
        );
      }
      for (const patch of input.patches) {
        if (document.text.slice(patch.start, patch.end) !== patch.expectedText) {
          throw new ServiceError(
            'GUI_PATCH_PRECONDITION_FAILED',
            'A targeted GUI patch no longer matches its expected token range',
            { start: patch.start, end: patch.end },
          );
        }
      }
      assertGuiSourcePatchesSafe(document, input.patches);
      const proposedBytes = applyReplacements(document, input.patches);
      prepared = [
        {
          relativePath: input.relativePath,
          kind: 'gui',
          bytes: proposedBytes,
          absolutePath: existing.path,
          loadOrder: existing.root.loadOrder,
        },
      ];
    } else {
      if (input.source === undefined)
        throw new ServiceError('GUI_SOURCE_REQUIRED', 'A new GUI source file requires source text');
      const requests = [
        { relativePath: input.relativePath, source: input.source, main: true },
        ...(input.additionalFiles ?? []).map((file) => ({ ...file, main: false })),
      ];
      if (requests.length > GUI_TEXT_PACKAGE_MAX_FILES) {
        throw new ServiceError(
          'GUI_TEXT_PACKAGE_FILE_BUDGET_BLOCKED',
          'GUI text package exceeds the fixed file-count ceiling',
          { files: requests.length, maximumFiles: GUI_TEXT_PACKAGE_MAX_FILES },
        );
      }
      const seen = new Map<string, string>();
      const classified = requests.map((request) => {
        const key = portableSourcePathKey(request.relativePath);
        const duplicate = seen.get(key);
        if (duplicate !== undefined) {
          throw new ServiceError(
            'GUI_TEXT_PACKAGE_DUPLICATE_PATH',
            'GUI text-package paths must be unique under portable path comparison',
            { first: duplicate, duplicate: request.relativePath },
          );
        }
        seen.set(key, request.relativePath);
        return {
          ...request,
          kind: guiTextPackageFileKind(workspace, request.relativePath, request.main),
        };
      });
      classified.sort((left, right) => compareCodeUnits(left.relativePath, right.relativePath));
      prepared = [];
      let totalBytes = 0;
      for (const request of classified) {
        input.signal?.throwIfAborted();
        const resolved = await this.resolver.resolvePath(
          input.workspaceId,
          request.relativePath,
          'write',
          ['mod'],
          input.principal,
        );
        let existingBytes: Buffer | undefined;
        try {
          existingBytes = await readFile(resolved.path);
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
        }
        const encoding =
          request.kind === 'localisation'
            ? 'utf8-bom'
            : existingBytes === undefined
              ? 'utf8'
              : decodeSource(existingBytes).encoding;
        const source = request.source.startsWith('\ufeff')
          ? request.source.slice(1)
          : request.source;
        const bytes = encodeSource(source, encoding);
        if (bytes.length > SOURCE_MAX_BYTES) {
          throw new ServiceError(
            'GUI_TEXT_PACKAGE_FILE_BYTE_BUDGET_BLOCKED',
            'A GUI text-package file exceeds the Clausewitz parser byte ceiling',
            {
              relativePath: request.relativePath,
              bytes: bytes.length,
              maximumBytes: SOURCE_MAX_BYTES,
            },
          );
        }
        totalBytes += bytes.length;
        if (!Number.isSafeInteger(totalBytes) || totalBytes > GUI_TEXT_PACKAGE_MAX_BYTES) {
          throw new ServiceError(
            'GUI_TEXT_PACKAGE_BYTE_BUDGET_BLOCKED',
            'GUI text package exceeds the fixed aggregate byte ceiling',
            { bytes: totalBytes, maximumBytes: GUI_TEXT_PACKAGE_MAX_BYTES },
          );
        }
        prepared.push({
          relativePath: request.relativePath,
          kind: request.kind,
          bytes,
          absolutePath: resolved.path,
          loadOrder: resolved.root.loadOrder,
        });
      }
    }

    const proposedSourceDiagnostics = prepared.flatMap(
      (file) => parseGuiTextPackageFile(file).diagnostics,
    );
    const blockingProposedSourceDiagnostics = proposedSourceDiagnostics.filter(
      ({ severity }) => severity === 'error' || severity === 'blocker',
    );
    if (blockingProposedSourceDiagnostics.length > 0)
      throw new ServiceError(
        'GUI_PROPOSED_SOURCE_INVALID',
        'Proposed GUI text package contains blocking parser diagnostics',
        {
          diagnostics: blockingProposedSourceDiagnostics.slice(0, 100),
          diagnosticCount: blockingProposedSourceDiagnostics.length,
        },
      );
    if ((input.windowName === undefined) !== (input.scenario === undefined))
      throw new Error('GUI visual preflight requires both windowName and scenario.');
    const previewScenario =
      input.scenario === undefined ? undefined : parsePreviewScenario(input.scenario);
    const initiallyScanned =
      input.windowName === undefined
        ? await this.scan(input.workspaceId, input.principal, input.signal)
        : await this.scanWindow(
            input.workspaceId,
            input.windowName,
            input.principal,
            input.signal,
            [previewScenario!.language],
            scenarioSpriteNames([previewScenario!]),
            scenarioTemplateNames([previewScenario!]),
            scenarioCountryAssetPatterns([previewScenario!]),
            scenarioLocalisationKeys([previewScenario!]),
            previewScenario!.tooltip !== undefined,
          );
    const exactTargets = await this.scanner.scan(workspace, {
      patterns: prepared.map(({ relativePath }) => relativePath),
      ...(input.signal === undefined ? {} : { signal: input.signal }),
    });
    const baselineFiles = mergeScannedFiles(initiallyScanned.files, exactTargets);
    const baseline = {
      files: baselineFiles,
      graph: buildGuiSourceGraph(baselineFiles, this.engine.indexFiles(baselineFiles)),
    };
    const preflightDiagnostics: Diagnostic[] = [];
    const preflightChecks: { id: string; passed: boolean; message: string }[] = [];
    const preflightArtifacts: ArtifactLink[] = [];
    let rewriteEvidenceArtifactName: string | undefined;
    let dependencyFiles = baseline.files;
    if (input.windowName !== undefined && input.scenario !== undefined) {
      let proposedFiles = overlayGuiTextPackageFiles(baseline.files, prepared);
      const scenario = parsePreviewScenario(input.scenario);
      const renderBudget = new RenderBudget();
      let proposedGraph = buildGuiSourceGraph(proposedFiles, this.engine.indexFiles(proposedFiles));
      const proposedAssetPatterns = [
        ...referencedAssetPatternsForWindow(
          proposedGraph,
          input.windowName,
          [],
          [scenario.language],
          scenarioTemplateNames([scenario]),
        ),
        ...scenarioCountryAssetPatterns([scenario]),
      ];
      const proposedLinks = new Set<string>();
      const onSkippedLink = ({
        rootKind,
        relativePath,
      }: {
        rootKind: string;
        relativePath: string;
      }) => proposedLinks.add(`${rootKind}:${relativePath}`);
      const exactProposedAssets =
        proposedAssetPatterns.length === 0
          ? []
          : await this.scanner.scan(workspace, {
              patterns: proposedAssetPatterns,
              onSkippedLink,
              ...(input.signal === undefined ? {} : { signal: input.signal }),
            });
      const proposedFallbackPatterns = basenameFallbackPatterns(
        proposedAssetPatterns,
        exactProposedAssets,
      );
      const fallbackProposedAssets =
        proposedFallbackPatterns.length === 0
          ? []
          : await this.scanner.scan(workspace, {
              patterns: proposedFallbackPatterns,
              onSkippedLink,
              ...(input.signal === undefined ? {} : { signal: input.signal }),
            });
      const proposedAssets = mergeScannedFiles(exactProposedAssets, fallbackProposedAssets);
      const proposedFontPagePatterns = bmFontPagePatterns(proposedAssets);
      const exactProposedFontPages =
        proposedFontPagePatterns.length === 0
          ? []
          : await this.scanner.scan(workspace, {
              patterns: proposedFontPagePatterns,
              ...(input.signal === undefined ? {} : { signal: input.signal }),
            });
      const proposedFontFallbackPatterns = basenameFallbackPatterns(
        proposedFontPagePatterns,
        exactProposedFontPages,
      );
      const fallbackProposedFontPages =
        proposedFontFallbackPatterns.length === 0
          ? []
          : await this.scanner.scan(workspace, {
              patterns: proposedFontFallbackPatterns,
              ...(input.signal === undefined ? {} : { signal: input.signal }),
            });
      const proposedFontPages = mergeScannedFiles(
        exactProposedFontPages,
        fallbackProposedFontPages,
      );
      input.signal?.throwIfAborted();
      dependencyFiles = mergeScannedFiles(baseline.files, proposedAssets, proposedFontPages);
      proposedFiles = mergeScannedFiles(proposedFiles, proposedAssets, proposedFontPages);
      proposedGraph = buildGuiSourceGraph(proposedFiles, this.engine.indexFiles(proposedFiles));
      const proposedCatalog = new GuiAssetCatalog(
        proposedGraph,
        proposedFiles,
        renderBudget,
        'l_english',
        [...proposedLinks].sort(compareCodeUnits),
      );
      const proposedScene = await buildGuiScene(
        proposedGraph,
        proposedFiles,
        input.windowName,
        scenario,
        proposedCatalog,
      );
      const proposedRender = await renderGuiScene(
        proposedScene,
        ['full'],
        input.signal,
        renderBudget,
      );
      const proposedImage = fullImage(proposedRender);
      const proposedValidationGraph = projectGuiGraphForArtifact(
        proposedGraph,
        proposedScene.elements.map(({ sourceId }) => sourceId),
      ).graph;
      const proposedValidation = await validateGuiScene(
        proposedValidationGraph,
        proposedScene,
        proposedFiles,
        [],
        proposedCatalog,
      );
      preflightDiagnostics.push(
        ...proposedValidationGraph.diagnostics,
        ...proposedScene.diagnostics,
        ...proposedValidation.diagnostics,
      );
      const visualPassed =
        proposedValidation.checks.every(({ passed }) => passed) &&
        !preflightDiagnostics.some(
          ({ severity }) => severity === 'error' || severity === 'blocker',
        );
      preflightChecks.push(...proposedValidation.checks, {
        id: 'gui-visual-preflight',
        passed: visualPassed,
        message: visualPassed
          ? 'Proposed GUI renders and validates offline'
          : 'Proposed GUI has blocking offline render or validation findings',
      });

      const baselineScene = await buildGuiScene(
        baseline.graph,
        baseline.files,
        input.windowName,
        scenario,
        new GuiAssetCatalog(baseline.graph, baseline.files, renderBudget),
      );
      let baselinePng: Buffer;
      if (baseline.graph.elements.some(({ name }) => name === input.windowName)) {
        baselinePng = fullImage(
          await renderGuiScene(baselineScene, ['full'], input.signal, renderBudget),
        ).png;
      } else {
        renderBudget.reserve(
          proposedImage.width,
          proposedImage.height,
          'GUI empty comparison baseline',
        );
        assertRenderDimensions(
          proposedImage.width,
          proposedImage.height,
          'GUI empty comparison Sharp raster',
        );
        renderBudget.reserveRasterOperation(
          `gui-empty-baseline:${proposedImage.width}x${proposedImage.height}`,
          'GUI empty comparison rasterization',
        );
        baselinePng = await sharp({
          create: {
            width: proposedImage.width,
            height: proposedImage.height,
            channels: 4,
            background: '#00000000',
          },
        })
          .png({ compressionLevel: 9, adaptiveFiltering: false, palette: false })
          .toBuffer();
        preflightDiagnostics.push({
          code: 'GUI_COMPARISON_BASELINE_EMPTY',
          severity: 'info',
          category: 'rendering',
          message:
            'The proposed window has no renderable baseline; comparison uses an explicit empty canvas.',
        });
      }
      const comparison = await compareGuiImages(
        baselinePng,
        proposedImage.png,
        renderBudget,
        input.signal,
      );
      const slug = safeSlug(input.windowName);
      rewriteEvidenceArtifactName = `${slug}-rewrite-validation.json`;
      const metadata = {
        relativePath: input.relativePath,
        packageFiles: prepared.map(({ relativePath }) => relativePath),
      };
      const writes: ArtifactWrite[] = [
        {
          name: `${slug}-before.png`,
          mimeType: 'image/png',
          content: baselinePng,
          provenance: guiArtifactProvenance(
            baseline.graph,
            'gui-before-render',
            baselineScene,
            [baselineScene],
            metadata,
          ),
        },
        {
          name: `${slug}-proposed.png`,
          mimeType: 'image/png',
          content: proposedImage.png,
          provenance: guiArtifactProvenance(
            proposedGraph,
            'gui-proposed-render',
            proposedScene,
            [proposedScene],
            metadata,
          ),
        },
        {
          name: `${slug}-visual-diff.png`,
          mimeType: 'image/png',
          content: comparison.png,
          provenance: guiArtifactProvenance(
            proposedGraph,
            'gui-visual-diff',
            proposedScene,
            [proposedScene, baselineScene],
            metadata,
          ),
        },
        {
          name: `${slug}-visual-diff.json`,
          mimeType: 'application/json',
          content: comparison.json,
          provenance: guiArtifactProvenance(
            proposedGraph,
            'gui-visual-diff-json',
            proposedScene,
            [proposedScene, baselineScene],
            metadata,
          ),
        },
        {
          name: `${slug}-proposed-fidelity.json`,
          mimeType: 'application/json',
          content: `${canonicalJson({
            offline: true,
            scenario,
            fidelity: proposedScene.fidelity,
            validation: proposedValidation,
          })}\n`,
          provenance: guiArtifactProvenance(
            proposedGraph,
            'gui-proposed-fidelity',
            proposedScene,
            [proposedScene],
            metadata,
          ),
        },
        {
          name: rewriteEvidenceArtifactName,
          mimeType: 'application/json',
          content: `${canonicalJson({
            sourceDiagnostics: proposedSourceDiagnostics,
            graphDiagnostics: proposedGraph.diagnostics,
            sceneDiagnostics: proposedScene.diagnostics,
            validation: proposedValidation,
            transactionDiagnostics: preflightDiagnostics,
            transactionChecks: preflightChecks,
          })}\n`,
          provenance: guiArtifactProvenance(
            proposedGraph,
            'gui-rewrite-validation',
            proposedScene,
            [proposedScene],
            metadata,
          ),
        },
      ];
      const stored = await this.artifacts.withAtomicWrites(
        workspace,
        writes,
        (artifacts) => Promise.resolve([...artifacts]),
        input.signal,
      );
      preflightArtifacts.push(...stored.map(publicArtifactLink));
    }
    const transactionPreflightDiagnostics = boundedGuiTransactionDiagnostics(
      preflightDiagnostics,
      GUI_TRANSACTION_PHASE_DIAGNOSTIC_BUDGET,
      rewriteEvidenceArtifactName,
    );
    const operationId = deterministicId('gui_source_change', {
      relativePath: input.relativePath,
      files: prepared.map(({ relativePath, bytes }) => ({
        relativePath,
        sourceHash: sha256Bytes(bytes),
      })),
      patchCount: input.patches?.length ?? 0,
    });
    return this.transactions.plan({
      workspaceId: input.workspaceId,
      ...(input.principal === undefined ? {} : { principal: input.principal }),
      operationKind: 'gui-source-change',
      operations: [
        {
          id: operationId,
          kind: prepared.length === 1 ? 'replace-gui-source' : 'replace-gui-text-package',
          summary:
            prepared.length === 1
              ? `Plan GUI source ${input.relativePath}`
              : `Plan ${prepared.length}-file GUI text package rooted at ${input.relativePath}`,
          data: {
            relativePath: input.relativePath,
            fileCount: prepared.length,
            files: prepared.map(({ relativePath, kind }) => ({ relativePath, kind })),
          },
        },
      ],
      changes: prepared.map((file) => ({
        relativePath: file.relativePath,
        content: file.bytes,
        operationIds: [operationId],
        mediaType: 'text/plain',
      })),
      readDependencies: readDependenciesFromScannedFiles(dependencyFiles),
      artifacts: preflightArtifacts,
      diagnostics: transactionPreflightDiagnostics,
      validate: (proposed, signal) => {
        const diagnostics: Diagnostic[] = [];
        let present = true;
        let syntaxPassed = true;
        for (const file of prepared) {
          signal?.throwIfAborted();
          const proposedSource = proposed.has(file.relativePath)
            ? proposed.get(file.relativePath)
            : file.bytes;
          if (proposedSource === null || proposedSource === undefined) {
            present = false;
            syntaxPassed = false;
            diagnostics.push({
              code: 'GUI_PROPOSED_SOURCE_MISSING',
              severity: 'blocker',
              category: 'validation',
              message: `Proposed source is missing ${file.relativePath}`,
              operationId,
            });
            continue;
          }
          const document = parseGuiTextPackageFile({ ...file, bytes: proposedSource });
          const blocking = document.diagnostics.filter(
            ({ severity }) => severity === 'error' || severity === 'blocker',
          );
          if (blocking.length > 0) syntaxPassed = false;
          diagnostics.push(...blocking.map((diagnostic) => ({ ...diagnostic, operationId })));
        }
        return Promise.resolve({
          diagnostics: boundedGuiTransactionDiagnostics(
            diagnostics,
            GUI_TRANSACTION_PHASE_DIAGNOSTIC_BUDGET,
            rewriteEvidenceArtifactName,
          ),
          checks: [
            ...preflightChecks,
            {
              id: 'gui-package-files-present',
              passed: present,
              message: 'Every requested GUI text-package file is present.',
            },
            {
              id: 'gui-package-source-syntax',
              passed: syntaxPassed,
              message: 'Every requested GUI text-package file parses safely for its source type.',
            },
          ],
        });
      },
      ...(input.signal === undefined ? {} : { signal: input.signal }),
    });
  }

  public applyPlannedSource(
    workspaceId: string,
    transactionId: string,
    planHash: string,
    principal?: string,
    signal?: AbortSignal,
  ): Promise<TransactionManifest> {
    return this.transactions.apply(workspaceId, transactionId, planHash, {
      ...(principal === undefined ? {} : { principal }),
      ...(signal === undefined ? {} : { signal }),
      postValidate: async (_manifest, validationSignal) => {
        this.engine.invalidate(workspaceId);
        const scanned = await this.scan(workspaceId, principal, validationSignal);
        const passed = !scanned.graph.diagnostics.some(
          ({ severity }) => severity === 'error' || severity === 'blocker',
        );
        return {
          diagnostics: boundedGuiTransactionDiagnostics(
            scanned.graph.diagnostics,
            Math.max(0, TRANSACTION_MAX_DIAGNOSTICS - _manifest.diagnostics.length),
            _manifest.artifacts.find(({ name }) => name.endsWith('-rewrite-validation.json'))?.name,
          ),
          checks: [
            {
              id: 'post-write-gui-graph',
              passed,
              message: passed
                ? 'Applied GUI source graph rebuilt successfully'
                : 'Applied GUI source graph has blocking diagnostics',
            },
          ],
        };
      },
    });
  }
}
