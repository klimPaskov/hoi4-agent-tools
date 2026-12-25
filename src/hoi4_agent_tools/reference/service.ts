import { statSync, existsSync } from 'node:fs';
import { realpath } from 'node:fs/promises';
import path from 'node:path';
import { globFiles } from '../core/file-glob.js';
import { compareCodeUnits, sha256Bytes } from '../core/canonical.js';
import { ServiceError } from '../core/result.js';
import { isWithin, type ResolvedWorkspace } from '../core/workspace.js';
import type { z } from 'zod/v4';
import {
  REFERENCE_HIT_ID_LENGTH,
  REFERENCE_HIT_REVISION_LENGTH,
  type referenceContextRequestSchema,
  type referenceReadRequestSchema,
  type referenceSearchRequestSchema,
  type referenceSourceSchema,
  type referenceSearchDataSchema,
  type referenceReadDataSchema,
  type referenceContextDataSchema,
  type referenceHitSchema,
  type referenceSearchToolDataSchema,
  type referenceContextToolDataSchema,
} from '../schemas/reference.js';
import {
  prepareSource,
  verifySource,
  readBoundedFile,
  type PreparedSource,
} from '../core/scanner.js';
import { decodeSource } from '../core/source/encoding.js';
import { hseDocument, HSE_SKILL_NAME } from './hse.js';
import commandPhrases from './command-phrases.json' with { type: 'json' };
import { activeKnownMistakes } from './known-mistakes.js';
import { readBoundedJsonLines } from './lines.js';
import { commandTexts, readGameText, type GameText } from './game-text.js';
import { RankingIndex, sectionTerms, textTerms, type SectionTerms } from './ranking.js';
import { installedDocsPackWiki } from './docs-pack.js';

type SourceKind = z.infer<typeof referenceSourceSchema>;
type SearchInput = z.infer<typeof referenceSearchRequestSchema>;
type ReadInput = z.infer<typeof referenceReadRequestSchema>;
type ContextInput = z.infer<typeof referenceContextRequestSchema>;
export type ReferenceSearchResult = z.infer<typeof referenceSearchDataSchema>;
export type ReferenceReadResult = z.infer<typeof referenceReadDataSchema>;
export type ReferenceContextResult = z.infer<typeof referenceContextDataSchema>;

const MAX_FILES = 512;
const MAX_FILE_BYTES = 2_000_000;
const MAX_TOTAL_BYTES = 32_000_000;
const MAX_SECTIONS = 20_000;
const MAX_REFERENCE_METADATA_BYTES = 24_000;
const PHRASE_CANDIDATES = 60;
const EXACT_HEADING_SCORE = 1000;
const sourceOrder: Record<SourceKind, number> = { game_doc: 0, wiki: 1, script_doc: 2 };

function referenceText(bytes: Buffer): string {
  if (
    bytes.length >= 2 &&
    ((bytes[0] === 0xff && bytes[1] === 0xfe) || (bytes[0] === 0xfe && bytes[1] === 0xff))
  ) {
    const payload = Buffer.from(bytes.subarray(2));
    if (payload.length % 2 !== 0)
      throw new ServiceError(
        'REFERENCE_ENCODING_INVALID',
        'UTF-16 reference text has an incomplete code unit',
      );
    if (bytes[0] === 0xfe) payload.swap16();
    return payload.toString('utf16le');
  }
  return decodeSource(bytes).text;
}

export interface ReferenceSection {
  id: string;
  revision: string;
  source: SourceKind;
  title: string;
  heading: string;
  path: string;
  startLine: number;
  endLine: number;
  excerpt: string;
  authority: string;
}

interface IndexedSection extends ReferenceSection {
  /** The file under its source's folder, with forward slashes. */
  relativePath: string;
  lines: string[];
  terms: SectionTerms;
}

/** The citation fields of a section, without its indexed text or term statistics. */
export function publicReferenceSection(
  section: ReferenceSection & { relativePath?: unknown; lines?: unknown; terms?: unknown },
): ReferenceSection {
  const { relativePath: _relativePath, lines: _lines, terms: _terms, ...citation } = section;
  return citation;
}

export type ReferenceHit = z.infer<typeof referenceHitSchema>;
export type ReferenceSearchHits = z.infer<typeof referenceSearchToolDataSchema>;
export type ReferenceContextHits = z.infer<typeof referenceContextToolDataSchema>;

/** A section as a search or context hit: short handles, its file under its source's folder. */
function referenceHit(section: IndexedSection): ReferenceHit {
  return {
    id: section.id.slice(0, REFERENCE_HIT_ID_LENGTH),
    revision: section.revision.slice(0, REFERENCE_HIT_REVISION_LENGTH),
    source: section.source,
    heading: section.heading,
    ...(section.title === section.heading ? {} : { title: section.title }),
    path: section.relativePath.slice(0, 1024),
    startLine: section.startLine,
    endLine: section.endLine,
    excerpt: section.excerpt,
  };
}

interface RankedSection {
  section: IndexedSection;
  score: number;
  excerpt: string;
  matchLine: number;
}

interface CachedFile {
  revision: string;
  bytes: number;
  /** Size, modification time and file identity when the revision was hashed. */
  stamp: string;
  sections: IndexedSection[];
}

