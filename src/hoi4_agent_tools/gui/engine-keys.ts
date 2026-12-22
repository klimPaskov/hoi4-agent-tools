import { compareCodeUnits, hashCanonical } from '../core/canonical.js';
import type { Diagnostic } from '../core/diagnostics.js';
import type { ScannedFile } from '../core/scanner.js';
import { parseClausewitz } from '../core/source/index.js';
import { GUI_POINT_BLOCK_KEYS, guiElementKeyUses, type GuiElementKeyUse } from './source-graph.js';

/**
 * Which keys the game's GUI loader parses on each element type and inside each of its nested
 * blocks (issue 220). The game refuses a key it does not parse there ("Unexpected token: size"
 * for `size` on an `iconType`, `alwaystransparent` on a `containerWindowType`,
 * `quadTextureSprite` inside a `scrollbarType`'s `slider`), refuses `width` and `height` where it
 * reads `x` and `y` ("Malformed token: height"), and loads the element without them, so the
 * window lays out differently in game than the source asks.
 *
 * The allowed keys are evidence, not a guess: the keys the installed game's own `.gui` files
 * write at the same place (element type and enclosing blocks), from the game and DLC roots, plus
 * {@link ACCEPTED_UNUSED_KEYS}, keys the game is known to accept although its own files never
 * write them. A place the game's files never use is not checked. A key the game accepts but never
 * writes itself would be reported wrongly; add it to {@link ACCEPTED_UNUSED_KEYS} with evidence.
 */
export interface GuiEngineKeyInventory {
  /** Content revision of the game `.gui` files the inventory was read from. */
  revision: string;
  fileCount: number;
  /** {@link placeKey} to the lowercase keys written there. */
  keys: ReadonlyMap<string, ReadonlySet<string>>;
  /** The subset of {@link keys} the game's files write as a block (`slider = { ... }`). */
  blockKeys: ReadonlyMap<string, ReadonlySet<string>>;
}

/** Keys the game accepts at a place ({@link placeKey}) although its own files never write them. */
const ACCEPTED_UNUSED_KEYS: Readonly<Record<string, readonly string[]>> = {};

const INVENTORY_CACHE_ENTRIES = 2;
const inventories = new Map<string, GuiEngineKeyInventory>();

/** `icontype` for a key on an iconType, `scrollbartype/slider` inside its slider block. */
export function placeKey(elementType: string, parents: readonly string[]): string {
  return [elementType, ...parents].map((part) => part.toLowerCase()).join('/');
}

/** The inventory of the game's own `.gui` files, cached by their content. */
export function guiEngineKeyInventory(
  gameFiles: readonly ScannedFile[],
): GuiEngineKeyInventory | undefined {
  const files = gameFiles
    .filter(
      ({ rootKind, relativePath, shadowedBy }) =>
        (rootKind === 'game' || rootKind === 'dlc') &&
        shadowedBy === undefined &&
        relativePath.toLowerCase().endsWith('.gui'),
    )
    .sort((left, right) => compareCodeUnits(left.displayPath, right.displayPath));
  if (files.length === 0) return undefined;
  const revision = hashCanonical(files.map(({ displayPath, sha256 }) => [displayPath, sha256]));
  const cached = inventories.get(revision);
  if (cached !== undefined) return cached;
  const keys = new Map<string, Set<string>>();
  const blockKeys = new Map<string, Set<string>>();
  const add = (map: Map<string, Set<string>>, place: string, key: string) => {
    let written = map.get(place);
    if (written === undefined) map.set(place, (written = new Set()));
    written.add(key);
  };
  for (const file of files)
    for (const use of guiElementKeyUses(parseClausewitz(file.bytes, file.displayPath))) {
      if (use.bareWord === true) continue;
      const place = placeKey(use.elementType, use.parents);
      add(keys, place, use.key.toLowerCase());
      if (use.block) add(blockKeys, place, use.key.toLowerCase());
    }
  for (const [place, accepted] of Object.entries(ACCEPTED_UNUSED_KEYS)) {
    const written = keys.get(place);
    if (written !== undefined) for (const key of accepted) written.add(key.toLowerCase());
  }
  const inventory = { revision, fileCount: files.length, keys, blockKeys };
  inventories.set(revision, inventory);
  while (inventories.size > INVENTORY_CACHE_ENTRIES) {
    const oldest = inventories.keys().next().value;
    if (oldest === undefined) break;
    inventories.delete(oldest);
  }
  return inventory;
}

/**
 * The element types that declare a scrollbar, by lowercase name. A text box takes a
 * `scrollbarType`; an `extendedScrollbarType` belongs to a container's `verticalScrollbar` or
 * `horizontalScrollbar`. Later files do not matter here: a name declared as both kinds counts as
 * both, so only a name that no file declares as a `scrollbarType` is reported.
 */
