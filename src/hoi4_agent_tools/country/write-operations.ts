import { compareCodeUnits } from '../core/canonical.js';
import { DIFF_CONTEXT_LINES, unifiedTextDiff } from '../core/diff.js';
import type { Diagnostic } from '../core/diagnostics.js';
import type { CoreEngine, ScanSnapshot } from '../core/engine.js';
import { emptyServiceResult, ServiceError, type ServiceResult } from '../core/result.js';
import type { ScannedFile } from '../core/scanner.js';
import { decodeSource } from '../core/source/encoding.js';
import { assignments, parseClausewitz } from '../core/source/index.js';
import {
  autonomousResultArtifacts,
  type TransactionExecutionResult,
} from '../core/transaction-execution.js';
import {
  readDependenciesFromScannedFiles,
  type ProposedFileChange,
  type TransactionManifest,
} from '../core/transactions.js';
import { computeLocalisationPlan } from '../localisation/write-operations.js';
import type { LocalisationPlan } from '../localisation/write-plan.js';
import { documentedNames } from '../reference/documented-commands.js';
import { ReferenceService } from '../reference/service.js';
import {
  countryWriteDataSchema,
  type CountryWriteData,
  type CountryWriteRequest,
} from '../schemas/country-write.js';
import { localisationWriteRequestSchema } from '../schemas/localisation-write.js';
import {
  planCountryFile,
  type CountryEngineInput,
  type CountryFilePlan,
  type CountryTarget,
} from './write-plan.js';

/**
 * `hoi4.country_write` (packet T1): add, update or remove one country in one call. The engine
 * plans each file (tag line, country file, colours entry, history, bookmark); the localisation
 * writer adds the names; everything lands in one journaled transaction. A missing flag, character,
 * order of battle or text is a warning and the write still happens; a tag other files still use
 * blocks a removal, with the list.
 */

export interface CountryWriteOperationContext {
  workspaceId: string;
  principal?: string;
  signal?: AbortSignal;
  progress?(completed: number, total: number, message: string): Promise<void>;
}

const DIFF_BUDGET_BYTES = 9_000;
const MAX_INLINE_PATHS = 16;
const MAX_INLINE_ARTIFACTS = 2;
const MAX_LISTED = 30;
const MAX_REFERENCES = 20;
/** The tag count at which one measured game build overflowed its flag sheet (ADR 0069). */
const TAG_COUNT_WARNING = 439;
const TAG_FILE = /^common\/country_tags\/[^/]+\.txt$/u;
const BOOKMARK_FILE = /^common\/bookmarks\/[^/]+\.txt$/u;
const COLORS_FILE = 'common/countries/colors.txt';

/**
 * A list for a refusal message. A background job keeps only a refusal's code and message, so what
 * the refusal lists must be in the message too: at most 20 entries, then a count.
 */
function listed(entries: readonly string[], total = entries.length): string {
  const shown = entries.slice(0, 20);
  if (shown.length === 0) return 'none';
  const more = total - shown.length;
  return more > 0 ? `${shown.join(', ')} and ${more} more` : shown.join(', ');
}

function fail(code: string, message: string, details?: Record<string, unknown>): never {
  throw new ServiceError(code, message, details);
}