/** An unchanged stamp lets a repeated query reuse the hashed revision without rereading. */
function fileStamp(metadata: {
  size: number;
  mtimeMs: number;
  ctimeMs: number;
  ino: number;
  dev: number;
}) {
  return `${metadata.size}:${metadata.mtimeMs}:${metadata.ctimeMs}:${metadata.ino}:${metadata.dev}`;
}

interface SourceRoot {
  kind: SourceKind;
  root: string;
  patterns: string[];
  authority: string;
  /** The folder the root must stay inside; the workspace's own folder unless named here. */
  authorityRoot?: string;
}

interface ReferenceInventory {
  sections: IndexedSection[];
  coverage: Record<
    SourceKind,
    { files: number; sections: number; unavailable: boolean; included: boolean }
  >;
  skipped: number;
}

/**
 * The meaning of an installed-documentation command in one line, with the scopes it works in:
 * "COUNTRY: Adds an idea to the country for a number of days". The game's text puts the
 * description inside a code fence below the scope lines and stops it with "Example"; a line that
 * only looks like script is not a meaning, so such an entry keeps the plain excerpt.
 */
function commandSummary(lines: readonly string[]): string | undefined {
  let scopes: string | undefined;
  for (const raw of lines.slice(1)) {
    const line = raw.trim();
    const scope = /^\*\s*Supported Scopes:\s*(.+)$/iu.exec(line);
    if (scope !== null) {
      scopes = scope[1]!.trim();
      continue;
    }
    if (line === '' || line.startsWith('```') || line.startsWith('*')) continue;
    if (/^(?:examples?|usage)\b/iu.test(line) || /[={}]\s*$|^[a-z_][a-z0-9_]*\s*=/u.test(line))
      return undefined;
    const meaning = line.replace(/\s+/gu, ' ').slice(0, 200);
    return scopes === undefined ? meaning : `${scopes}: ${meaning}`;
  }
  return undefined;
}

/**
 * The meaning of a wiki table row: its description cell, without the markup. The wiki tables of
 * effects, triggers and modifiers keep the name, arguments, example and then the description.
 */