export function guiScrollbarTypes(
  files: readonly ScannedFile[],
): ReadonlyMap<string, ReadonlySet<string>> {
  const types = new Map<string, Set<string>>();
  for (const file of files) {
    if (file.shadowedBy !== undefined || !file.relativePath.toLowerCase().endsWith('.gui'))
      continue;
    for (const [name, elementType] of declaredScrollbars(file))
      types.set(name, (types.get(name) ?? new Set()).add(elementType));
  }
  return types;
}

const SCROLLBAR_FILES_MAX = 4096;
/** The scrollbars each file declares, by its content: most files stay the same between calls. */
const scrollbarsByContent = new Map<string, ReadonlyArray<readonly [string, string]>>();

function declaredScrollbars(file: ScannedFile): ReadonlyArray<readonly [string, string]> {
  const known = scrollbarsByContent.get(file.sha256);
  if (known !== undefined) return known;
  const declared = new Map<string, readonly [string, string]>();
  for (const use of guiElementKeyUses(parseClausewitz(file.bytes, file.displayPath))) {
    const elementType = use.elementType.toLowerCase();
    if (elementType !== 'scrollbartype' && elementType !== 'extendedscrollbartype') continue;
    const name = use.elementName.toLowerCase();
    declared.set(`${elementType}:${name}`, [name, elementType]);
  }
  const scrollbars = [...declared.values()];
  if (scrollbarsByContent.size >= SCROLLBAR_FILES_MAX) scrollbarsByContent.clear();
  scrollbarsByContent.set(file.sha256, scrollbars);
  return scrollbars;
}

/**
 * A value the game cannot use, although it reads the key.
 *
 * - `scrollbartype` of a text box that names an `extendedScrollbarType`, or no scrollbar at all,
 *   crashes the game while it loads (issue 242, two in-game starts on Linux 1.19.4.1 that differ
 *   in these lines only). All 103 uses in the game's own files name a plain `scrollbarType`.
 * - A quoted lower-case `orientation` on a top-level window and a quoted lower-case `format` are
 *   refused at load (issue 249). The game's own files never write either. They do write quoted
 *   upper-case values, bare words, and quoted lower-case orientations on child elements.
 */
function refusedValue(
  use: GuiElementKeyUse,
  scrollbars: ReadonlyMap<string, ReadonlySet<string>> | undefined,
): { code: string; message: string } | undefined {
  if (use.parents.length > 0 || use.value === undefined || use.value === '') return undefined;
  const key = use.key.toLowerCase();
  const elementType = use.elementType.toLowerCase();
  const where = `${use.elementType} ${use.elementName}`;
  if (key === 'scrollbartype' && elementType === 'instanttextboxtype' && scrollbars !== undefined) {
    const declared = scrollbars.get(use.value.toLowerCase());
    if (declared?.has('scrollbartype') === true) return undefined;
    return {
      code: 'GUI_TEXT_SCROLLBAR_CRASHES_GAME',
      message: `${where} has ${use.key} = ${use.value}, which ${declared === undefined ? 'no interface file declares' : 'is an extendedScrollbarType'}. The game crashes while it loads such a text box and writes nothing to error.log. Name a scrollbarType, such as the game's standardtext_slider.`,
    };
  }
  const quotedLower =
    use.quoted === true &&
    use.value === use.value.toLowerCase() &&
    use.value !== use.value.toUpperCase();
  if (!quotedLower) return undefined;
  if (key === 'orientation' && use.topLevel === true && elementType === 'containerwindowtype')
    return {
      code: 'GUI_VALUE_REFUSED_BY_ENGINE',
      message: `${where} writes ${use.key} = "${use.value}". On a top-level window the game refuses a quoted lower-case orientation ("Not a valid orientation: ${use.value}" in error.log) and places the window without it. Write ${use.key} = ${use.value} without quotes.`,
    };
  if (key === 'format' && elementType === 'instanttextboxtype')
    return {
      code: 'GUI_VALUE_REFUSED_BY_ENGINE',
      message: `${where} writes ${use.key} = "${use.value}". The game refuses a quoted lower-case format ("Unknown format token ${use.value}" in error.log). Write ${use.key} = ${use.value} without quotes.`,
    };
  return undefined;
}

interface ElementPosition {
  path: string;
  start: { line: number; column: number };
}

function elementKey(name: string, { path, start }: ElementPosition): string {
  return `${path}\0${name}\0${start.line}:${start.column}`;
}

function written(use: GuiElementKeyUse): string {
  return [...use.parents, use.key].join('.');
}

