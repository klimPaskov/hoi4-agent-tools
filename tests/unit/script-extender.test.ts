import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterAll, describe, expect, it } from 'vitest';
import abilities from '../../src/hoi4_agent_tools/reference/hse-abilities.json' with { type: 'json' };
import {
  findHseName,
  hseDocument,
  hseOnActionScopes,
} from '../../src/hoi4_agent_tools/reference/hse.js';
import { listSkills, loadSkill } from '../../src/hoi4_agent_tools/reference/skills.js';
import { skillRequestSchema } from '../../src/hoi4_agent_tools/schemas/skill.js';
import type { ResolvedWorkspace } from '../../src/hoi4_agent_tools/core/workspace.js';

const roots: string[] = [];
afterAll(async () => {
  await Promise.all(roots.map((root) => rm(root, { recursive: true, force: true })));
});

async function mod(files: Record<string, string>): Promise<ResolvedWorkspace> {
  const root = await mkdtemp(path.join(tmpdir(), 'hse-'));
  roots.push(root);
  for (const [name, text] of Object.entries(files)) {
    await mkdir(path.dirname(path.join(root, name)), { recursive: true });
    await writeFile(path.join(root, name), text);
  }
  return { modRoot: root } as ResolvedWorkspace;
}

describe('the script extender list', () => {
  it('reads every name with its placeholders and nothing else', () => {
    for (const name of [
      'hse_on_battle_lost',
      'hse_on_war_goal_state_annex_state',
      'hse_on_war_goals_read',
      'hse_border_closed_375_6521',
      'hse_terrain_375_marsh',
      'hse_messages_hidden_mymod',
    ])
      expect(findHseName(name), name).toBeDefined();
    for (const name of ['hse_on_battle_drawn', 'hse_border_closed_a_b', 'hse_nothing'])
      expect(findHseName(name), name).toBeUndefined();
    expect(findHseName('hse_terrain_375_marsh')?.scope).toBe('global');
    expect(findHseName('hse_terrain_marsh')?.scope).toBe('state');
  });

  it('knows the scopes of every on_action it lists', () => {
    for (const { pattern } of abilities.names.filter(({ type }) => type === 'on_action'))
      expect(hseOnActionScopes(pattern.replace(/<[^>]+>/u, 'x')), pattern).toBeDefined();
  });

  it('writes one section per ability with its stub, limits and proof', () => {
    const text = hseDocument();
    for (const ability of abilities.abilities) {
      expect(text).toContain(`## ${ability.what}`);
      expect(text).toContain(`Script: ${ability.script.split(' [')[0]}`);
      expect(text).toContain(`Limits: ${ability.notes}`);
    }
    expect(text).toContain('set_state_flag = hse_closed');
    expect(text).not.toContain('](#');
    expect(text).toContain('tested without the game');
  });

  it('is a skill of every mod that uses the extender and loads by name anywhere', async () => {
    const plain = await mod({ 'descriptor.mod': 'name="p"\n' });
    const user = await mod({
      'common/scripted_triggers/hse_present.txt':
        'hse_present = { hidden_trigger = { always = no } }\n',
    });
    expect((await listSkills(plain)).skills).toEqual([]);
    expect((await listSkills(user)).skills).toMatchObject([
      { name: 'script-extender', state: 'shipped' },
    ]);
    let offset: number | null = 0;
    let text = '';
    while (offset !== null) {
      const page = await loadSkill(plain, {
        ...skillRequestSchema.parse({ workspaceId: 'current', offset }),
        name: 'script-extender',
      });
      text += page.skill!.text;
      offset = page.skill!.nextOffset;
    }
    expect(text).toBe(hseDocument());
  });
});