function normalized(path: string): string {
  return path.replaceAll('\\', '/').replace(/^\.\//u, '').toLowerCase();
}

/** A path the tool may create: under `folder`, ending .txt, with no empty or dot segment. */
/** Names Windows reserves for devices, with or without an extension. */
const DEVICE_NAME = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/iu;

/**
 * A file the tool may create, `<folder>/<name>.txt` directly under `folder`: the folder in its
 * canonical lower case, so a differently cased path never makes a second file on a case-sensitive
 * system. A name with a character Windows refuses, a device name or a trailing dot or space is
 * refused.
 */
function newPathUnder(file: string, folder: string, field: string, what: string): string {
  const path = file.replaceAll('\\', '/').replace(/^\.\//u, '');
  const name = path.slice(folder.length + 1);
  if (
    !normalized(path).startsWith(`${folder}/`) ||
    !/^[^/]+\.txt$/iu.test(name) ||
    /[<>:"|?*\p{Cc}]/u.test(name) ||
    DEVICE_NAME.test(name) ||
    /[ .]$/u.test(name.slice(0, -4))
  )
    fail('COUNTRY_WRITE_FILE_INVALID', `${file} is not ${what}`, { field, file });
  return `${folder}/${name}`;
}

/** The longest file stem the tool writes, so the paths stay well inside Windows path limits. */
const MAX_STEM = 80;

/**
 * `slug` of create_world: letters, digits, space, `_` and `-`. Like create_world, it drops every
 * other character, non-ASCII letters included, so a name such as "Åland" makes the file
 * `<TAG> - land.txt`; the localised name keeps every letter.
 */
export function countrySlug(name: string): string {
  return name.replace(/[^A-Za-z0-9 _-]/gu, '').trim() || 'Country';
}

function active(snapshot: ScanSnapshot): ScannedFile[] {
  return snapshot.files.filter(({ shadowedBy }) => shadowedBy === undefined);
}

function modFiles(snapshot: ScanSnapshot): ScannedFile[] {
  return active(snapshot).filter(({ rootKind }) => rootKind === 'mod');
}

/** The active file at a path, from whichever layer wins. */
function activeAt(snapshot: ScanSnapshot, path: string): ScannedFile | undefined {
  return active(snapshot).find(({ relativePath }) => normalized(relativePath) === normalized(path));
}

function modAt(snapshot: ScanSnapshot, path: string): ScannedFile | undefined {
  return modFiles(snapshot).find(
    ({ relativePath }) => normalized(relativePath) === normalized(path),
  );
}

interface TagFile {
  file: ScannedFile;
  dynamic: boolean;
  /** Tag to its value (the country file under common/). */
  tags: Map<string, string>;
}

function tagFiles(snapshot: ScanSnapshot): TagFile[] {
  const out: TagFile[] = [];
  for (const file of active(snapshot)) {
    if (!TAG_FILE.test(normalized(file.relativePath))) continue;
    const root = parseClausewitz(file.bytes, file.displayPath).root;
    const entries = assignments(root);
    const dynamic = entries.some(
      (entry) =>
        entry.key.value === 'dynamic_tags' &&
        entry.value.type === 'scalar' &&
        entry.value.value === 'yes',
    );
    const tags = new Map<string, string>();
    for (const entry of entries)
      if (/^[A-Z0-9]{3}$/u.test(entry.key.value) && entry.value.type === 'scalar')
        tags.set(entry.key.value, entry.value.value);
    out.push({ file, dynamic, tags });
  }
  return out;
}

function cultures(snapshot: ScanSnapshot): string[] {
  const file = activeAt(snapshot, 'common/graphicalculturetype.txt');
  if (file === undefined) return [];
  const text = decodeSource(file.bytes).text.replace(/#[^\r\n]*/gu, ' ');
  return [...new Set(text.split(/\s+/u).filter((word) => /^[A-Za-z0-9_]+$/u.test(word)))].sort(
    compareCodeUnits,
  );
}

function ideologies(snapshot: ScanSnapshot): string[] {
  const names = new Set<string>();
  for (const file of active(snapshot)) {
    if (!/^common\/ideologies\/[^/]+\.txt$/u.test(normalized(file.relativePath))) continue;
    const root = parseClausewitz(file.bytes, file.displayPath).root;
    for (const wrapper of assignments(root, 'ideologies'))
      if (wrapper.value.type === 'block')
        for (const entry of assignments(wrapper.value))
          if (entry.value.type === 'block') names.add(entry.key.value);
  }
  return [...names].sort(compareCodeUnits);
}

function states(snapshot: ScanSnapshot): number[] {
  const ids = new Set<number>();
  for (const record of snapshot.index.findAll('state'))
    if (!record.overridden && /^\d+$/u.test(record.id)) ids.add(Number(record.id));
  return [...ids].sort((a, b) => a - b);
}

/** History files of a tag: the game matches `history/countries/<TAG> - <name>.txt` by its prefix. */
function historyFiles(snapshot: ScanSnapshot, tag: string): ScannedFile[] {
  return active(snapshot).filter(({ relativePath }) => {
    const name = normalized(relativePath);
    if (!name.startsWith('history/countries/') || !name.endsWith('.txt')) return false;
    const base = relativePath.replaceAll('\\', '/').split('/').pop() ?? '';
    return new RegExp(`^${tag}(?:[ ._-]|$)`, 'u').test(base);
  });
}

/** Whether a Clausewitz text names the tag as a token outside comments. */
function tokenLines(text: string, tag: string): number[] {
  const lines: number[] = [];
  const token = new RegExp(`(?<![A-Za-z0-9_])${tag}(?![A-Za-z0-9_])`, 'u');
  text.split(/\r\n|\r|\n/u).forEach((line, index) => {
    let code = '';
    let quoted = false;
    for (const char of line) {
      if (char === '"') quoted = !quoted;
      if (char === '#' && !quoted) break;
      code += char;
    }
    if (token.test(code)) lines.push(index + 1);
  });
  return lines;
}

interface PlannedChange {
  plan: CountryFilePlan;
  /** The mod file the change replaces; absent when it creates the file. */
  before: ScannedFile | undefined;
  /** The file the plan read when it is not the mod's own (a copy of a lower layer's file). */
  read: ScannedFile | undefined;
}

export interface CountryWriteComputed {
  changes: PlannedChange[];
  localisation: LocalisationPlan | undefined;
  data: CountryWriteData;
  diagnostics: Diagnostic[];
}

function warning(code: string, message: string, details: Record<string, unknown>): Diagnostic {
  return { code, severity: 'warning', category: 'reference', message, details };
}

async function reservedNames(
  engine: CoreEngine,
  context: CountryWriteOperationContext,
): Promise<string[] | undefined> {
  const workspace = engine.resolver.get(context.workspaceId, context.principal);
  const names = await documentedNames(
    new ReferenceService({ docsRoot: engine.resolver.config().docsRoot }),
    workspace,
    context.signal,
  );
  if (names === undefined) return undefined;
  return [...new Set([...names.effect, ...names.trigger])]
    .filter((name) => /^[a-z][a-z0-9]{2}$/u.test(name))
    .map((name) => name.toUpperCase())
    .sort(compareCodeUnits);
}

function engineInput(
  input: CountryWriteRequest,
  target: CountryTarget,
  known: CountryEngineInput['known'],
  countryFile?: string,
): CountryEngineInput {
  const { history, bookmark } = input;
  return {
    operation: input.operation,
    target,
    tag: input.tag,
    ...(countryFile === undefined ? {} : { countryFile }),
    ...(input.graphicalCulture === undefined ? {} : { graphicalCulture: input.graphicalCulture }),
    ...(input.color === undefined ? {} : { color: input.color }),
    ...(input.colorUi === undefined ? {} : { colorUi: input.colorUi }),
    ...(history === undefined ? {} : { history }),
    ...(bookmark === undefined
      ? {}
      : {
          bookmark: Object.fromEntries(Object.entries(bookmark).filter(([key]) => key !== 'file')),
        }),
    known,
  };
}

/** The localisation entries the call gives, as `<TAG>`, `<TAG>_ADJ`, `<TAG>_DEF` and per ideology. */
function localisationEntries(input: CountryWriteRequest): Array<{ key: string; text: string }> {
  const entries: Array<{ key: string; text: string }> = [];
  const add = (key: string, text: string | undefined): void => {
    if (text !== undefined) entries.push({ key, text });
  };
  const adding = input.operation === 'add';
  add(input.tag, input.name);
  add(`${input.tag}_ADJ`, input.adjective ?? (adding ? input.name : undefined));
  add(`${input.tag}_DEF`, input.definition ?? (adding ? input.name : undefined));
  for (const variant of input.ideologyNames ?? []) {
    add(`${input.tag}_${variant.ideology}`, variant.name);
    add(`${input.tag}_${variant.ideology}_ADJ`, variant.adjective);
    add(`${input.tag}_${variant.ideology}_DEF`, variant.definition);
  }
  return entries;
}

export async function computeCountryWrite(
  engine: CoreEngine,
  input: CountryWriteRequest,
  context: CountryWriteOperationContext,
  applied: boolean,
): Promise<CountryWriteComputed> {
  const tag = input.tag;
  const flagNames = [
    tag,
    ...new Set([
      ...(input.ideologyNames ?? []).map(({ ideology }) => `${tag}_${ideology}`),
      ...(input.history?.politics === undefined
        ? []
        : [`${tag}_${input.history.politics.rulingParty}`]),
    ]),
  ];
  const patterns = [
    'common/country_tags/*.txt',
    'common/countries/**/*.txt',
    'common/graphicalculturetype.txt',
    'common/ideologies/*.txt',
    'common/bookmarks/*.txt',
    'common/characters/**/*.txt',
    'history/countries/*.txt',
    'history/states/*.txt',
    'history/units/*.txt',
    'localisation/english/**/*.{yml,yaml}',
    'localisation/*.{yml,yaml}',
    ...flagNames.flatMap((name) =>
      ['', 'medium/', 'small/'].map((folder) => `gfx/flags/${folder}${name}.tga`),
    ),
  ];
  const snapshot = await engine.scan(
    context.workspaceId,
    { patterns },
    context.principal,
    context.signal,
  );
  const diagnostics: Diagnostic[] = [];
  const tagSources = tagFiles(snapshot);
  const allTags = [...new Set(tagSources.flatMap(({ tags }) => [...tags.keys()]))].sort(
    compareCodeUnits,
  );
  const reserved = await reservedNames(engine, context);
  if (reserved === undefined && input.operation === 'add')
    diagnostics.push(
      warning(
        'COUNTRY_WRITE_RESERVED_NAMES_UNAVAILABLE',
        'The game documentation is not available, so the tag was not checked against the script names it lists',
        {},
      ),
    );
  const known: CountryEngineInput['known'] = {
    tags: allTags,
    reservedNames: reserved ?? [],
    states: states(snapshot),
    cultures: cultures(snapshot),
    ideologies: ideologies(snapshot),
  };
  for (const [field, list] of [
    ['states', known.states],
    ['cultures', known.cultures],
    ['ideologies', known.ideologies],
  ] as const)
    if (list.length === 0)
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_CHECK_SKIPPED',
          `No ${field} were found in the active sources, so the ${field} the call names were not checked`,
          { field },
        ),
      );

  // The per-ideology names reach only the localisation writer, so their ideologies are checked here.
  for (const { ideology } of input.ideologyNames ?? [])
    if (known.ideologies.length > 0 && !known.ideologies.includes(ideology))
      fail(
        'COUNTRY_WRITE_IDEOLOGY_UNKNOWN',
        `${ideology} is not an ideology of the active common/ideologies files; they define ${listed(known.ideologies)}`,
        { field: 'ideologyNames', ideology, known: known.ideologies },
      );
  const declaring = tagSources.filter(({ tags }) => tags.has(tag));
  const modDeclaring = declaring.filter(({ file }) => file.rootKind === 'mod');
  const changes: PlannedChange[] = [];
  const plan = async (
    target: CountryTarget,
    path: string,
    read: ScannedFile | undefined,
    countryFile?: string,
  ): Promise<void> => {
    const result = await planCountryFile(
      path,
      engineInput(input, target, known, countryFile),
      read?.bytes,
    );
    if (result.action === 'unchanged') return;
    const before = modAt(snapshot, path);
    changes.push({
      plan: result,
      before,
      read: read !== undefined && read !== before ? read : undefined,
    });
  };

  if (input.operation !== 'add') {
    if (modDeclaring.length === 0) {
      if (declaring.length > 0)
        fail(
          'COUNTRY_WRITE_NOT_IN_MOD',
          `${tag} is defined by ${declaring[0]!.file.displayPath}, not by the mod; the tool edits only the mod's countries`,
          { tag, path: declaring[0]!.file.displayPath },
        );
      fail('COUNTRY_WRITE_TAG_NOT_FOUND', `${tag} is not a country tag of the active sources`, {
        tag,
      });
    }
  }

  // The tag line and the country file it points at.
  const stem = input.name === undefined ? undefined : `${tag} - ${countrySlug(input.name)}`;
  if (input.operation === 'add' && stem !== undefined && stem.length > MAX_STEM)
    fail(
      'COUNTRY_WRITE_FILE_INVALID',
      `The file name ${stem}.txt from the country name is longer than ${MAX_STEM} characters; give a shorter name and put the long form in definition`,
      { field: 'name', stem },
    );
  if (input.operation === 'add') {
    const ownTagFiles = tagSources.filter(({ file }) => file.rootKind === 'mod');
    let tagPath: string;
    let tagRead: ScannedFile | undefined;
    if (input.tagFile !== undefined) {
      tagPath = newPathUnder(
        input.tagFile,
        'common/country_tags',
        'tagFile',
        'a .txt file directly under common/country_tags',
      );
      tagRead = modAt(snapshot, tagPath);
      // An existing file is edited under its own spelling.
      if (tagRead !== undefined) tagPath = tagRead.relativePath;
      const lower = activeAt(snapshot, tagPath);
      if (tagRead === undefined && lower !== undefined)
        fail(
          'COUNTRY_WRITE_TAG_FILE_SHADOWS',
          `${tagPath} is a file of ${lower.rootKind === 'game' ? 'the game' : 'a dependency'}; a mod file of the same name would replace every tag it declares. Name another file`,
          { file: tagPath },
        );
    } else {
      const candidates = ownTagFiles.filter(({ dynamic }) => !dynamic);
      if (candidates.length !== 1)
        fail(
          'COUNTRY_WRITE_TAG_FILE_REQUIRED',
          candidates.length === 0
            ? 'The mod has no common/country_tags file; name a new one with tagFile'
            : `${candidates.length} common/country_tags files of the mod declare tags; name one with tagFile: ${listed(
                candidates.map(({ file }) => file.relativePath),
              )}`,
          { files: candidates.map(({ file }) => file.relativePath).slice(0, 20) },
        );
      tagRead = candidates[0]!.file;
      tagPath = tagRead.relativePath;
    }
    // The tag plan goes first: the engine checks the tag and every value of the input there.
    await plan('tags', tagPath, tagRead, `countries/${stem}.txt`);
    const countryPath = `common/countries/${stem}.txt`;
    if (activeAt(snapshot, countryPath) !== undefined)
      fail('COUNTRY_WRITE_FILE_EXISTS', `${countryPath} already exists`, { path: countryPath });
    const existingHistory = historyFiles(snapshot, tag);
    if (existingHistory.length > 0)
      fail(
        'COUNTRY_WRITE_FILE_EXISTS',
        `${existingHistory[0]!.displayPath} already holds the history of ${tag}`,
        { path: existingHistory[0]!.displayPath },
      );
    await plan('country', countryPath, undefined);
  } else {
    const value = modDeclaring[0]!.tags.get(tag)!;
    const path = `common/${value.replaceAll('\\', '/')}`;
    const file = modAt(snapshot, path);
    if (input.operation === 'remove') {
      // Another tag may point at the same country file; deleting the mod's file would break that country.
      const sharing = [
        ...new Set(
          tagSources
            .flatMap(({ tags }) => [...tags])
            .filter(
              ([other, target]) =>
                other !== tag && normalized(`common/${target}`) === normalized(path),
            )
            .map(([other]) => other),
        ),
      ].sort(compareCodeUnits);
      if (file !== undefined && sharing.length > 0)
        fail(
          'COUNTRY_WRITE_COUNTRY_FILE_SHARED',
          `${path} is also the country file of ${listed(sharing)}, so removing ${tag} cannot delete it; point ${tag} at its own file first`,
          { tag, path, tags: sharing },
        );
      for (const declared of modDeclaring)
        await plan('tags', declared.file.relativePath, declared.file);
      if (file !== undefined) await plan('country', file.relativePath, file);
      else
        diagnostics.push(
          warning(
            'COUNTRY_WRITE_COUNTRY_FILE_KEPT',
            `The country file of ${tag}, ${path}, is not a file of the mod, so remove leaves it as it is`,
            { tag, path },
          ),
        );
    } else if (input.graphicalCulture !== undefined || input.color !== undefined) {
      if (file === undefined)
        fail(
          'COUNTRY_WRITE_NOT_IN_MOD',
          `The country file of ${tag}, ${path}, is not a file of the mod`,
          { tag, path },
        );
      await plan('country', path, file);
    }
  }

  // The colours entry: the mod's colors.txt, or a copy of the active one so its entries stay.
  const colorsActive = activeAt(snapshot, COLORS_FILE);
  const colorsMod = modAt(snapshot, COLORS_FILE);
  if (input.operation === 'add' || input.color !== undefined || input.colorUi !== undefined) {
    await plan('colors', colorsMod?.relativePath ?? COLORS_FILE, colorsActive);
    if (colorsMod === undefined && colorsActive !== undefined)
      diagnostics.push({
        code: 'COUNTRY_WRITE_COLORS_COPIED',
        severity: 'info',
        category: 'validation',
        message: `The mod had no ${COLORS_FILE}; it gets a copy of ${colorsActive.displayPath} with the new entry, so the other countries keep their colours`,
        details: { from: colorsActive.displayPath },
      });
  } else if (input.operation === 'remove' && colorsMod !== undefined)
    await plan('colors', colorsMod.relativePath, colorsMod);

  // The history file.
  if (input.operation === 'add') await plan('history', `history/countries/${stem}.txt`, undefined);
  else {
    const own = historyFiles(snapshot, tag).filter(({ rootKind }) => rootKind === 'mod');
    if (input.operation === 'remove')
      for (const file of own) await plan('history', file.relativePath, file);
    else if (input.history !== undefined) {
      if (own.length !== 1)
        fail(
          own.length === 0 ? 'COUNTRY_WRITE_NOT_IN_MOD' : 'COUNTRY_WRITE_LAYOUT_UNSUPPORTED',
          own.length === 0
            ? `The mod has no history/countries file for ${tag}`
            : `${own.length} history files of the mod belong to ${tag}`,
          { tag, files: own.map(({ relativePath }) => relativePath) },
        );
      await plan('history', own[0]!.relativePath, own[0]);
    }
  }

  // The bookmark.
  if (input.bookmark !== undefined && input.operation !== 'remove') {
    const path = newPathUnder(
      input.bookmark.file,
      'common/bookmarks',
      'bookmark.file',
      'a .txt file directly under common/bookmarks',
    );
    const read = activeAt(snapshot, path);
    if (read === undefined && input.bookmark.create === undefined)
      fail(
        'COUNTRY_WRITE_BOOKMARK_NOT_FOUND',
        `${path} does not exist; give bookmark.create to make a new bookmark there`,
        { file: path },
      );
    await plan('bookmark', modAt(snapshot, path)?.relativePath ?? path, read);
  } else if (input.operation === 'remove') {
    for (const file of modFiles(snapshot))
      if (
        BOOKMARK_FILE.test(normalized(file.relativePath)) &&
        tokenLines(decodeSource(file.bytes).text, tag).length > 0
      )
        await plan('bookmark', file.relativePath, file);
  }

  // Localisation, in the same transaction.
  const entries = input.operation === 'remove' ? [] : localisationEntries(input);
  let localisation: LocalisationPlan | undefined;
  if (entries.length > 0) {
    localisation = await computeLocalisationPlan(
      engine,
      localisationWriteRequestSchema.parse({
        mode: 'add',
        entries,
        replace: input.operation === 'update',
      }),
      {
        workspaceId: context.workspaceId,
        ...(context.principal === undefined ? {} : { principal: context.principal }),
        ...(context.signal === undefined ? {} : { signal: context.signal }),
      },
    );
    for (const skipped of localisation.skipped)
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_LOCALISATION_KEPT',
          `${skipped.key} already has text, which add keeps; update replaces it`,
          { key: skipped.key, reason: skipped.reason },
        ),
      );
  }

  // Warnings: what the country refers to and the mod does not have.
  const missing: CountryWriteData['missing'] = {
    flags: [],
    localisation: [],
    characters: [],
    oob: [],
  };
  const localisationKept: string[] = [];
  if (input.operation !== 'remove') {
    const haveFlag = (path: string): boolean => activeAt(snapshot, path) !== undefined;
    for (const name of flagNames)
      for (const folder of ['', 'medium/', 'small/']) {
        const path = `gfx/flags/${folder}${name}.tga`;
        // Per-ideology flags fall back to the plain flag, so only a missing plain flag is certain to show.
        if (!haveFlag(path)) missing.flags.push(path);
      }
    if (missing.flags.length > 0)
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_FLAG_MISSING',
          `${missing.flags.length} flag file(s) of ${tag} are missing; the game shows a blank flag where no plain ${tag} flag exists. Draw them with an image tool; this tool never draws placeholder art`,
          { paths: missing.flags.slice(0, MAX_LISTED) },
        ),
      );
    const given = new Set(entries.map(({ key }) => key));
    const textKeys = [
      ...(input.operation === 'add' ? [tag, `${tag}_ADJ`, `${tag}_DEF`] : []),
      ...(input.bookmark?.history === undefined ? [] : [input.bookmark.history]),
    ];
    for (const key of textKeys)
      if (!given.has(key) && snapshot.index.find('localisation', `l_english:${key}`) === undefined)
        missing.localisation.push(key);
    if (missing.localisation.length > 0)
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_LOCALISATION_MISSING',
          `No English text is defined for ${missing.localisation.join(', ')}; hoi4.localisation_write adds it`,
          { keys: missing.localisation.slice(0, MAX_LISTED) },
        ),
      );
    for (const character of input.history?.recruitCharacters ?? [])
      if (snapshot.index.find('leader', character) === undefined)
        missing.characters.push(character);
    if (missing.characters.length > 0)
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_CHARACTER_UNDEFINED',
          `${missing.characters.join(', ')} ${missing.characters.length === 1 ? 'is' : 'are'} not defined; hoi4.character_write adds characters`,
          { characters: missing.characters },
        ),
      );
    const oob = input.history?.oob;
    if (oob !== undefined && activeAt(snapshot, `history/units/${oob}.txt`) === undefined) {
      missing.oob.push(`history/units/${oob}.txt`);
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_OOB_MISSING',
          `history/units/${oob}.txt does not exist, so the country starts without the units it names`,
          { path: `history/units/${oob}.txt` },
        ),
      );
    }
    if (input.operation === 'add' && allTags.length + 1 > TAG_COUNT_WARNING)
      diagnostics.push(
        warning(
          'COUNTRY_WRITE_TAG_COUNT_HIGH',
          `The active sources will declare ${allTags.length + 1} tags; one measured game build overflowed its flag sheet above ${TAG_COUNT_WARNING}`,
          { tags: allTags.length + 1, threshold: TAG_COUNT_WARNING },
        ),
      );
  } else {
    for (const key of [tag, `${tag}_ADJ`, `${tag}_DEF`])
      if (snapshot.index.find('localisation', `l_english:${key}`) !== undefined)
        localisationKept.push(key);
    await refuseStillReferenced(engine, context, tag, changes);
  }

  const files = summarize(changes, localisation);
  const data = countryWriteDataSchema.parse({
    operation: input.operation,
    tag,
    applied,
    files,
    missing: {
      flags: missing.flags.slice(0, MAX_LISTED),
      localisation: missing.localisation.slice(0, MAX_LISTED),
      characters: missing.characters.slice(0, MAX_LISTED),
      oob: missing.oob,
    },
    localisationKept,
  });
  return { changes, localisation, data, diagnostics };
}

