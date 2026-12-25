import type { ScannedFile } from '../core/scanner.js';
import { assignments, parseClausewitz, type SourceBlockNode } from '../core/source/index.js';

/**
 * Focus names that call scripted localisation (`[my_focus_name]`). A static view has no game
 * state, so a call takes its fallback: the first `text` block without a trigger.
 */
export interface ScriptedTitle {
  text: string;
  /** Calls replaced by their fallback text. */
  chosen: string[];
  /** Calls left as written: undefined, or without a fallback that has localisation. */
  unresolved: string[];
}

const CALL = /\[([A-Za-z0-9_.?@:^-]+)\]/gu;
const MAX_CALL_DEPTH = 4;

function scalarValue(block: SourceBlockNode, key: string): string | undefined {
  const value = assignments(block, key)[0]?.value;
  return value?.type === 'scalar' ? value.value : undefined;
}

/** The fallback localisation key of each `defined_text`, or undefined when it has none. */
export function scriptedTextFallbacks(
  files: readonly ScannedFile[],
): Map<string, string | undefined> {
  const fallbacks = new Map<string, string | undefined>();
  const sources = files
    .filter(
      (file) =>
        file.shadowedBy === undefined &&
        file.relativePath.replaceAll('\\', '/').startsWith('common/scripted_localisation/'),
    )
    .sort((left, right) => left.loadOrder - right.loadOrder);
  for (const file of sources)
    for (const definition of assignments(
      parseClausewitz(file.bytes, file.displayPath).root,
      'defined_text',
    )) {
      if (definition.value.type !== 'block') continue;
      const name = scalarValue(definition.value, 'name');
      if (name === undefined) continue;
      const choice = assignments(definition.value, 'text')
        .flatMap(({ value }) => (value.type === 'block' ? [value] : []))
        .find((block) => assignments(block, 'trigger').length === 0);
      fallbacks.set(
        name,
        choice === undefined
          ? undefined
          : (scalarValue(choice, 'localization_key') ?? scalarValue(choice, 'localisation_key')),
      );
    }
  return fallbacks;
}

export function resolveScriptedTitle(
  title: string,
  fallbacks: ReadonlyMap<string, string | undefined>,
  localised: (key: string) => string | undefined,
): ScriptedTitle {
  const chosen = new Set<string>();
  const unresolved = new Set<string>();
  const resolve = (text: string, depth: number): string =>
    text.replace(CALL, (whole, token: string) => {
      const name = token.slice(token.lastIndexOf('.') + 1);
      const key = fallbacks.get(name);
      const value = key === undefined || depth >= MAX_CALL_DEPTH ? undefined : localised(key);
      if (value === undefined) {
        unresolved.add(name);
        return whole;
      }
      chosen.add(name);
      return resolve(value, depth + 1);
    });
  return { text: resolve(title, 0), chosen: [...chosen], unresolved: [...unresolved] };
}
