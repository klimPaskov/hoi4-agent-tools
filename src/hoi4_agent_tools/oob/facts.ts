import type { ScanSnapshot } from '../core/engine.js';
import type { ScannedFile } from '../core/scanner.js';
import { assignments, firstScalar, parseClausewitz, type BlockNode } from '../core/source/index.js';
import type { OobWriteRequest } from '../schemas/oob-write.js';

/**
 * What the mod and the game define for the ids an oob write names (packet T2): the adapter reads
 * the index and the sources, the engine judges. Only the ids the input mentions are looked up, so
 * the facts stay small however large the game is. A set that is absent is not checked.
 */

/** The patterns a write needs: units, equipment, map, states, name groups, defines and the oob files. */
export const OOB_SCAN_PATTERNS = [
  'common/units/*.txt',
  'common/units/equipment/*.txt',
  'common/units/names_divisions/**/*.txt',
  'common/defines/*.lua',
  'map/definition.csv',
  'history/states/*.txt',
  'history/units/*.txt',
  'history/countries/*.txt',
];

export interface OobFacts {
  subUnits: Record<string, { combatWidth?: number; support: boolean }>;
  equipment: string[];
  airEquipment: string[];
  provinces: Record<string, { kind: string; coastal: boolean }>;
  states: string[];
  templates?: string[];
  divisionNamesGroups: string[];
  templateUsers: string[];
  gridRegiments: { x: number; y: number };
  gridSupport: { x: number; y: number };
}

/** The files the game would load: the highest of each path, as the scan marks the shadowed ones. */
export function activeFiles(snapshot: ScanSnapshot, matches: (relative: string) => boolean) {
  return snapshot.files.filter(
    ({ shadowedBy, relativePath }) => shadowedBy === undefined && matches(normalized(relativePath)),
  );
}