/** Every mod file that still names the tag once the plan is applied blocks the removal. */
async function refuseStillReferenced(
  engine: CoreEngine,
  context: CountryWriteOperationContext,
  tag: string,
  changes: readonly PlannedChange[],
): Promise<void> {
  const snapshot = await engine.scanFiles(
    context.workspaceId,
    { patterns: ['common/**/*.txt', 'history/**/*.txt', 'events/**/*.txt'], rootKinds: ['mod'] },
    context.principal,
    context.signal,
  );
  const planned = new Map(changes.map(({ plan }) => [normalized(plan.path), plan]));
  const references: Array<{ path: string; line: number }> = [];
  let total = 0;
  for (const file of snapshot.files) {
    if (file.shadowedBy !== undefined) continue;
    const change = planned.get(normalized(file.relativePath));
    if (change?.action === 'delete') continue;
    const text = decodeSource(change?.bytes ?? file.bytes).text;
    for (const line of tokenLines(text, tag)) {
      total += 1;
      if (references.length < MAX_REFERENCES) references.push({ path: file.displayPath, line });
    }
  }
  if (total > 0)
    fail(
      'COUNTRY_WRITE_STILL_REFERENCED',
      `${total} line(s) of other mod files still name ${tag}; change or remove them first: ${listed(
        references.map(({ path, line }) => `${path}:${line}`),
        total,
      )}`,
      { tag, total, references },
    );
}

