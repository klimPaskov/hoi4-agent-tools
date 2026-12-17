import type { GuiFontDefinition, GuiFontFileGroup, GuiFontLanguageOverride } from './types.js';

/**
 * Font definitions as one language sees them. Game 1.20.3 defines every interface font as a
 * `truetypefont` entry: a size, line height, baseline and colours, `language_override` blocks,
 * and the name of a `fontfiles` set of `gfx/fonts/*.font` whose groups list font files per
 * language. Game 1.20.2 and older use `bitmapfont` entries with `.fnt` files; both forms stay
 * supported.
 *
 * The Rust focus preview reads the same files with its own reader
 * (`engine/crates/preview/src/font_def.rs`). Both pass the shared cases in
 * `engine/fixtures/fonts/catalog-cases.json`; {@link normalizedFont} is the shape they compare.
 *
 * Keys of game 1.20.3 that this reader does not carry, on purpose. The window renderer draws SVG
 * text with fontkit, which has no outline, shadow, gradient or opacity, so `effects` (and the
 * `outline`, `shadow`, `gradient` and `opacity` keys inside it), `embolden`, `linear_advances`,
 * `supersample`, `hinting` and `color_pages` change nothing in its output. Only the Rust preview
 * draws them (`opacity` and `linear_advances` are read in `font_def.rs`; `supersample`, `hinting`
 * and `color_pages` are not: the rasterizer is analytic and unhinted, so advances stay fractional
 * where the game rounds them (about 2.5% narrower text), and page colours are unmeasured). `core_chinese.gfx` and `core_korean.gfx` are gone
 * in 1.20.3: Chinese and Korean fonts come from `language_override` and the `.font` groups.
 */

function hasLanguage(languages: readonly string[], language: string): boolean {
  const wanted = language.toLocaleLowerCase('en-US');
  return languages.some((candidate) => candidate.toLocaleLowerCase('en-US') === wanted);
}

/**
 * The files of the first group that names the language, else of the `l_english` group, else of
 * the first group.
 */
export function fontFilesForLanguage(
  groups: readonly GuiFontFileGroup[],
  language: string,
): string[] {
  const group =
    groups.find(({ languages }) => hasLanguage(languages, language)) ??
    groups.find(({ languages }) => hasLanguage(languages, 'l_english')) ??
    groups[0];
  return group === undefined ? [] : [...group.files];
}

/**
 * A `truetypefont` definition for one language: the files of its set's group for that language
 * and every `language_override` that names the language applied in order. Other definitions are
 * returned unchanged.
 */
export function trueTypeForLanguage(
  definition: GuiFontDefinition,
  language: string,
): GuiFontDefinition {
  if (definition.kind !== 'truetypefont') return definition;
  let resolved: GuiFontDefinition = {
    ...definition,
    assetPaths: fontFilesForLanguage(definition.fontFileGroups ?? [], language),
  };
  for (const override of definition.languageOverrides ?? []) {
    if (!hasLanguage(override.languages, language)) continue;
    resolved = applyOverride(resolved, override);
  }
  return resolved;
}

function applyOverride(
  definition: GuiFontDefinition,
  override: GuiFontLanguageOverride,
): GuiFontDefinition {
  return {
    ...definition,
    ...(override.size === undefined ? {} : { size: override.size }),
    ...(override.lineHeight === undefined ? {} : { lineHeight: override.lineHeight }),
    ...(override.baseline === undefined ? {} : { baseline: override.baseline }),
    ...(override.antialias === undefined ? {} : { antialias: override.antialias }),
    ...(override.colour === undefined ? {} : { colour: override.colour }),
    ...(override.borderColour === undefined ? {} : { borderColour: override.borderColour }),
  };
}

/** The shared, renderer-independent shape of a resolved font (see the module comment). */
export interface NormalizedFont {
  kind: 'bitmapfont' | 'truetypefont';
  files: string[];
  fontfiles?: string;
  size?: number;
  lineHeight?: number;
  baseline?: number;
  colour?: string;
  borderColour?: string;
  textColours: Record<string, string>;
  antialias: boolean;
}

function normalizePath(value: string): string {
  return value
    .replaceAll('\\', '/')
    .split('/')
    .filter((part) => part.length > 0)
    .join('/');
}

/** `definition` (already resolved for a language) with the workspace's global colour codes. */
export function normalizedFont(
  definition: GuiFontDefinition,
  globalTextColours: Readonly<Record<string, string>>,
): NormalizedFont | undefined {
  if (definition.kind !== 'bitmapfont' && definition.kind !== 'truetypefont') return undefined;
  const textColours = Object.fromEntries(
    Object.entries({ ...globalTextColours, ...definition.textColours }).sort(([a], [b]) =>
      a < b ? -1 : a > b ? 1 : 0,
    ),
  );
  return {
    kind: definition.kind,
    files: definition.assetPaths.map(normalizePath),
    ...(definition.fontFiles === undefined ? {} : { fontfiles: definition.fontFiles }),
    ...(definition.size === undefined ? {} : { size: definition.size }),
    ...(definition.lineHeight === undefined ? {} : { lineHeight: definition.lineHeight }),
    ...(definition.baseline === undefined ? {} : { baseline: definition.baseline }),
    ...(definition.colour === undefined ? {} : { colour: definition.colour }),
    ...(definition.borderColour === undefined ? {} : { borderColour: definition.borderColour }),
    textColours,
    antialias: definition.antialias ?? true,
  };
}