function rowSummary(row: string): string | undefined {
  const cells = row.split('|').map((cell) => cell.trim());
  const description = cells[4];
  if (description === undefined || description.length < 8) return undefined;
  return description
    .replace(/<br\s*\/?>/giu, ' ')
    .replace(/[`*]/gu, '')
    .replace(/\s+/gu, ' ')
    .slice(0, 200);
}

/** Up to three non-empty lines from `first`, trimmed to the 300-character excerpt bound. */
function snippet(lines: readonly string[], first = 0): string {
  return lines
    .slice(first, first + 3)
    .map((line) => line.trim())
    .filter(Boolean)
    .join(' ')
    .slice(0, 300);
}

// A Markdown table row whose first cell names a command, trigger, modifier, or on action.
const identifierRow = /^\|\s*`?([A-Za-z_][A-Za-z0-9_@.:]*)`?\s*\|/u;
const tableSeparator = /^\|\s*:?-{3,}/u;

interface Fence {
  character: string;
  length: number;
  info: string;
}

/** A closing fence repeats the opening character at least as often and has no info string. */
function fenceMarker(line: string): Fence | undefined {
  const match = /^\s*(`{3,}|~{3,})(.*)$/u.exec(line);
  if (match === null) return undefined;
  const marker = match[1]!;
  return { character: marker[0]!, length: marker.length, info: match[2]!.trim() };
}

/** Inline code spans and the text between them, so a comment is never matched inside code. */
const inlineCode = /(`+)[\s\S]*?\1/gu;
const inlineComment = /<!--[\s\S]*?-->/gu;

/**
 * Markdown lines with every HTML comment outside code blanked and every line kept, so a
 * section's line numbers still match the file. A reader never sees a comment, and older
 * kit wiki pages carry `<!-- kit:begin ... -->` maintenance markers that would otherwise
 * open search excerpts. A line that starts a comment hides everything up to the line that
 * closes it, as Markdown does; a comment inside a line is cut out of that line only.
 */
export function withoutComments(lines: readonly string[]): string[] {
  const out: string[] = [];
  let fence: Fence | undefined;
  let comment = false;
  for (const line of lines) {
    if (comment) {
      out.push('');
      comment = !line.includes('-->');
      continue;
    }
    const marker = fenceMarker(line);
    if (fence !== undefined || marker !== undefined) {
      if (fence === undefined) fence = marker;
      else if (
        marker?.character === fence.character &&
        marker.length >= fence.length &&
        marker.info === ''
      )
        fence = undefined;
      out.push(line);
      continue;
    }
    if (/^ {0,3}<!--/u.test(line)) {
      out.push('');
      comment = !line.includes('-->', line.indexOf('<!--') + 4);
      continue;
    }
    if (!line.includes('<!--')) {
      out.push(line);
      continue;
    }
    let cleaned = '';
    let cursor = 0;
    for (const code of line.matchAll(inlineCode)) {
      cleaned += line.slice(cursor, code.index).replace(inlineComment, '') + code[0];
      cursor = code.index + code[0].length;
    }
    out.push((cleaned + line.slice(cursor).replace(inlineComment, '')).trimEnd());
  }
  return out;
}

/**
 * Files of the kit's wiki folder that hold no modding text: the license, the attribution
 * list of source pages and the maintenance manifest. The index never serves them, whatever
 * their extension, so a reference answer never spends a reader's context on them.
 */
const WIKI_META_FILES = new Set([
  'license.txt',
  'license.md',
  'sources.json',
  'sources.md',
  'manifest.json',
  'manifest.md',
]);

function isWikiMetaFile(root: SourceRoot, name: string): boolean {
  return root.kind === 'wiki' && WIKI_META_FILES.has(path.basename(name).toLowerCase());
}

function sectionize(
  root: SourceRoot,
  canonicalRoot: string,
  filePath: string,
  content: string,
  revision: string,
): IndexedSection[] {
  const raw = content.replace(/^\uFEFF/u, '').split(/\r?\n/u);
  const lines = /\.md$/iu.test(filePath) ? withoutComments(raw) : raw;
  const relative = path.relative(root.root, filePath).replaceAll('\\', '/');
  const relativePath = path.relative(canonicalRoot, filePath).replaceAll('\\', '/');
  const title = path
    .basename(filePath)
    .replace(/\.(md|log)$/iu, '')
    .replaceAll('_', ' ')
    .replace(/ - Hearts of Iron 4 Wiki$/u, '');
  const headings: Array<{ heading: string; start: number }> = [];
  const rows: Array<{ heading: string; start: number }> = [];
  let fence: Fence | undefined;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index]!;
    const marker = fenceMarker(line);
    if (fence === undefined && marker !== undefined) {
      fence = marker;
      continue;
    }
    if (fence !== undefined) {
      if (
        marker?.character === fence.character &&
        marker.length >= fence.length &&
        marker.info === ''
      )
        fence = undefined;
      continue;
    }
    const row = identifierRow.exec(line);
    if (row !== null && !tableSeparator.test(lines[index + 1] ?? ''))
      rows.push({ heading: row[1]!, start: index });
    const match = /^(#{1,6})\s+(.+?)\s*#*\s*$/u.exec(line);
    if (match)
      headings.push({ heading: match[2]!.replace(/<a\b[^>]*><\/a>/gu, '').trim(), start: index });
    else if (
      root.kind === 'script_doc' &&
      filePath.toLowerCase().endsWith('.log') &&
      /^[A-Za-z_][A-Za-z0-9_.:-]*$/u.test(line.trim()) &&
      !/^\s/u.test(line) &&
      /^\s+\S/u.test(lines[index + 1] ?? '')
    ) {
      headings.push({ heading: line.trim(), start: index });
    }
  }
  if (headings.length === 0 || headings[0]!.start > 0)
    headings.unshift({ heading: title, start: 0 });
  const section = (heading: string, start: number, end: number): IndexedSection => {
    const sectionLines = lines.slice(start, end);
    const id = sha256Bytes(
      Buffer.from(`${root.kind}\0${relative}\0${start + 1}\0${heading}`, 'utf8'),
    );
    return {
      id,
      revision,
      source: root.kind,
      title,
      heading: heading.slice(0, 512),
      path: filePath,
      relativePath,
      startLine: start + 1,
      endLine: end,
      excerpt: snippet(sectionLines),
      authority: root.authority,
      lines: sectionLines,
      terms: sectionTerms(title, heading, sectionLines),
    };
  };
  // Heading sections come first, so a page's opening section still names the page. Table
  // rows follow as one-line sections that cite one exact command or modifier entry.
  return [
    ...headings.map((current, index) =>
      section(current.heading, current.start, headings[index + 1]?.start ?? lines.length),
    ),
    ...rows.map((row) => section(row.heading, row.start, row.start + 1)),
  ];
}

/** A mod that ships the extender's presence stub or changes files through it. */
export function usesExtender(workspace: Pick<ReferenceTarget, 'modRoot'>): boolean {
  return (
    existsSync(path.join(workspace.modRoot, 'common', 'scripted_triggers', 'hse_present.txt')) ||
    isDirectory(path.join(workspace.modRoot, 'hse'))
  );
}

let extender: IndexedSection[] | undefined;

/** The shipped list of the extender, searched and read like a page of documentation. */
function extenderSections(): IndexedSection[] {
  if (extender === undefined) {
    const text = hseDocument();
    const file = path.resolve(`${HSE_SKILL_NAME}.md`);
    extender = sectionize(
      {
        kind: 'script_doc',
        root: path.dirname(file),
        patterns: [],
        authority: 'HOI4 Script Extender abilities, shipped with this server',
      },
      path.dirname(file),
      file,
      text,
      sha256Bytes(Buffer.from(text, 'utf8')),
    );
  }
  return extender;
}

/** The kit's HOI4 wiki folder, and the name it had before the kit renamed it. */
const WIKI_FOLDER = 'hoi4_wiki';
const LEGACY_WIKI_FOLDER = 'paradox_wiki';

/**
 * What the reference tools read from a workspace: its folders, not its write access. A mod
 * workspace is one; so is the documentation alone when no mod is open.
 */
export type ReferenceTarget = Pick<
  ResolvedWorkspace,
  'modRoot' | 'gameRoot' | 'wikiRoot' | 'scriptDocsRoot'
> & { registration: Pick<ResolvedWorkspace['registration'], 'kind'> };

function isDirectory(candidate: string): boolean {
  try {
    return statSync(candidate).isDirectory();
  } catch {
    return false;
  }
}

/** `hoi4_wiki/` when the mod has it, otherwise the older `paradox_wiki/` of a mod the kit has not updated. */
function modWikiRoot(modRoot: string): string | undefined {
  return [WIKI_FOLDER, LEGACY_WIKI_FOLDER]
    .map((folder) => path.join(modRoot, folder))
    .find(isDirectory);
}

/**
 * The wiki a workspace reads: a configured folder, the mod's own copy, or else the docs pack.
 * Without any of them it is the legacy folder name, which is reported unavailable.
 */
function wikiRoot(workspace: ReferenceTarget, docsPackWiki: string | undefined): SourceRoot {
  const own = workspace.wikiRoot ?? modWikiRoot(workspace.modRoot);
  if (own === undefined && docsPackWiki !== undefined)
    return {
      kind: 'wiki',
      root: docsPackWiki,
      patterns: ['**/*.md'],
      authority: 'HOI4 wiki (docs pack)',
      authorityRoot: docsPackWiki,
    };
  return {
    kind: 'wiki',
    root: own ?? path.join(workspace.modRoot, LEGACY_WIKI_FOLDER),
    patterns: ['**/*.md'],
    authority: 'HOI4 wiki (kit)',
  };
}

function sourceRoots(workspace: ReferenceTarget, docsPackWiki?: string): SourceRoot[] {
  const gameRoot =
    workspace.gameRoot ?? (workspace.registration.kind === 'game' ? workspace.modRoot : undefined);
  return [
    ...(gameRoot === undefined
      ? []
      : [
          {
            kind: 'game_doc' as const,
            root: gameRoot,
            patterns: ['documentation/**/*.md', 'common/**/*documentation.md'],
            authority: 'Installed game documentation',
          },
        ]),
    wikiRoot(workspace, docsPackWiki),
    {
      kind: 'script_doc',
      root: workspace.scriptDocsRoot ?? path.join(workspace.modRoot, 'script_docs'),
      patterns: ['**/*.md', '**/*.log'],
      authority: 'User-provided game script documentation',
    },
  ];
}

const surfaceNames: Record<ContextInput['surface'], string[]> = {
  general: ['Data structures', 'Triggers', 'Effects', 'Modifiers', 'Scopes'],
  event: [
    'Event modding',
    'Data structures',
    'Effects',
    'Triggers',
    'Scopes',
    'On actions',
    'Localisation',
  ],
  decision: ['Decision modding', 'Effects', 'Triggers', 'Scopes', 'Localisation'],
  idea: ['Idea modding', 'Modifiers', 'Localisation'],
  focus: ['National focus modding', 'AI focuses', 'Effects', 'Triggers', 'Localisation'],
  technology: ['Technology modding', 'Equipment modding', 'Modifiers', 'Localisation'],
  gui: [
    'Interface modding',
    'Scripted GUI modding',
    'Graphical asset modding',
    'Localisation',
    'Scopes',
  ],
  map: [
    'Map modding',
    'State modding',
    'Strategic region modding',
    'Bookmark modding',
    'Localisation',
  ],
  localisation: ['Localisation', 'Data structures'],
  ai: ['AI modding', 'AI focuses', 'Triggers', 'Scopes'],
};
const gameDocNames: Record<ContextInput['surface'], string[]> = {
  general: ['documentation/script_concept_documentation'],
  event: [
    'documentation/effects_documentation',
    'documentation/triggers_documentation',
    'common/on_actions/_documentation',
  ],
  decision: ['common/decisions/_documentation', 'documentation/effects_documentation'],
  idea: ['documentation/modifiers_documentation'],
  focus: [
    'documentation/effects_documentation',
    'documentation/triggers_documentation',
    'common/focus_inlay_windows/documentation',
  ],
  technology: ['common/units/equipment/_documentation', 'documentation/modifiers_documentation'],
  gui: ['common/scripted_guis/_documentation'],
  map: ['common/map_modes/documentation', 'common/strategic_locations/documentation'],
  localisation: [
    'documentation/loc_formatter_documentation',
    'documentation/loc_objects_documentation',
  ],
  ai: ['common/ai_strategy/_documentation', 'documentation/triggers_documentation'],
};

const commandHeading = /^[a-z][a-z0-9_]*$/u;

/**
 * Plain-word phrasings count this many times a game text word, because they name the
 * command the way a question does rather than the way a tooltip labels it.
 */
const PHRASE_WEIGHT = 2;
let phraseTerms: Map<string, Map<string, number>> | undefined;

/**
 * The terms of `command-phrases.json`: four plain-word phrasings of each documented effect,
 * trigger and modifier, such as "state on the coast" for `is_coastal`, written once from
 * the command's documentation and in-game text (ADR 0078). A command the file does not
 * name, such as one a later game version adds, keeps only its documentation and game text.
 */
function phraseCards(): Map<string, Map<string, number>> {
  if (phraseTerms !== undefined) return phraseTerms;
  phraseTerms = new Map();
  for (const [name, phrases] of Object.entries(commandPhrases as Record<string, string[]>)) {
    const card = new Map<string, number>();
    for (const term of phrases.flatMap((text) => textTerms(text)))
      card.set(term, Math.min((card.get(term) ?? 0) + PHRASE_WEIGHT, 3 * PHRASE_WEIGHT));
    phraseTerms.set(name, card);
  }
  return phraseTerms;
}

/**
 * For each entry about one command, the words the game shows players for it: the installed
 * documentation says "check if state is coastal" and the tooltip "Is coastal"; a modifier
 * entry gains its in-game name, such as "Supply Consumption". Console commands and defines
 * gain nothing.
 */
function commandCards(
  sections: readonly IndexedSection[],
  gameText: GameText,
): Map<SectionTerms, Map<string, number>> {
  const commands = new Set(
    sections
      .filter(({ source, heading }) => source === 'game_doc' && commandHeading.test(heading.trim()))
      .map(({ heading }) => heading.trim()),
  );
  const spoken = new Map<string, Map<string, number>>();
  for (const [name, texts] of commandTexts(commands, gameText)) {
    const card = new Map<string, number>();
    for (const term of texts.flatMap((text) => textTerms(text)))
      card.set(term, Math.min((card.get(term) ?? 0) + 1, 3));
    spoken.set(name, card);
  }
  for (const [name, card] of phraseCards()) {
    if (!commands.has(name)) continue;
    const merged = new Map(spoken.get(name));
    for (const [term, weight] of card) merged.set(term, (merged.get(term) ?? 0) + weight);
    spoken.set(name, merged);
  }
  const cards = new Map<SectionTerms, Map<string, number>>();
  for (const section of sections) {
    if (section.terms.specialty !== undefined || section.terms.navigation) continue;
    const card = spoken.get(section.heading.trim());
    if (card !== undefined) cards.set(section.terms, card);
  }
  return cards;
}

/** A workspace-private, read-only reference index over explicitly known local roots. */
export class ReferenceService {
  readonly #cache = new Map<string, CachedFile>();
  readonly #indexes = new Map<string, RankingIndex>();
  #cacheBytes = 0;
  readonly #docsRoot: string | undefined;

  /** `docsRoot`: where a fetched docs pack lives; without it no pack is read. */
  constructor(options: { docsRoot?: string | undefined } = {}) {
    this.#docsRoot = options.docsRoot;
  }

  /** The wiki folder of the installed docs pack this package version pins, if there is one. */
  async docsPackWiki(): Promise<string | undefined> {
    const wiki = await installedDocsPackWiki(this.#docsRoot);
    if (wiki === undefined) return undefined;
    // The canonical path: a data folder named by its 8.3 short form (a Windows user name can
    // be shortened) must not look like a root that resolves outside itself.
    return realpath(wiki).catch(() => wiki);
  }

  /** Whether a docs pack location is configured, so a missing pack can be named as the fix. */
  get docsPackConfigured(): boolean {
    return this.#docsRoot !== undefined;
  }

  /** Drop the parsed documentation and its ranking indexes; the next search reads them again. */
  clearCaches(): void {
    this.#cache.clear();
    this.#indexes.clear();
    this.#cacheBytes = 0;
  }

  private retain(key: string, value: CachedFile): void {
    this.#cacheBytes -= this.#cache.get(key)?.bytes ?? 0;
    this.#cache.delete(key);
    this.#cache.set(key, value);
    this.#cacheBytes += value.bytes;
    while (this.#cacheBytes > MAX_TOTAL_BYTES || this.#cache.size > 1_024) {
      const oldest = this.#cache.entries().next().value;
      if (oldest === undefined) break;
      this.#cache.delete(oldest[0]);
      this.#cacheBytes -= oldest[1].bytes;
    }
  }

  async inventory(
    workspace: ReferenceTarget,
    signal?: AbortSignal,
    sources?: readonly SourceKind[],
  ): Promise<ReferenceInventory> {
    const sections: IndexedSection[] = [];
    const coverage: ReferenceInventory['coverage'] = {
      game_doc: {
        files: 0,
        sections: 0,
        unavailable: true,
        included: sources === undefined || sources.includes('game_doc'),
      },
      wiki: {
        files: 0,
        sections: 0,
        unavailable: true,
        included: sources === undefined || sources.includes('wiki'),
      },
      script_doc: {
        files: 0,
        sections: 0,
        unavailable: true,
        included: sources === undefined || sources.includes('script_doc'),
      },
    };
    let skipped = 0;
    let bytes = 0;
    for (const root of sourceRoots(workspace, await this.docsPackWiki())) {
      if (sources !== undefined && !sources.includes(root.kind)) continue;
      signal?.throwIfAborted();
      let canonicalRoot: string;
      try {
        canonicalRoot = await realpath(root.root);
      } catch {
        coverage[root.kind].unavailable = true;
        continue;
      }
      const configuredAuthorityRoot =
        root.authorityRoot ??
        (root.kind === 'game_doc'
          ? root.root
          : root.kind === 'wiki'
            ? (workspace.wikiRoot ?? workspace.modRoot)
            : (workspace.scriptDocsRoot ?? workspace.modRoot));
      if (!isWithin(configuredAuthorityRoot, canonicalRoot)) {
        throw new ServiceError(
          'REFERENCE_ROOT_ESCAPE',
          'Reference root resolves outside its configured workspace',
        );
      }
      coverage[root.kind].unavailable = false;
      const names = (
        await globFiles(root.patterns, {
          cwd: canonicalRoot,
          caseSensitive: false,
          ...(signal === undefined ? {} : { signal }),
        })
      ).filter((name) => !isWikiMetaFile(root, name));
      names.sort(compareCodeUnits);
      for (let offset = 0; offset < names.length; offset += 8) {
        signal?.throwIfAborted();
        if (coverage[root.kind].files >= MAX_FILES || sections.length >= MAX_SECTIONS) {
          skipped += names.length - offset;
          break;
        }
        const readRoot = { path: canonicalRoot };
        const prepared = await Promise.allSettled(
          names.slice(offset, offset + 8).map((name) => prepareSource(readRoot, name, signal)),
        );
        const opened = prepared.flatMap((entry) =>
          entry.status === 'fulfilled' ? [entry.value] : [],
        );
        try {
          signal?.throwIfAborted();
          for (const entry of prepared) {
            if (entry.status !== 'rejected') continue;
            if (entry.reason instanceof ServiceError && entry.reason.code === 'SCAN_ROOT_ESCAPE') {
              skipped++;
              continue;
            }
            throw new ServiceError(
              'REFERENCE_SOURCE_CHANGED',
              'Reference path changed while opening it; retry the request',
            );
          }
          const admittedSources: PreparedSource[] = [];
          for (const source of opened) {
            if (
              !source.metadata.isFile() ||
              source.metadata.size > MAX_FILE_BYTES ||
              bytes + source.metadata.size > MAX_TOTAL_BYTES ||
              coverage[root.kind].files >= MAX_FILES
            ) {
              skipped++;
              continue;
            }
            bytes += source.metadata.size;
            coverage[root.kind].files++;
            admittedSources.push(source);
          }
          const keyOf = (source: PreparedSource) =>
            `${root.kind}:${canonicalRoot}:${source.canonicalPath}`;
          const reads = await Promise.allSettled(
            admittedSources.map(async (source) => {
              const known = this.#cache.get(keyOf(source));
              if (known?.stamp === fileStamp(source.metadata)) {
                await verifySource(readRoot, source);
                return known;
              }
              const content = await readBoundedFile(source.handle, source.metadata.size, signal);
              await verifySource(readRoot, source);
              if (content.length !== source.metadata.size)
                throw new ServiceError(
                  'REFERENCE_SOURCE_CHANGED',
                  'Reference changed while it was being read; retry the request',
                );
              return content;
            }),
          );
          signal?.throwIfAborted();
          const failed = reads.find((entry) => entry.status === 'rejected');
          if (failed?.status === 'rejected')
            throw new ServiceError(
              'REFERENCE_SOURCE_CHANGED',
              'Reference changed while it was being read; retry the request',
            );
          for (const [index, read] of reads.entries()) {
            if (read.status !== 'fulfilled') continue;
            const source = admittedSources[index]!;
            const canonical = source.canonicalPath;
            const key = keyOf(source);
            let cached: CachedFile;
            if (Buffer.isBuffer(read.value)) {
              const content = read.value;
              const revision = sha256Bytes(content);
              const previous = this.#cache.get(key);
              cached =
                previous?.revision === revision
                  ? { ...previous, stamp: fileStamp(source.metadata) }
                  : {
                      revision,
                      bytes: content.length,
                      stamp: fileStamp(source.metadata),
                      sections: sectionize(
                        root,
                        canonicalRoot,
                        canonical,
                        referenceText(content),
                        revision,
                      ),
                    };
            } else cached = read.value;
            this.retain(key, cached);
            const admitted = cached.sections.slice(0, MAX_SECTIONS - sections.length);
            if (admitted.length < cached.sections.length) skipped++;
            sections.push(...admitted);
            coverage[root.kind].sections += admitted.length;
          }
        } finally {
          await Promise.all(opened.map(({ handle }) => handle.close()));
        }
      }
    }
    return { sections, coverage, skipped };
  }

  async search(
    workspace: ReferenceTarget,
    input: SearchInput,
    signal?: AbortSignal,
  ): Promise<ReferenceSearchResult> {
    return this.searchAs(workspace, input, signal, (section) => this.publicSection(section));
  }

  /** {@link search} with compact hits, as `hoi4.reference_search` returns them. */
  async searchHits(
    workspace: ReferenceTarget,
    input: SearchInput,
    signal?: AbortSignal,
  ): Promise<ReferenceSearchHits> {
    return this.searchAs(workspace, input, signal, referenceHit);
  }

  private async searchAs<Hit extends object>(
    workspace: ReferenceTarget,
    input: SearchInput,
    signal: AbortSignal | undefined,
    present: (section: IndexedSection) => Hit,
  ) {
    const inventory = await this.inventory(workspace, signal, input.sources);
    // The extender's list joins when the words or the mod are about it, so no other search changes.
    const extender =
      (input.sources === undefined || input.sources.includes('script_doc')) &&
      (/\bhse\b|\bhse_|extender/iu.test(input.query) || usesExtender(workspace));
    const { ranked: matches, describe } = this.rank(
      extender ? [...inventory.sections, ...extenderSections()] : inventory.sections,
      input.query,
      await this.gameText(workspace),
    );
    const results = matches.slice(0, input.limit).map((match) => {
      const { section, score, excerpt, matchLine } = describe(match);
      return { ...present(section), score, excerpt, matchLine };
    });
    const requested = results.length;
    while (
      Buffer.byteLength(JSON.stringify(results), 'utf8') > MAX_REFERENCE_METADATA_BYTES &&
      results.length > 1
    )
      results.pop();
    if (Buffer.byteLength(JSON.stringify(results), 'utf8') > MAX_REFERENCE_METADATA_BYTES)
      throw new ServiceError(
        'REFERENCE_RESPONSE_TOO_LARGE',
        'Reference metadata exceeds the bounded reply',
      );
    return {
      results,
      total: matches.length,
      omitted: matches.length - results.length,
      limitedByBytes: results.length < requested,
      coverage: inventory.coverage,
      skipped: inventory.skipped,
    };
  }

  /** One index per distinct set of section revisions; IDF depends on the whole inventory. */
  private rankingIndex(sections: readonly IndexedSection[], gameText: GameText): RankingIndex {
    const parts: string[] = [`game-text\0${gameText.revision}`];
    let previous: IndexedSection | undefined;
    for (const section of sections) {
      if (previous?.path !== section.path || previous.revision !== section.revision)
        parts.push(`${section.source}\0${section.path}\0${section.revision}`);
      previous = section;
    }
    const key = sha256Bytes(Buffer.from(parts.join('\n'), 'utf8'));
    const cached = this.#indexes.get(key);
    if (cached !== undefined) {
      this.#indexes.delete(key);
      this.#indexes.set(key, cached);
      return cached;
    }
    const index = new RankingIndex(
      sections.map(({ terms }) => terms),
      commandCards(sections, gameText),
    );
    this.#indexes.set(key, index);
    while (this.#indexes.size > 4) {
      const oldest = this.#indexes.keys().next().value;
      if (oldest === undefined) break;
      this.#indexes.delete(oldest);
    }
    return index;
  }

  private rank(sections: readonly IndexedSection[], question: string, gameText: GameText) {
    const index = this.rankingIndex(sections, gameText);
    const plan = index.plan(question);
    const scored: Array<{ section: IndexedSection; score: number }> = [];
    for (const section of sections) {
      const score = index.score(plan, section.terms, section.heading);
      if (score !== undefined) scored.push({ section, score: Math.round(score * 1000) / 1000 });
    }
    // Installed documentation precedes the wiki when both describe a command equally well.
    const order = (left: (typeof scored)[number], right: (typeof scored)[number]) =>
      right.score - left.score ||
      sourceOrder[left.section.source] - sourceOrder[right.section.source] ||
      compareCodeUnits(left.section.path, right.section.path) ||
      left.section.startLine - right.section.startLine;
    scored.sort(order);
    // Phrase adjacency is costlier to measure, so it only reorders the leading candidates.
    const leading = scored.slice(0, PHRASE_CANDIDATES);
    for (const entry of leading)
      entry.score =
        Math.round((entry.score + index.phraseBonus(plan, entry.section.lines)) * 1000) / 1000;
    leading.sort(order);
    scored.splice(0, leading.length, ...leading);
    // An exact table row ranked above the section containing it is the sharper citation.
    const rows = new Map<string, number[]>();
    const ranked = scored.filter(({ section }) => {
      const above = rows.get(section.path) ?? [];
      if (
        section.lines.length > 1 &&
        above.some((line) => line > section.startLine && line < section.endLine + 1)
      )
        return false;
      if (section.lines.length === 1) rows.set(section.path, [...above, section.startLine]);
      return true;
    });
    // The same command documented in several sources says little new after its first
    // citation. Later copies wait behind distinct answers unless they match exactly.
    const named = new Set<string>();
    const distinct: typeof ranked = [];
    const repeated: typeof ranked = [];
    for (const entry of ranked) {
      const key = entry.section.heading.toLowerCase();
      if (named.has(key) && entry.score < EXACT_HEADING_SCORE) repeated.push(entry);
      else distinct.push(entry);
      named.add(key);
    }
    ranked.splice(0, ranked.length, ...distinct, ...repeated);
    return {
      ranked,
      describe: ({ section, score }: { section: IndexedSection; score: number }): RankedSection => {
        const offset = index.bestLine(plan, section.lines);
        return {
          section,
          score,
          excerpt:
            (section.source === 'game_doc' && section.terms.role !== undefined
              ? commandSummary(section.lines)
              : section.source === 'wiki' && section.lines.length === 1
                ? rowSummary(section.lines[0]!)
                : undefined) ?? snippet(section.lines, offset),
          matchLine: section.startLine + offset,
        };
      },
    };
  }

  async read(
    workspace: ReferenceTarget,
    input: ReadInput,
    signal?: AbortSignal,
  ): Promise<ReferenceReadResult> {
    // A hit carries a prefix of the section id; a full id is its own prefix.
    let source = input.source;
    if (source === undefined) {
      for (const cached of this.#cache.values()) {
        const section = cached.sections.find(({ id }) => id.startsWith(input.id));
        if (section !== undefined) {
          source = section.source;
          break;
        }
      }
    }
    const own = extenderSections().filter(({ id }) => id.startsWith(input.id));
    const sections =
      own.length > 0
        ? own
        : (await this.inventory(workspace, signal, source === undefined ? undefined : [source]))
            .sections;
    const matching = sections.filter(({ id }) => id.startsWith(input.id));
    const section = matching[0];
    if (section === undefined)
      throw new ServiceError(
        'REFERENCE_SECTION_UNKNOWN',
        'Reference section is not in this workspace',
      );
    if (matching.some(({ id }) => id !== section.id))
      throw new ServiceError(
        'REFERENCE_SECTION_AMBIGUOUS',
        'More than one section starts with this id; pass the full id',
      );
    if (!section.revision.startsWith(input.revision))
      throw new ServiceError('REFERENCE_REVISION_STALE', 'Reference source changed; search again', {
        currentRevision: section.revision,
      });
    const startLine = input.startLine ?? section.startLine;
    const selected = readBoundedJsonLines(
      section.lines,
      section.startLine,
      startLine,
      input.startColumn ?? 1,
      input.maxLines,
      8_000,
      8_192,
    );
    return {
      ...this.publicSection(section),
      sectionStartLine: section.startLine,
      sectionEndLine: section.endLine,
      startLine,
      startColumn: input.startColumn ?? 1,
      ...selected,
    };
  }

  async context(
    workspace: ReferenceTarget,
    input: ContextInput,
    signal?: AbortSignal,
  ): Promise<ReferenceContextResult> {
    return this.contextAs(workspace, input, signal, (section) => this.publicSection(section));
  }

  /** {@link context} with compact hits, as `hoi4.reference_context` returns them. */
  async contextHits(
    workspace: ReferenceTarget,
    input: ContextInput,
    signal?: AbortSignal,
  ): Promise<ReferenceContextHits> {
    return this.contextAs(workspace, input, signal, referenceHit);
  }

  private async contextAs<Hit extends object>(
    workspace: ReferenceTarget,
    input: ContextInput,
    signal: AbortSignal | undefined,
    present: (section: IndexedSection) => Hit,
  ) {
    const inventory = await this.inventory(workspace, signal);
    const wanted = surfaceNames[input.surface];
    const ranking =
      input.question === undefined
        ? undefined
        : this.rank(inventory.sections, input.question, await this.gameText(workspace));
    const ranked = ranking?.ranked ?? [];
    const required: Array<{ name: string; section: IndexedSection }> = [];
    const missing: string[] = [];
    const includeRequired = (name: string, section: IndexedSection | undefined) => {
      if (section === undefined) {
        missing.push(name);
        return;
      }
      const matching = ranked.find(
        (entry) => entry.section.path === section.path && entry.section.source === section.source,
      );
      required.push({ name, section: matching?.section ?? section });
    };
    for (const name of [...new Set(wanted)]) {
      const section = inventory.sections.find(
        (entry) => entry.source === 'wiki' && entry.title.toLowerCase() === name.toLowerCase(),
      );
      includeRequired(name, section);
    }
    for (const name of gameDocNames[input.surface]) {
      const section = inventory.sections.find(
        (entry) =>
          entry.source === 'game_doc' &&
          entry.path.replaceAll('\\', '/').toLowerCase().endsWith(`${name}.md`),
      );
      includeRequired(name, section);
    }
    const questionOrder = new Map(ranked.map(({ section }, index) => [section.id, index]));
    const byQuestion = (left: (typeof required)[number], right: (typeof required)[number]) =>
      (questionOrder.get(left.section.id) ?? Number.MAX_SAFE_INTEGER) -
      (questionOrder.get(right.section.id) ?? Number.MAX_SAFE_INTEGER);
    const game = required.filter(({ section }) => section.source === 'game_doc').sort(byQuestion);
    const wiki = required.filter(({ section }) => section.source === 'wiki').sort(byQuestion);
    const seen = new Set<string>();
    const prioritized = [
      ...[...game.slice(0, 1), ...wiki.slice(0, 1), ...game.slice(1), ...wiki.slice(1)].map(
        ({ section }) => section,
      ),
      ...ranked.slice(0, 5).map(({ section }) => section),
    ].filter((section) => {
      if (seen.has(section.id)) return false;
      seen.add(section.id);
      return true;
    });
    const selected = prioritized.slice(0, input.limit);
    const requestedCount = selected.length;
    while (
      Buffer.byteLength(JSON.stringify(selected.map((section) => present(section))), 'utf8') >
        MAX_REFERENCE_METADATA_BYTES &&
      selected.length > 1
    )
      selected.pop();
    if (
      Buffer.byteLength(JSON.stringify(selected.map((section) => present(section))), 'utf8') >
      MAX_REFERENCE_METADATA_BYTES
    )
      throw new ServiceError(
        'REFERENCE_RESPONSE_TOO_LARGE',
        'Reference metadata exceeds the bounded reply',
      );
    return {
      surface: input.surface,
      sections: selected.map((section) => {
        const match = ranked.find((entry) => entry.section.id === section.id);
        if (match === undefined || ranking === undefined) return present(section);
        const { excerpt, matchLine } = ranking.describe(match);
        return { ...present(section), excerpt, matchLine };
      }),
      omitted: Math.max(0, prioritized.length - selected.length),
      limitedByBytes: selected.length < requestedCount,
      omittedSources: required
        .filter(
          ({ section }) =>
            !selected.some(
              (entry) => entry.path === section.path && entry.source === section.source,
            ),
        )
        .map(({ name }) => name),
      missing,
      coverage: inventory.coverage,
      skipped: inventory.skipped,
      knownMistakes: activeKnownMistakes(input.surface).map(({ id, title, fix }) => ({
        id,
        title,
        fix,
      })),
    };
  }

  private async gameText(workspace: ReferenceTarget): Promise<GameText> {
    const gameRoot =
      workspace.gameRoot ??
      (workspace.registration.kind === 'game' ? workspace.modRoot : undefined);
    return readGameText(gameRoot);
  }

  private publicSection(section: IndexedSection): ReferenceSection {
    return publicReferenceSection(section);
  }
}