function summarize(
  changes: readonly PlannedChange[],
  localisation: LocalisationPlan | undefined,
): CountryWriteData['files'] {
  const files: Array<{ path: string; action: 'create' | 'modify' | 'delete'; diff: string }> =
    changes.map(({ plan, before }) => ({
      path: plan.path,
      action: plan.action === 'delete' ? 'delete' : before === undefined ? 'create' : 'modify',
      diff: plan.diff,
    }));
  for (const file of localisation?.files ?? []) {
    const before = file.before === null ? '' : decodeSource(file.before).text;
    files.push({
      path: file.path,
      action: file.action === 'create' ? 'create' : 'modify',
      diff: unifiedTextDiff(
        before,
        decodeSource(file.after).text,
        `a/${file.path}`,
        `b/${file.path}`,
        {
          context: DIFF_CONTEXT_LINES,
        },
      ),
    });
  }
  let budget = DIFF_BUDGET_BYTES;
  return files.slice(0, MAX_INLINE_PATHS).map((file) => {
    const fits = file.diff.length <= budget;
    const diff = fits ? file.diff : `${file.diff.slice(0, Math.max(0, budget))}\n`;
    budget = Math.max(0, budget - file.diff.length);
    return { ...file, diff, diffTruncated: !fits };
  });
}