/**
 * `GUI_KEY_REFUSED_BY_ENGINE` for each key that an element of the mod's own files writes where
 * the game does not parse it, and `GUI_VALUE_MALFORMED` for a coordinate the game does not read
 * in a point block (`width` where it reads `x`, or a bare word). The children of a refused key
 * are not reported again. Only the given elements are checked (by source path, name and
 * location), and only files outside the installed game, which defines the inventory. With the
 * `scrollbars` of every loaded file, values the game cannot use are reported too
 * ({@link refusedValue}).
 */
export function guiEngineKeyDiagnostics(
  files: readonly ScannedFile[],
  elements: readonly { name: string; sourcePath: string; location?: ElementPosition }[],
  inventory: GuiEngineKeyInventory | undefined,
  scrollbars?: ReadonlyMap<string, ReadonlySet<string>>,
): Diagnostic[] {
  if (inventory === undefined) return [];
  const selected = new Set(
    elements.flatMap(({ name, location }) =>
      location === undefined ? [] : [elementKey(name, location)],
    ),
  );
  const sourcePaths = new Set(elements.map(({ sourcePath }) => sourcePath));
  const diagnostics: Diagnostic[] = [];
  for (const file of files) {
    if (
      file.rootKind === 'game' ||
      file.rootKind === 'dlc' ||
      file.shadowedBy !== undefined ||
      !sourcePaths.has(file.displayPath) ||
      !file.relativePath.toLowerCase().endsWith('.gui')
    )
      continue;
    const refused = new Set<string>();
    for (const use of guiElementKeyUses(parseClausewitz(file.bytes, file.displayPath))) {
      const element = elementKey(use.elementName, use.elementLocation);
      if (!selected.has(element)) continue;
      if (
        use.parents.some((_, index) =>
          refused.has(`${element}\0${use.parents.slice(0, index + 1).join('.')}`),
        )
      )
        continue;
      const pointBlock =
        use.parents.length > 0 && GUI_POINT_BLOCK_KEYS.has(use.parents.at(-1)!.toLowerCase());
      const place = placeKey(use.elementType, use.parents);
      const allowed = inventory.keys.get(place);
      const key = use.key.toLowerCase();
      // A block where the game's files only ever write a value: a scrollbarType's
      // `slider = "button name"` written as `slider = { ... }`.
      const blockForValue =
        use.block &&
        allowed?.has(key) === true &&
        inventory.blockKeys.get(place)?.has(key) !== true;
      const unread =
        use.bareWord === true || (allowed !== undefined && !allowed.has(key)) || blockForValue;
      if (!unread) {
        const value = refusedValue(use, scrollbars);
        if (value !== undefined)
          diagnostics.push({
            ...value,
            severity: 'error',
            category: 'syntax',
            location: use.location,
            details: {
              elementType: use.elementType,
              elementName: use.elementName,
              key: written(use),
              value: use.value,
            },
          });
        continue;
      }
      refused.add(`${element}\0${written(use)}`);
      const details = {
        elementType: use.elementType,
        elementName: use.elementName,
        key: written(use),
        evidence: 'installed-game-gui-files',
        gameFileCount: inventory.fileCount,
      };
      const where =
        use.parents.length === 0
          ? `${use.elementType} ${use.elementName}`
          : `${use.parents.join('.')} of ${use.elementType} ${use.elementName}`;
      if (blockForValue) {
        diagnostics.push({
          code: 'GUI_KEY_REFUSED_BY_ENGINE',
          severity: 'error',
          category: 'syntax',
          message: `${where} writes ${use.key} as a block, but every ${use.elementType} in the installed game's interface files writes ${use.key} = <value> there (for a scrollbarType, the name of a guiButtonType child). The game refuses the block's contents and loads the element without them.`,
          location: use.location,
          details: { ...details, expectedValue: 'scalar' },
        });
        continue;
      }
      if (pointBlock) {
        const expected = [...(allowed ?? [])].sort(compareCodeUnits);
        diagnostics.push({
          code: 'GUI_VALUE_MALFORMED',
          severity: 'error',
          category: 'syntax',
          message: `${where} writes ${use.key}${use.bareWord === true ? ' without a value' : ''}, which the game does not read there${expected.length === 0 ? '' : `; the game's own files write ${expected.join(' and ')}`}. The game reports "Malformed token: ${use.key}" and ignores it.`,
          location: use.location,
          details: { ...details, ...(expected.length === 0 ? {} : { expectedKeys: expected }) },
        });
        continue;
      }
      diagnostics.push({
        code: 'GUI_KEY_REFUSED_BY_ENGINE',
        severity: 'error',
        category: 'syntax',
        message: `${where} has ${use.key}, which no ${use.elementType} in the installed game's interface files writes ${use.parents.length === 0 ? 'on the element' : `in ${use.parents.join('.')}`}. The game refuses a key it does not parse there ("Unexpected token: ${use.key}" in error.log) and loads the element without it.`,
        location: use.location,
        details,
      });
    }
  }
  return diagnostics;
}
