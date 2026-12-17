import type { AssignmentNode, BlockNode } from '../core/source/index.js';
import type { PlayerTextFinding } from './player-text.js';

/**
 * Every key the base game's own `common/ideas/` files use inside an idea (read from the files of
 * Hearts of Iron IV 1.20; the engine's `LINT_IDEA_UNKNOWN_KEY` holds the same list). Any other key
 * is a parse error in the game, which then skips the idea.
 */
export const ideaKeys: ReadonlySet<string> = new Set([
  'allowed',
  'picture',
  'modifier',
  'removal_cost',
  'allowed_civil_war',
  'traits',
  'name',
  'research_bonus',
  'ai_will_do',
  'available',
  'equipment_bonus',
  'visible',
  'targeted_modifier',
  'ledger',
  'cancel',
  'cost',
  'do_effect',
  'on_remove',
  'on_add',
  'rule',
  'cancel_if_invalid',
  'allowed_to_remove',
  'level',
  'default',
]);

export interface IdeaKeyFinding extends PlayerTextFinding {
  status: 'error' | 'warning';
}

function blockOf(entry: BlockNode['entries'][number]): BlockNode | undefined {
  return entry.type === 'assignment' && entry.value.type === 'block' ? entry.value : undefined;
}

function assignments(block: BlockNode): AssignmentNode[] {
  return block.entries.filter((entry): entry is AssignmentNode => entry.type === 'assignment');
}

/**
 * The keys of an idea in `ideas = { <category> = { <idea> = { ... } } }` that no base-game idea
 * uses. `hidden` is the known case: it stops the game reading the file ("Unexpected token:
 * hidden"), so it is an error that names the two valid forms; any other key is a warning.
 */
export function ideaKeyFindings(document: { root: BlockNode }): IdeaKeyFinding[] {
  const findings: IdeaKeyFinding[] = [];
  for (const top of assignments(document.root)) {
    if (top.key.value !== 'ideas') continue;
    for (const category of assignments(blockOf(top) ?? ({ entries: [] } as unknown as BlockNode))) {
      const categoryBlock = blockOf(category);
      if (categoryBlock === undefined) continue;
      for (const idea of assignments(categoryBlock)) {
        const body = blockOf(idea);
        if (body === undefined) continue;
        for (const entry of assignments(body)) {
          const key = entry.key.value;
          if (ideaKeys.has(key.toLowerCase())) continue;
          const hidden = key.toLowerCase() === 'hidden';
          findings.push({
            code: 'SCRIPT_IDEA_KEY_UNKNOWN',
            status: hidden ? 'error' : 'warning',
            command: key,
            offset: entry.start,
            end: entry.end,
            message: hidden
              ? `\`hidden\` is not a key of an idea (${idea.key.value}); the game stops reading the file at it ("Unexpected token: hidden") and skips the idea. Write the idea inside \`hidden_ideas = { ... }\` or give it \`ledger = hidden\`.`
              : `\`${key}\` is not a key any base-game idea uses (${idea.key.value}), so the game may refuse the idea.`,
          });
        }
      }
    }
  }
  return findings;
}