export type CountryWriteOutcome = 'preview' | 'applied' | 'unchanged' | 'blocked';

function resultFor(
  workspaceId: string,
  data: CountryWriteData,
  outcome: CountryWriteOutcome,
): ServiceResult<CountryWriteData> {
  const result = emptyServiceResult(workspaceId, data);
  result.code =
    outcome === 'preview'
      ? 'COUNTRY_WRITE_PREVIEW'
      : outcome === 'applied'
        ? 'COUNTRY_WRITE_APPLIED'
        : outcome === 'unchanged'
          ? 'COUNTRY_WRITE_UNCHANGED'
          : 'COUNTRY_WRITE_BLOCKED';
  result.status = outcome === 'blocked' ? 'blocked' : 'ok';
  result.proposedFiles = data.files.map(({ path }) => path).slice(0, MAX_INLINE_PATHS);
  return result;
}

/** `apply: false`: the diff of every file the call would change, and nothing written. */
export async function previewCountryWrite(
  engine: CoreEngine,
  input: CountryWriteRequest,
  context: CountryWriteOperationContext,
): Promise<ServiceResult<CountryWriteData>> {
  await context.progress?.(0, 2, "Reading the mod's countries");
  const computed = await computeCountryWrite(engine, input, context, false);
  const unchanged = computed.data.files.length === 0;
  const result = resultFor(context.workspaceId, computed.data, unchanged ? 'unchanged' : 'preview');
  result.diagnostics = computed.diagnostics.slice(0, 20);
  await context.progress?.(2, 2, 'Country preview ready');
  return result;
}

