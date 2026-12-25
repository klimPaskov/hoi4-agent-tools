/**
 * Takes over a newer `docs/abilities.json` of HOI4 Script Extender:
 *
 *     npm run hse:abilities -- <path to abilities.json> [output]
 *
 * Writes `src/hoi4_agent_tools/reference/hse-abilities.json`, which the server and the engine
 * read: the abilities as they are, the names mods write (with `<placeholders>`), and the scopes
 * of the on_actions. It stops on a line it cannot read, so a new notation is never dropped.
 */
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';

interface Ability {
  what: string;
  script: string;
  trigger: string;
  notes: string;
  state: string;
}
interface Source {
  game: string;
  present: string;
  groups: { group: string; about: string; abilities: Ability[] }[];
}
type FlagScope = 'global' | 'state' | 'country';

/**
 * The scopes behind FROM and FROM.FROM of each moment, read by a person from the notes. ROOT is a
 * country in all of them. A moment that is not listed gets unknown scopes and a warning here.
 */
const SCOPES: Readonly<Record<string, readonly [string | null, string | null]>> = {
  hse_on_province_captured: ['country', 'state'],
  hse_on_battle_started: ['country', 'state'],
  hse_on_battle_won: ['country', 'state'],
  hse_on_battle_lost: ['country', 'state'],
  hse_on_technology_finished: [null, null],
  'hse_on_technology_finished_<technology>': [null, null],
  hse_on_focus_started: [null, null],
  'hse_on_focus_started_<focus>': [null, null],
  hse_on_focus_finished: [null, null],
  'hse_on_focus_finished_<focus>': [null, null],
  hse_on_building_finished: ['state', null],
  'hse_on_building_finished_<building>': ['state', null],
  hse_on_building_destroyed: ['state', null],
  'hse_on_building_destroyed_<building>': ['state', null],
  hse_on_division_destroyed: [null, null],
  hse_on_division_deployed: [null, null],
  hse_on_ship_sunk: ['country', null],
  hse_on_naval_battle_won: ['country', null],
  hse_on_naval_battle_lost: ['country', null],
  hse_on_decision_taken: [null, null],
  'hse_on_decision_taken_<decision>': [null, null],
  hse_on_trade_made: ['country', null],
  hse_on_war_goal_state: ['country', 'state'],
  'hse_on_war_goal_state_<type>': ['country', 'state'],
  hse_on_war_goals_read: ['country', null],
};

/** Abilities that change only what the player sees, so a mod loses nothing without a fallback. */
const COSMETIC = /^(?:Colour the ground|Pulse a |Hide or replace the date|Hide messages)/u;

const root = path.resolve(import.meta.dirname, '..');
const input = process.argv[2];
if (input === undefined) throw new Error('Pass the path of the extender docs/abilities.json');
const source = JSON.parse(await readFile(input, 'utf8')) as Source;

const names: {
  pattern: string;
  type: 'on_action' | 'flag' | 'effect';
  scope: FlagScope | null;
  ability: number;
  anyEnding?: true;
}[] = [];
const abilities: (Ability & { group: string; cosmetic: boolean })[] = [];

/** `_won` replaces the last part of the name before it; `..._finished_<x>` keeps its start. */
function expand(token: string, previous: string | undefined): string {
  if (previous === undefined) throw new Error(`Nothing to expand ${token} from`);
  if (token.startsWith('...')) {
    const tail = token.slice(3);
    const word = /^_[a-z]+/u.exec(tail)?.[0];
    const at = word === undefined ? -1 : previous.lastIndexOf(word);
    if (at < 0) throw new Error(`Cannot expand ${token} from ${previous}`);
    return previous.slice(0, at) + tail;
  }
  return previous.slice(0, previous.lastIndexOf('_')) + token;
}

for (const group of source.groups)
  for (const ability of group.abilities) {
    const index = abilities.length;
    abilities.push({ ...ability, group: group.group, cosmetic: COSMETIC.test(ability.what) });
    const anyEnding = ability.script.includes('your own ending');
    let scope: FlagScope | null = null;
    let previous: string | undefined;
    const found = new Map<string, 'on_action' | 'flag' | 'effect'>();
    const scopes = new Map<string, FlagScope | null>();
    const add = (pattern: string, effect = false) => {
      if (found.has(pattern)) return;
      // A shorthand expanded against the wrong name repeats a part, such as `_glow_glow_`.
      if (/_([a-z0-9]+)_\1(?![a-z0-9])/u.test(pattern))
        throw new Error(`"${ability.what}" reads as ${pattern}, which repeats a part`);
      const type = pattern.startsWith('hse_on_') ? 'on_action' : effect ? 'effect' : 'flag';
      if (type === 'flag' && scope === null) throw new Error(`No set_*_flag before ${pattern}`);
      found.set(pattern, type);
      scopes.set(pattern, type === 'flag' ? scope : null);
    };
    for (const [, token] of ability.script.matchAll(/`([^`]+)`/gu)) {
      const text = token!;
      const verb = /set_(global|state|country)_flag/u.exec(text);
      if (verb !== null) scope = verb[1] as FlagScope;
      const whole = [...text.matchAll(/\bhse_(?:<[^>]+>|[a-z0-9_])+/gu)].map(([name]) => name);
      // `hse_x = yes` without a flag command is an effect, which the mod's own file defines.
      const effect = verb === null && /=\s*yes$/u.test(text);
      for (const name of whole) add((previous = name), effect);
      if (whole.length === 0 && /^(?:\.\.\.|_)/u.test(text) && !(anyEnding && text.startsWith('_')))
        add((previous = expand(text, previous)));
    }
    // A name the script cell leaves to the notes, such as the report after the war goal states.
    for (const [, name] of ability.notes.matchAll(/`(hse_on_(?:<[^>]+>|[a-z0-9_])+)`/gu))
      add(name!);
    // A flag and two on_actions that all end alike show one example, such as
    // `..._play_first`, `..._finished_first` and `..._skipped_first`: the ending is the mod's.
    const ending = /_[a-z0-9]+$/u.exec([...found.keys()][0] ?? '')?.[0];
    const example =
      ending !== undefined &&
      [...found.keys()].every((name) => name.endsWith(ending)) &&
      [...found.values()].filter((type) => type === 'on_action').length >= 2 &&
      [...found.values()].includes('flag');
    for (const [name, type] of found)
      names.push({
        pattern: example ? `${name.slice(0, -ending.length)}_<name>` : name,
        type,
        scope: scopes.get(name) ?? null,
        ability: index,
        ...(anyEnding && type === 'flag' ? { anyEnding: true as const } : {}),
      });
    if (found.size === 0 && !ability.script.includes('hse/insertions/'))
      throw new Error(`No name read from "${ability.what}": ${ability.script}`);
  }

const onActions = Object.fromEntries(
  names
    .filter(({ type }) => type === 'on_action')
    .map(({ pattern }) => {
      const scopes = SCOPES[pattern];
      if (scopes === undefined)
        process.stderr.write(`New on_action ${pattern}: add its scopes to this script\n`);
      return [pattern, scopes === undefined ? null : { from: scopes[0], fromFrom: scopes[1] }];
    }),
);

const output =
  process.argv[3] ?? path.join(root, 'src/hoi4_agent_tools/reference/hse-abilities.json');
await writeFile(
  output,
  `${JSON.stringify(
    {
      source: 'hoopsmc/hoi4-script-extender docs/abilities.json',
      game: source.game,
      present: source.present,
      abilities,
      names,
      onActions,
    },
    null,
    2,
  )}\n`,
);
process.stderr.write(`${abilities.length} abilities, ${names.length} names written to ${output}\n`);
