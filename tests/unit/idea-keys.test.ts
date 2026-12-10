import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { parseClausewitz } from '../../src/hoi4_agent_tools/core/source/index.js';
import { ideaKeyFindings } from '../../src/hoi4_agent_tools/reference/idea-keys.js';
import { scriptRoots } from '../../src/hoi4_agent_tools/reference/script-validation.js';

function findings(source: string) {
  return ideaKeyFindings(parseClausewitz(Buffer.from(source), 'ideas.txt'));
}

const hiddenIdea = `ideas = {
	country = {
		ATL_sea_blood = {
			picture = generic_navy_bonus
			hidden = yes
			allowed = { original_tag = ATL }
			removal_cost = -1
			modifier = { convoy_escort_efficiency = 0.1 }
		}
	}
}
`;

describe('idea keys (#373)', () => {
  it('reports hidden inside an idea as an error that names both valid forms', () => {
    const found = findings(hiddenIdea);
    expect(found).toHaveLength(1);
    expect(found[0]).toMatchObject({
      code: 'SCRIPT_IDEA_KEY_UNKNOWN',
      status: 'error',
      command: 'hidden',
    });
    expect(found[0]!.message).toContain('hidden_ideas');
    expect(found[0]!.message).toContain('ledger = hidden');
  });

  it('accepts the two valid forms', () => {
    expect(
      findings(`ideas = {
	hidden_ideas = { ATL_h = { modifier = { political_power_gain = 0.1 } } }
	country = { ATL_l = { picture = x ledger = hidden removal_cost = -1 } }
}
`),
    ).toEqual([]);
  });

  it('warns on another unknown key and ignores category settings', () => {
    const found = findings(`ideas = { country = { law = yes ATL_x = { colour = red } } }\n`);
    expect(found.map(({ status, command }) => [status, command])).toEqual([['warning', 'colour']]);
  });

  it('routes common/ideas files to the ideas family', () => {
    const document = parseClausewitz(Buffer.from(hiddenIdea), 'x.txt');
    expect(scriptRoots('common/ideas/ATL_ideas.txt', document).family).toBe('ideas');
  });

  const game = process.env.HOI4_GAME_ROOT;
  it.skipIf(game === undefined || !existsSync(path.join(game, 'common/ideas')))(
    'finds nothing in the base game ideas',
    () => {
      const folder = path.join(game!, 'common/ideas');
      for (const name of readdirSync(folder).filter((file) => file.endsWith('.txt')))
        expect(findings(readFileSync(path.join(folder, name), 'utf8')), name).toEqual([]);
    },
  );
});
