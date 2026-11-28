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

  it('refuses when a script that could name the province does not parse', () => {
    const broken = scanned('events/broken.txt', 'country_event = { id = broken.1 option = {\n');
    expect(() => refuseAbsorbedSeaReferences([broken], [901])).toThrow(/do not parse/u);
  });

  it('passes an absorbed province nothing names', () => {
    expect(() => refuseAbsorbedSeaReferences([fleet, event, unrelated], [777])).not.toThrow();
  });
});