export interface CountryWriteRecipe {
  data: CountryWriteData;
  diagnostics: Diagnostic[];
}

/** `apply: true`: the same plans, as one validated transaction for atomic replacement. */
export async function prepareCountryWrite(
  engine: CoreEngine,
  input: CountryWriteRequest,
  context: CountryWriteOperationContext,
): Promise<
  | { readOnlyPreview: ServiceResult<CountryWriteData> }
  | { transaction: TransactionManifest; recipe: CountryWriteRecipe }
> {
  await context.progress?.(0, 3, "Reading the mod's countries");
  const { changes, localisation, data, diagnostics } = await computeCountryWrite(
    engine,
    input,
    context,
    true,
  );
  if (data.files.length === 0) {
    const result = resultFor(context.workspaceId, { ...data, applied: false }, 'unchanged');
    result.diagnostics = diagnostics.slice(0, 20);
    return { readOnlyPreview: result };
  }
  const operationId = `country-${input.operation}`;
  const proposed: ProposedFileChange[] = [
    ...changes.map(({ plan }) => ({
      relativePath: plan.path,
      content: plan.action === 'delete' ? null : plan.bytes,
      operationIds: [operationId],
      mediaType: 'text/plain',
    })),
    ...(localisation?.files ?? []).map((file) => ({
      relativePath: file.path,
      content: file.after,
      operationIds: [operationId],
      mediaType: 'text/plain',
    })),
  ];
  const workspace = engine.resolver.get(context.workspaceId, context.principal);
  const modRoot = workspace.roots.find((root) => root.kind === 'mod');
  const dependencies = readDependenciesFromScannedFiles(
    changes.flatMap(({ before, read }) => [before, read].filter((file) => file !== undefined)),
  );
  for (const consulted of localisation?.consulted ?? [])
    dependencies.push({
      rootKind: 'mod',
      loadOrder: modRoot?.loadOrder ?? 0,
      relativePath: consulted.path,
      sha256: consulted.sha256,
    });
  await context.progress?.(1, 3, 'Preparing the country transaction');
  const transaction = await engine.transactions.plan({
    workspaceId: context.workspaceId,
    ...(context.principal === undefined ? {} : { principal: context.principal }),
    operationKind: 'country-changes',
    operations: [
      {
        id: operationId,
        kind: operationId,
        summary: `${input.operation} ${input.tag}`,
        data: { tag: input.tag },
      },
    ],
    changes: proposed,
    readDependencies: dependencies,
    validate: (bytesByPath, signal) => {
      signal?.throwIfAborted();
      const matches = proposed.every(({ relativePath, content }) => {
        const bytes = bytesByPath.get(relativePath);
        if (content === null) return bytes === null;
        return (
          bytes !== undefined && bytes !== null && Buffer.from(bytes).equals(Buffer.from(content))
        );
      });
      return Promise.resolve({
        diagnostics: matches
          ? []
          : [
              {
                code: 'COUNTRY_WRITE_TRANSACTION_BYTES_MISMATCH',
                severity: 'blocker' as const,
                category: 'validation' as const,
                message: 'Transaction dry-run bytes differ from the planned country files',
              },
            ],
        checks: [
          {
            id: 'country-proposed-bytes-match',
            passed: matches,
            message: matches
              ? 'Transaction bytes exactly match the planned country files'
              : 'Transaction bytes differ from the planned country files',
          },
        ],
      });
    },
    ...(context.signal === undefined ? {} : { signal: context.signal }),
  });
  await context.progress?.(2, 3, 'Country change prepared for journaled application');
  return { transaction, recipe: { data, diagnostics } };
}

export function completeCountryWrite(
  workspaceId: string,
  execution: TransactionExecutionResult,
  recipe: unknown,
): ServiceResult<CountryWriteData> {
  const parsed = recipe as CountryWriteRecipe;
  const data = countryWriteDataSchema.parse({
    ...parsed.data,
    applied: execution.outcome === 'applied',
  });
  const transaction = execution.transaction;
  const result = resultFor(workspaceId, data, execution.outcome);
  result.status = transaction.validation.passed ? 'ok' : 'blocked';
  result.changedFiles = transaction.appliedFiles.slice(0, MAX_INLINE_PATHS);
  const hard = transaction.diagnostics.filter(
    ({ severity }) => severity === 'error' || severity === 'blocker',
  );
  result.diagnostics = [...hard, ...parsed.diagnostics].slice(0, 20);
  result.artifacts = autonomousResultArtifacts(execution).slice(0, MAX_INLINE_ARTIFACTS);
  result.validation = transaction.validation;
  result.blockers = hard.slice(0, 20).map(({ code, message, details }) => ({
    code,
    message,
    ...(details === undefined ? {} : { details }),
  }));
  return result;
}