export function normalized(path: string): string {
  return path.replaceAll('\\', '/').replace(/^\.\//u, '').toLowerCase();
}

function parsed(file: ScannedFile): BlockNode {
  return parseClausewitz(file.bytes, file.displayPath).root;
}

function scalarOf(block: BlockNode, key: string): string | undefined {
  return firstScalar(block, key)?.value;
}

/** Every id the input mentions, by kind. */
export function mentioned(input: OobWriteRequest): {
  subUnits: Set<string>;
  equipment: Set<string>;
  airEquipment: Set<string>;
  provinces: Set<number>;
  states: Set<string>;
} {
  const subUnits = new Set<string>();
  const equipment = new Set<string>();
  const airEquipment = new Set<string>();
  const provinces = new Set<number>();
  const states = new Set<string>();
  for (const slot of [...(input.template?.regiments ?? []), ...(input.template?.support ?? [])])
    subUnits.add(slot.unit);
  const division = input.division;
  if (division !== undefined) {
    provinces.add(division.location);
    for (const entry of division.forceEquipmentVariants ?? []) equipment.add(entry.equipment);
  }
  const fleet = input.fleet;
  if (fleet !== undefined) {
    provinces.add(fleet.navalBase);
    for (const force of fleet.taskForces ?? []) {
      provinces.add(force.location);
      for (const ship of force.ships ?? []) {
        subUnits.add(ship.definition);
        for (const entry of ship.equipment ?? []) equipment.add(entry.equipment);
      }
    }
  }
  const wings = input.airWings;
  if (wings !== undefined) {
    if (/^[0-9]+$/u.test(wings.location)) states.add(wings.location);
    for (const entry of wings.equipment) airEquipment.add(entry.equipment);
  }
  return { subUnits, equipment, airEquipment, provinces, states };
}

function subUnitFacts(snapshot: ScanSnapshot, wanted: ReadonlySet<string>): OobFacts['subUnits'] {
  const found: OobFacts['subUnits'] = {};
  if (wanted.size === 0) return found;
  for (const file of activeFiles(snapshot, (relative) =>
    /^common\/units\/[^/]+\.txt$/u.test(relative),
  )) {
    for (const holder of assignments(parsed(file), 'sub_units')) {
      if (holder.value.type !== 'block') continue;
      for (const unit of assignments(holder.value)) {
        if (unit.value.type !== 'block' || !wanted.has(unit.key.value)) continue;
        const width = Number(scalarOf(unit.value, 'combat_width'));
        found[unit.key.value] = {
          support: scalarOf(unit.value, 'group') === 'support',
          ...(Number.isFinite(width) ? { combatWidth: width } : {}),
        };
      }
    }
  }
  return found;
}

interface EquipmentDefinition {
  archetype?: string;
  parent?: string;
  air: boolean;
}

function equipmentDefinitions(snapshot: ScanSnapshot): Map<string, EquipmentDefinition> {
  const definitions = new Map<string, EquipmentDefinition>();
  for (const file of activeFiles(snapshot, (relative) =>
    /^common\/units\/equipment\/[^/]+\.txt$/u.test(relative),
  )) {
    for (const holder of assignments(parsed(file), 'equipments')) {
      if (holder.value.type !== 'block') continue;
      for (const item of assignments(holder.value)) {
        if (item.value.type !== 'block') continue;
        const archetype = scalarOf(item.value, 'archetype');
        const parent = scalarOf(item.value, 'parent');
        definitions.set(item.key.value, {
          air: firstScalar(item.value, 'air_range') !== undefined,
          ...(archetype === undefined ? {} : { archetype }),
          ...(parent === undefined ? {} : { parent }),
        });
      }
    }
  }
  return definitions;
}

/** An equipment is an air equipment when it, its archetype or its parent has an air range. */
function isAir(definitions: Map<string, EquipmentDefinition>, id: string, depth = 0): boolean {
  const definition = definitions.get(id);
  if (definition === undefined || depth > 8) return false;
  if (definition.air) return true;
  return [definition.archetype, definition.parent].some(
    (next) => next !== undefined && next !== id && isAir(definitions, next, depth + 1),
  );
}

function provinceFacts(snapshot: ScanSnapshot, wanted: ReadonlySet<number>): OobFacts['provinces'] {
  const found: OobFacts['provinces'] = {};
  if (wanted.size === 0) return found;
  const file = activeFiles(snapshot, (relative) => relative === 'map/definition.csv')[0];
  if (file === undefined) return found;
  for (const line of file.bytes.toString('latin1').split(/\r?\n/u)) {
    const cells = line.split(';');
    const id = Number(cells[0]);
    if (!wanted.has(id)) continue;
    found[String(id)] = {
      kind: (cells[4] ?? '').trim(),
      coastal: (cells[5] ?? '').trim() === 'true',
    };
  }
  return found;
}

function stateIds(snapshot: ScanSnapshot, wanted: ReadonlySet<string>): string[] {
  const found = new Set<string>();
  if (wanted.size === 0) return [];
  for (const file of activeFiles(snapshot, (relative) =>
    /^history\/states\/[^/]+\.txt$/u.test(relative),
  )) {
    for (const state of assignments(parsed(file), 'state')) {
      if (state.value.type !== 'block') continue;
      const id = scalarOf(state.value, 'id');
      if (id !== undefined && wanted.has(id)) found.add(id);
    }
  }
  return [...found];
}

function nameGroups(snapshot: ScanSnapshot): string[] {
  const groups = new Set<string>();
  for (const file of activeFiles(snapshot, (relative) =>
    /^common\/units\/names_divisions\/.+\.txt$/u.test(relative),
  ))
    for (const group of assignments(parsed(file)))
      if (group.value.type === 'block') groups.add(group.key.value);
  return [...groups].sort();
}

function grid(snapshot: ScanSnapshot): Pick<OobFacts, 'gridRegiments' | 'gridSupport'> {
  const values = {
    MAX_DIVISION_BRIGADE_WIDTH: 5,
    MAX_DIVISION_BRIGADE_HEIGHT: 5,
    MAX_DIVISION_SUPPORT_WIDTH: 1,
    MAX_DIVISION_SUPPORT_HEIGHT: 5,
  };
  const files = activeFiles(snapshot, (relative) =>
    /^common\/defines\/[^/]+\.lua$/u.test(relative),
  );
  for (const file of files.sort((a, b) => a.loadOrder - b.loadOrder))
    for (const name of Object.keys(values) as Array<keyof typeof values>) {
      const found = new RegExp(`${name}\\s*=\\s*(\\d+)`, 'u').exec(file.bytes.toString('utf8'));
      if (found?.[1] !== undefined) values[name] = Number(found[1]);
    }
  return {
    gridRegiments: { x: values.MAX_DIVISION_BRIGADE_WIDTH, y: values.MAX_DIVISION_BRIGADE_HEIGHT },
    gridSupport: { x: values.MAX_DIVISION_SUPPORT_WIDTH, y: values.MAX_DIVISION_SUPPORT_HEIGHT },
  };
}

/** The `history/units` files a country history file loads: its `oob` lines, at any level. */
export function countryOobStems(history: ScannedFile): string[] {
  const stems: string[] = [];
  const visit = (block: BlockNode): void => {
    for (const entry of assignments(block)) {
      if (entry.value.type === 'scalar' && entry.key.value.toLowerCase() === 'oob')
        stems.push(entry.value.value);
      else if (entry.value.type === 'block') visit(entry.value);
    }
  };
  visit(parsed(history));
  return stems;
}

function templateNames(file: ScannedFile): string[] {
  return assignments(parsed(file), 'division_template').flatMap((entry) => {
    const name = entry.value.type === 'block' ? scalarOf(entry.value, 'name') : undefined;
    return name === undefined ? [] : [name];
  });
}

function usesTemplate(file: ScannedFile, template: string): boolean {
  const units = assignments(parsed(file), 'units');
  return units.some(
    (holder) =>
      holder.value.type === 'block' &&
      assignments(holder.value, 'division').some(
        (division) =>
          division.value.type === 'block' &&
          scalarOf(division.value, 'division_template') === template,
      ),
  );
}

export interface OobFactsInput {
  snapshot: ScanSnapshot;
  input: OobWriteRequest;
  /** The history/units file being written, as its relative path. */
  path: string;
  /** The country's own oob files, when the country is known: the history/units files its history loads. */
  countryFiles: ScannedFile[];
}

export function buildFacts({ snapshot, input, path, countryFiles }: OobFactsInput): OobFacts {
  const wanted = mentioned(input);
  const equipment = equipmentDefinitions(snapshot);
  const others = countryFiles.filter(
    ({ relativePath }) => normalized(relativePath) !== normalized(path),
  );
  const removing = input.operation === 'remove' && input.kind === 'division_template';
  const target = input.target ?? input.template?.name;
  return {
    subUnits: subUnitFacts(snapshot, wanted.subUnits),
    equipment: [...wanted.equipment].filter((id) => equipment.has(id)),
    airEquipment: [...wanted.airEquipment].filter(
      (id) => equipment.has(id) && isAir(equipment, id),
    ),
    provinces: provinceFacts(snapshot, wanted.provinces),
    states: stateIds(snapshot, wanted.states),
    ...(input.country === undefined
      ? {}
      : { templates: [...new Set(others.flatMap(templateNames))] }),
    divisionNamesGroups: nameGroups(snapshot),
    templateUsers:
      removing && target !== undefined
        ? others
            .filter((file) => usesTemplate(file, target))
            .map(({ relativePath }) => relativePath)
        : [],
    ...grid(snapshot),
  };
}
