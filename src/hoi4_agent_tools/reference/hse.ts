import catalogueFile from './hse-abilities.json' with { type: 'json' };

/**
 * HOI4 Script Extender, from the list the server ships (`npm run hse:abilities` takes a newer
 * one over). The engine judges whole mods with the same file (`engine/crates/engine/src/hse.rs`);
 * this side names single commands and flags and writes the text that answers "what can it do".
 */

interface Ability {
  what: string;
  script: string;
  trigger: string;
  notes: string;
  state: string;
  group: string;
  cosmetic: boolean;
}
interface HseName {
  pattern: string;
  type: string;
  scope: string | null;
  ability: number;
  anyEnding?: boolean;
}

const abilities: readonly Ability[] = catalogueFile.abilities;
const names: readonly HseName[] = catalogueFile.names;
const onActions: Readonly<Record<string, { from: string | null; fromFrom: string | null } | null>> =
  catalogueFile.onActions;

/** The name under which `hoi4.skill` serves the list, and the file name search hits show. */
export const HSE_SKILL_NAME = 'script-extender';

const placeholders: Readonly<Record<string, string>> = {
  a: '\\d+',
  b: '\\d+',
  province: '\\d+',
  category: '[A-Za-z].*',
};
const patterns = names.map((name) => ({
  name,
  expression: new RegExp(
    `^${name.pattern.replace(/<([^>]+)>/gu, (_, key: string) => placeholders[key] ?? '.+')}${name.anyEnding === true ? '(?:_.+)?' : ''}$`,
    'u',
  ),
}));

export function findHseName(name: string): HseName | undefined {
  return (
    names.find((candidate) => candidate.pattern === name) ??
    patterns.find(({ expression }) => expression.test(name))?.name
  );
}

export function isHseTrigger(name: string): boolean {
  return name === catalogueFile.present || abilities.some(({ trigger }) => trigger === name);
}

export const hseTriggers: readonly string[] = [
  ...new Set([catalogueFile.present, ...abilities.map(({ trigger }) => trigger)]),
];

export const hseFlagNames: readonly string[] = names
  .filter(({ type, pattern }) => type === 'flag' && !pattern.includes('<'))
  .map(({ pattern }) => pattern);

/** The scopes of an on_action the extender runs; ROOT is a country in all of them. */
export function hseOnActionScopes(name: string) {
  const found = findHseName(name);
  return found?.type === 'on_action' ? (onActions[found.pattern] ?? undefined) : undefined;
}

function stubText(trigger: string): string {
  return `${trigger} = {\n\thidden_trigger = { always = no }\n}`;
}

function example(ability: Ability, index: number): string {
  const own = names.filter((name) => name.ability === index);
  if (ability.trigger === '') return '';
  const action = own.find(({ type }) => type === 'on_action');
  if (action !== undefined && !own.some(({ type }) => type === 'flag'))
    return `In a common/on_actions file of the mod:\n\n\`\`\`\non_actions = {\n\t${action.pattern} = {\n\t\teffect = { }\n\t}\n}\n\`\`\`\n\nFallback: the block idles without the extender. A periodic on_action can stand in, inside \`if = { limit = { NOT = { ${ability.trigger} = yes } } }\`.`;
  const effect = own.find(({ type }) => type === 'effect');
  if (effect !== undefined)
    return `\`\`\`\nif = {\n\tlimit = { ${ability.trigger} = yes }\n\t${effect.pattern} = yes\n}\nelse = {\n\t# what happens without the extender\n}\n\`\`\``;
  const flag = own.find(({ type }) => type === 'flag');
  if (flag === undefined)
    return `Fallback: without the extender the game's own file stays as it is.`;
  const value = /value = (\d+)/u.exec(ability.script)?.[1];
  const set = `set_${flag.scope}_flag = ${value === undefined ? flag.pattern : `{ flag = ${flag.pattern} value = ${value} }`}`;
  return `\`\`\`\nif = {\n\tlimit = { ${ability.trigger} = yes }\n\t${set}\n}\nelse = {\n\t# what happens without the extender\n}\n\`\`\``;
}

/** A link into the extender's own page leads nowhere here, so it names that page. */
function linkless(text: string): string {
  return text.replace(/\[([^\]]+)\]\(#[^)]*\)/gu, "$1 in the extender's docs/ABILITIES.md");
}

let document: string | undefined;

/** The whole list as one Markdown page: an overview, then one section per ability. */
export function hseDocument(): string {
  document ??= [
    '# HOI4 Script Extender: what can the extender do',
    '',
    `For game ${catalogueFile.game}. A mod uses it with ordinary script: on_actions named \`hse_on_*\`, flags that begin with \`hse_\`, and the triggers \`${catalogueFile.present}\` and \`hse_feature_*\`.`,
    'Ship each trigger you ask as `common/scripted_triggers/<trigger>.txt`, unchanged. It answers no, the extender answers yes:',
    '',
    '```',
    stubText(catalogueFile.present),
    '```',
    '',
    '"Seen in the game" means an earlier run exercised it; "tested without the game" means offline tests only. Use an unpacked mod. Most flags take effect after a game hour. In multiplayer every player needs the same version of the extender and the same mods; this is new and not tested yet, and in 0.1.0 the effects pause in shared games.',
    '',
    ...abilities.map(
      (ability) =>
        `- ${ability.what}: ${linkless(ability.script)} (${ability.trigger}, ${ability.state})`,
    ),
    '',
    ...abilities.flatMap((ability, index) => [
      `## ${ability.what}`,
      '',
      `Script: ${linkless(ability.script)}`,
      `Stub trigger: \`${ability.trigger}\` in \`common/scripted_triggers/${ability.trigger}.txt\``,
      `Limits: ${linkless(ability.notes)}`,
      `Proof: ${ability.state}`,
      '',
      example(ability, index),
      '',
    ]),
  ].join('\n');
  return document;
}
