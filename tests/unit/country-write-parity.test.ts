import { describe, expect, it } from 'vitest';
import {
  planCountryFile,
  type CountryEngineInput,
} from '../../src/hoi4_agent_tools/country/write-plan.js';
import { generateWorld } from '../../src/hoi4_agent_tools/map/world.js';
import { plainContext, syntheticRaster, worldSpec } from '../helpers/map-appearance-world.js';

/**
 * The country writer's new files are create_world's (packet T1 ports the generator to the engine,
 * and the create_world port reuses it): the same tag line, country file, colours entry, history file
 * and bookmark, byte for byte, for create_world's own values.
 */

const known: CountryEngineInput['known'] = {
  tags: [],
  reservedNames: [],
  states: [],
  cultures: [],
  ideologies: [],
};
const color = { r: 40, g: 90, b: 160 };

async function created(input: Omit<CountryEngineInput, 'known' | 'operation'>): Promise<string> {
  const plan = await planCountryFile('new.txt', { ...input, operation: 'add', known }, undefined);
  return plan.bytes.toString('utf8');
}

describe.each([false, true])('create_world parity, starting scenario %s', (startingScenario) => {
  const surface = syntheticRaster(256, 256, {
    at: (x, y) => (x > 40 && x < 216 && y > 40 && y < 216 ? 1 : 0),
  });
  const world = generateWorld(
    worldSpec(surface, {
      startingScenario,
      countries: [{ tag: 'AAA', name: 'Alpha Land!', color, ideology: 'democratic' }],
    }),
    plainContext,
  );
  const file = (path: string): string => {
    const found = world.files.find((entry) => entry.relativePath === path);
    expect(found, path).toBeDefined();
    return found!.content.toString('utf8');
  };
  const stem = 'AAA - Alpha Land';

  it('writes the same tag line, country file and colours entry', async () => {
    expect(
      await created({ target: 'tags', tag: 'AAA', countryFile: `countries/${stem}.txt` }),
    ).toBe(file('common/country_tags/zz_world_countries.txt'));
    expect(
      await created({
        target: 'country',
        tag: 'AAA',
        graphicalCulture: { gfx: 'western_european_gfx', twoD: 'western_european_2d' },
        color,
      }),
    ).toBe(file(`common/countries/${stem}.txt`));
    expect(await created({ target: 'colors', tag: 'AAA', color })).toBe(
      file('common/countries/colors.txt'),
    );
  });

  it('writes the same history file', async () => {
    const expected = file(`history/countries/${stem}.txt`);
    const capital = Number(/^capital = (\d+)$/mu.exec(expected)?.[1]);
    const history = await planCountryFile(
      'h.txt',
      {
        operation: 'add',
        target: 'history',
        tag: 'AAA',
        known,
        // The leader line has no tool input; the engine takes it for the create_world port.
        history: {
          capital,
          ...(startingScenario
            ? {
                oob: 'AAA_world',
                ideas: ['limited_conscription', 'civilian_economy', 'export_focus'],
              }
            : {}),
          researchSlots: 3,
          stability: 0.6,
          warSupport: 0.2,
          technology: [
            'infantry_weapons',
            ...(startingScenario ? ['infantry_weapons1', 'basic_train'] : []),
            'tech_support',
            'tech_recon',
          ].map((id) => ({ id, level: 1 })),
          politics: {
            rulingParty: 'democratic',
            lastElection: '1932.1.1',
            electionFrequency: 48,
            electionsAllowed: true,
          },
          popularities: [
            { ideology: 'democratic', value: 70 },
            { ideology: 'communism', value: 10 },
            { ideology: 'fascism', value: 10 },
            { ideology: 'neutrality', value: 10 },
          ],
          ...(startingScenario
            ? {
                leader: {
                  name: 'AAA_WORLD_LEADER',
                  picture: 'gfx/leaders/leader_unknown.dds',
                  ideology: 'liberalism',
                  expire: '1965.1.1',
                },
              }
            : {}),
        } as CountryEngineInput['history'],
      },
      undefined,
    );
    expect(history.bytes.toString('utf8')).toBe(expected);
  });

  it('writes the same bookmark', async () => {
    expect(
      await created({
        target: 'bookmark',
        tag: 'AAA',
        bookmark: {
          name: 'WORLD_BOOKMARK_NAME',
          ideology: 'democratic',
          history: 'AAA_WORLD_DESC',
          create: {
            desc: 'WORLD_BOOKMARK_DESC',
            date: '1936.1.1.12',
            picture: 'GFX_select_date_1936',
            default: true,
            otherHistory: 'WORLD_OTHER_DESC',
          },
        },
      }),
    ).toBe(file('common/bookmarks/world.txt'));
  });
});
