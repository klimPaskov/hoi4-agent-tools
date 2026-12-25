import { execFile } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { afterAll, describe, expect, it } from 'vitest';

/** The take-over script on lists that use every notation the extender's list has used. */

const roots: string[] = [];
afterAll(async () => {
  await Promise.all(roots.map((root) => rm(root, { recursive: true, force: true })));
});

const ability = (script: string, notes = '') => ({
  what: `Ability ${script}`,
  script,
  trigger: 'hse_feature_x',
  notes,
  state: 'tested without the game',
});

async function takeOver(...abilities: ReturnType<typeof ability>[]) {
  const root = await mkdtemp(path.join(tmpdir(), 'hse-list-'));
  roots.push(root);
  const input = path.join(root, 'abilities.json');
  const output = path.join(root, 'out.json');
  await writeFile(
    input,
    JSON.stringify({
      game: '1',
      present: 'hse_present',
      groups: [{ group: 'g', about: '', abilities }],
    }),
  );
  await promisify(execFile)(process.execPath, [
    '--import',
    'tsx',
    'scripts/update-hse-abilities.ts',
    input,
    output,
  ]);
  const written = JSON.parse(await readFile(output, 'utf8')) as {
    names: { pattern: string; type: string; scope: string | null }[];
  };
  return written.names.map(({ pattern, type, scope }) => [pattern, type, scope]);
}

describe('taking over a newer list of the extender', () => {
  it('reads effects, placeholders and an example ending', async () => {
    expect(
      await takeOver(
        ability('`hse_raise_<name> = yes` or `hse_sink_<name> = yes`'),
        ability(
          '`set_country_flag = hse_show_play_first` on a country',
          'Listen for `hse_on_show_finished_first` and `hse_on_show_skipped_first`.',
        ),
        ability(
          '`set_country_flag = { flag = hse_keep_<slot> value = 2 }` or `set_global_flag = hse_keep_stop`',
          'Answers `hse_on_keep_<slot>_<number>` or `hse_on_keep_<slot>_empty`.',
        ),
      ),
    ).toEqual([
      ['hse_raise_<name>', 'effect', null],
      ['hse_sink_<name>', 'effect', null],
      ['hse_show_play_<name>', 'flag', 'country'],
      ['hse_on_show_finished_<name>', 'on_action', null],
      ['hse_on_show_skipped_<name>', 'on_action', null],
      ['hse_keep_<slot>', 'flag', 'country'],
      ['hse_keep_stop', 'flag', 'global'],
      ['hse_on_keep_<slot>_<number>', 'on_action', null],
      ['hse_on_keep_<slot>_empty', 'on_action', null],
    ]);
  });

  it('stops on a shorthand that repeats a part', async () => {
    await expect(
      takeOver(ability('`set_state_flag = hse_edge_glow_red` or `_glow_blue`')),
    ).rejects.toThrow(/hse_edge_glow_glow_blue, which repeats a part/u);
  });
});
