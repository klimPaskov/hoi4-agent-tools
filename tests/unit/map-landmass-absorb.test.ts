import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { sha256Bytes } from '../../src/hoi4_agent_tools/core/canonical.js';
import { ServiceError } from '../../src/hoi4_agent_tools/core/result.js';
import type { ScannedFile } from '../../src/hoi4_agent_tools/core/scanner.js';
import {
  absorbedSeaReferences,
  refuseAbsorbedSeaReferences,
} from '../../src/hoi4_agent_tools/map/landmass.js';

/**
 * `absorbCoveredSeaProvinces`: the engine refuses map-side uses of an absorbed sea province; the
 * adapter refuses script and unit-history uses (fleets, events, scripted helpers). All files here
 * are synthetic.
 */
function scanned(relativePath: string, content: string): ScannedFile {
  const bytes = Buffer.from(content, 'utf8');
  return {
    absolutePath: path.join('C:/fixture', relativePath),
    displayPath: `mod:${relativePath}`,
    relativePath,
    rootKind: 'mod',
    loadOrder: 0,
    size: bytes.length,
    modifiedMs: 0,
    sha256: sha256Bytes(bytes),
    bytes,
  };
}

const fleet = scanned(
  'history/units/AAA_naval.txt',
  'units = {\n\tfleet = {\n\t\tname = "Home Fleet"\n\t\tnaval_base = 900\n\t\ttask_force = {\n\t\t\tname = "First"\n\t\t\tlocation = 901\n\t\t}\n\t}\n}\n',
);
const event = scanned(
  'events/isle.txt',
  'country_event = {\n\tid = isle.1\n\timmediate = {\n\t\tlog = "x"\n\t}\n\toption = {\n\t\tname = isle.1.a\n\t\tlaunch_nuke = { province = 901 }\n\t}\n}\n',
);
const unrelated = scanned(
  'events/other.txt',
  'country_event = { id = other.1 option = { name = other.1.a } }\n',
);

describe('absorbed sea province references', () => {
  it('lists fleet and script references to the absorbed province, with their lines', () => {
    const { references, unparsable } = absorbedSeaReferences([fleet, event, unrelated], [901]);
    expect(unparsable).toEqual([]);
    expect(references.map(({ province, file }) => [province, file])).toEqual(
      expect.arrayContaining([
        [901, 'mod:history/units/AAA_naval.txt'],
        [901, 'mod:events/isle.txt'],
      ]),
    );
    const location = references.find(({ file }) => file === 'mod:history/units/AAA_naval.txt');
    expect(location).toMatchObject({ key: 'location', line: 7 });
    expect(references.every(({ province }) => province === 901)).toBe(true);
  });

  it('refuses the island with every reference listed', () => {
    let error: unknown;
    try {
      refuseAbsorbedSeaReferences([fleet, event, unrelated], [901]);
    } catch (caught) {
      error = caught;
    }
    expect(error).toBeInstanceOf(ServiceError);
    expect((error as ServiceError).code).toBe('MAP_LANDMASS_SEA_REFERENCED');
    expect(((error as ServiceError).details.references as unknown[]).length).toBeGreaterThanOrEqual(
      2,
    );
  });

  it('refuses when a script that does not parse holds the province id, and only then', () => {
    const broken = scanned(
      'events/broken.txt',
      'country_event = { id = broken.1 option = {\n\tsome_list = { 901 }\n',
    );
    expect(() => refuseAbsorbedSeaReferences([broken], [901])).toThrow(/do not parse/u);
    const { unparsable } = absorbedSeaReferences([broken], [901]);
    expect(unparsable).toEqual([
      { province: 901, file: 'mod:events/broken.txt', key: '(unparsable file)', line: 2 },
    ]);
    // A longer number, a decimal or another id is not the province.
    const other = scanned(
      'common/ideas/broken.txt',
      'ideas = { x = { cost = 9011 factor = 901.5 }\n',
    );
    expect(() => refuseAbsorbedSeaReferences([broken], [77])).not.toThrow();
    expect(() => refuseAbsorbedSeaReferences([other], [901])).not.toThrow();
  });

  it('does not count the numbers of an unparsable name list, as the base game ships them (issue 357)', () => {
    // Shaped like the base game's FIN_names_divisions.txt: entries keyed by division number,
    // with a break that stops the parser.
    const names = scanned(
      'common/units/names_divisions/FIN_names_divisions.txt',
      'FIN_INF_01 = {\n\tname = "Divisions"\n\tordered = {\n\t\t47 = { "%d. Divisioona" }\n\t\t48 = { "%d. Divisioona" \n',
    );
    const ships = scanned('common/units/names_ships/AAA.txt', 'AAA = { 47 = { "x" \n');
    const countryNames = scanned('common/names/00_names.txt', 'AAA = { male = { 47 \n');
    for (const file of [names, ships, countryNames]) {
      expect(absorbedSeaReferences([file], [47]).unparsable).toEqual([]);
      expect(() => refuseAbsorbedSeaReferences([file], [47])).not.toThrow();
    }
    // Any other unparsable common/ script still counts.
    const idea = scanned('common/ideas/broken.txt', 'ideas = { x = {\n\tsome_list = { 47 }\n');
    expect(() => refuseAbsorbedSeaReferences([idea], [47])).toThrow(/do not parse/u);
  });

  it('reads every common/ script, not only the map reference folders', () => {
    const helper = scanned(
      'common/scripted_guis/isle.txt',
      'scripted_gui = { isle = { effects = { x = { set_province_controller = 901 } } } }\n',
    );
    const { references } = absorbedSeaReferences([helper], [901]);
    expect(references.map(({ file, key }) => [file, key])).toEqual([
      ['mod:common/scripted_guis/isle.txt', 'set_province_controller'],
    ]);
  });

  it('passes an absorbed province nothing names', () => {
    expect(() => refuseAbsorbedSeaReferences([fleet, event, unrelated], [777])).not.toThrow();
  });
});
