import type { ScannedFile } from '../core/scanner.js';
import {
  assignments,
  parseClausewitz,
  type SourceBlockNode,
  type SourceEntry,
} from '../core/source/index.js';

/**
 * Slots the engine fills from the selected country. Nothing in the .gui file or in a scripted
 * GUI declares these bindings, so they are listed by window and element name.
 */
export interface CountrySlots {
  flags: readonly string[];
  portraits: readonly string[];
  ideologyIcons: readonly string[];
}

const COUNTRY_SLOTS: Readonly<Record<string, CountrySlots>> = {
  countrydiplomacyview: {
    flags: ['diplo_country_flag'],
    portraits: ['leader_portrait'],
    ideologyIcons: ['ideology_icon'],
  },
  countrypoliticsview: { flags: [], portraits: ['leader'], ideologyIcons: [] },
};

export function countrySlots(windowName: string): CountrySlots | undefined {
  return COUNTRY_SLOTS[windowName];
}

export function ideologyIconSpriteName(ideology: string): string {
  return `GFX_ideology_${ideology}_group`;
}

function blockValue(block: SourceBlockNode, key: string): SourceBlockNode | undefined {
  const value = assignments(block, key)[0]?.value;
  return value?.type === 'block' ? value : undefined;
}

function scalarValue(block: SourceBlockNode, key: string): string | undefined {
  const value = assignments(block, key)[0]?.value;
  return value?.type === 'scalar' ? value.value : undefined;
}

function dateKey(value: string): number | undefined {
  const match = /^(\d{1,4})\.(\d{1,2})\.(\d{1,2})$/u.exec(value);
  return match === null ? undefined : +match[1]! * 10_000 + +match[2]! * 100 + +match[3]!;
}

interface Recruits {
  characters: string[];
  pictures: string[];
}

function collectRecruits(entries: readonly SourceEntry[], cutoff: number, found: Recruits): void {
  for (const entry of entries) {
    if (entry.type !== 'assignment') continue;
    const key = entry.key.value;
    if (entry.value.type === 'scalar') {
      if (key === 'recruit_character') found.characters.push(entry.value.value);
      continue;
    }
    if (entry.value.type !== 'block') continue;
    const dated = dateKey(key);
    if (dated !== undefined && dated > cutoff) continue;
    if (key === 'create_country_leader') {
      const picture = scalarValue(entry.value, 'picture');
      if (picture !== undefined) found.pictures.push(picture);
    } else if (dated !== undefined || key === 'if' || key === 'else' || key === 'else_if') {
      collectRecruits(entry.value.entries, cutoff, found);
    }
  }
}

function documents(files: readonly ScannedFile[], prefix: string): SourceBlockNode['entries'][] {
  return files
    .filter(
      (file) =>
        file.shadowedBy === undefined && file.relativePath.replaceAll('\\', '/').startsWith(prefix),
    )
    .map((file) => parseClausewitz(file.bytes, file.displayPath).root.entries);
}

/** Ideology types of one ideology group, as `common/ideologies` declares them. */
function ideologyTypes(files: readonly ScannedFile[], group: string): Set<string> {
  const types = new Set<string>([group]);
  for (const entries of documents(files, 'common/ideologies/'))
    for (const entry of entries) {
      if (entry.type !== 'assignment' || entry.value.type !== 'block') continue;
      const declared = blockValue(entry.value, group);
      const list = declared === undefined ? undefined : blockValue(declared, 'types');
      for (const type of list?.entries ?? [])
        if (type.type === 'assignment') types.add(type.key.value);
    }
  return types;
}

/**
 * The portrait of the country's starting leader, as a sprite name or a texture path: the first
 * recruited character who can lead with the ruling ideology, else the first who can lead at all,
 * else the picture of a `create_country_leader` block in history.
 */
export function countryLeaderPortrait(
  tag: string,
  ideology: string | undefined,
  files: readonly ScannedFile[],
  cutoff: number,
): string | undefined {
  const history = new RegExp(`^history/countries/${tag}(?:\\s*-[^/]*)?\\.txt$`, 'iu');
  const recruits: Recruits = { characters: [], pictures: [] };
  for (const file of files)
    if (file.shadowedBy === undefined && history.test(file.relativePath.replaceAll('\\', '/')))
      collectRecruits(parseClausewitz(file.bytes, file.displayPath).root.entries, cutoff, recruits);
  const characters = new Map<string, SourceBlockNode>();
  for (const entries of documents(files, 'common/characters/'))
    for (const entry of entries) {
      if (entry.type !== 'assignment' || entry.value.type !== 'block') continue;
      if (entry.key.value !== 'characters') continue;
      for (const character of entry.value.entries)
        if (character.type === 'assignment' && character.value.type === 'block')
          characters.set(character.key.value, character.value);
    }
  const ruling = ideology === undefined ? new Set<string>() : ideologyTypes(files, ideology);
  const leaders = recruits.characters.flatMap((id) => {
    const character = characters.get(id);
    const role = character === undefined ? undefined : blockValue(character, 'country_leader');
    const portraits = character === undefined ? undefined : blockValue(character, 'portraits');
    if (role === undefined || portraits === undefined) return [];
    for (const kind of ['civilian', 'army', 'navy']) {
      const set = blockValue(portraits, kind);
      const portrait =
        set === undefined ? undefined : (scalarValue(set, 'large') ?? scalarValue(set, 'small'));
      if (portrait !== undefined)
        return [{ portrait, ideology: scalarValue(role, 'ideology') ?? '' }];
    }
    return [];
  });
  const chosen = leaders.find((leader) => ruling.has(leader.ideology)) ?? leaders[0];
  if (chosen !== undefined) return chosen.portrait;
  const picture = recruits.pictures[0];
  if (picture === undefined) return undefined;
  return picture.includes('/') || picture.startsWith('GFX_')
    ? picture
    : `gfx/leaders/${tag}/${picture}`;
}

/** Files that name the leader and the ideology groups of the scenario countries. */
export function countrySlotSourcePatterns(tags: readonly string[]): string[] {
  if (tags.length === 0) return [];
  return [
    'common/characters/*.txt',
    'common/ideologies/*.txt',
    'history/countries/*.txt',
    ...tags.map((tag) => `gfx/leaders/${tag}/*.{dds,png,tga}`),
  ];
}
