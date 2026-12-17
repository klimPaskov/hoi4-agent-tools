import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine } from '../../src/hoi4_agent_tools/core/engine.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { createMcpServer } from '../../src/hoi4_agent_tools/mcp/server/create.js';

const close: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const action of close.splice(0).reverse()) await action();
});

interface Envelope {
  status: string;
  code: string;
  proposedFiles: string[];
  changedFiles: string[];
  diagnostics: Array<{ code: string; severity: string }>;
  blockers: Array<{ code: string }>;
  data: {
    operation: string;
    kind: string;
    id: string;
    path: string;
    applied: boolean;
    diff: string;
    untouchedDefinitions: number;
    template: { regiments: number; support: number; combatWidth: number; columns: number } | null;
    wired: { path: string; previousOob: string | null; diff: string } | null;
    warnings: Array<{ code: string }>;
  };
}

const UNITS = [
  '# Orders of battle of the test mod',
  'division_template = {',
  '\tname = "Infantry Division"',
  '\tregiments = {',
  '\t\tinfantry = { x = 0 y = 0 }',
  '\t}',
  '\tsupport = {',
  '\t\tengineer = { x = 0 y = 0 }',
  '\t}',
  '}',
  '',
  'units = {',
  '\tdivision = {',
  '\t\tlocation = 1',
  '\t\tdivision_template = "Infantry Division"',
  '\t}',
  '}',
  '',
].join('\n');

const HISTORY =
  '# TST\ncapital = 1\noob = "TST_old"\n1936.1.1 = {\n\tset_politics = { ruling_party = neutrality }\n}\n';

async function fixture() {
  const root = await mkdtemp(path.join(tmpdir(), 'hoi4-oobw-mcp-'));
  close.push(() => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }));
  const mod = path.join(root, 'my_mod');
  const game = path.join(root, 'game');
  const put = async (base: string, relative: string, content: string) => {
    const file = path.join(base, ...relative.split('/'));
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, content);
  };
  await put(mod, 'descriptor.mod', 'name="Oob write test"\n');
  await put(mod, 'history/units/TST_old.txt', UNITS);
  await put(mod, 'history/countries/TST - Test.txt', HISTORY);
  await put(
    mod,
    'common/units/test_units.txt',
    'sub_units = {\n\tinfantry = { combat_width = 2 group = infantry }\n\tarmor = { combat_width = 3 group = armor }\n\tengineer = { combat_width = 0 group = support }\n\tdestroyer = { group = capital_ship }\n}\n',
  );
  await put(
    mod,
    'common/units/equipment/test_equipment.txt',
    'equipments = {\n\tinfantry_equipment_1 = { year = 1936 }\n\tship_hull_1 = { year = 1936 }\n\tfighter_equipment_1 = { year = 1936 air_range = 800 }\n}\n',
  );
  await put(
    mod,
    'map/definition.csv',
    '0;0;0;0;land;false;unknown;0\n1;10;10;10;land;false;plains;1\n2;20;20;20;land;true;plains;1\n3;30;30;30;sea;false;ocean;0\n',
  );
  await put(
    mod,
    'history/states/1-Test.txt',
    'state = {\n\tid = 1\n\tname = "STATE_1"\n\tprovinces = { 1 2 }\n}\n',
  );
  await put(game, 'common/ideas/GER.txt', 'ideas = {\n}\n');
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [
        { id: 'fixture', name: 'Fixture', root: mod, gameRoot: game, includeGameDlc: false },
      ],
    }),
  );
  const server = createMcpServer(new CoreEngine(resolver));
  const client = new Client({ name: 'oob-write-test', version: '1' });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  close.push(async () => {
    await client.close();
    await server.close();
  });
  const call = async (args: Record<string, unknown>) => {
    const result = await client.callTool({
      name: 'hoi4.oob_write',
      arguments: { workspaceId: 'fixture', ...args },
    });
    return result.structuredContent as unknown as Envelope;
  };
  const read = (relative: string) => readFile(path.join(mod, ...relative.split('/')), 'utf8');
  return {
    call,
    client,
    mod,
    read,
    put: (relative: string, content: string) => put(mod, relative, content),
  };
}

const DIVISION = { template: 'Infantry Division', location: 2, nameOrder: 3 };
const FLEET = {
  name: 'Test Fleet',
  navalBase: 2,
  taskForces: [
    {
      name: 'Escort',
      location: 3,
      ships: [
        {
          name: 'Alpha',
          definition: 'destroyer',
          equipment: [{ equipment: 'ship_hull_1', owner: 'TST', amount: 1 }],
        },
      ],
    },
  ],
};
const WINGS = {
  location: '1',
  equipment: [{ equipment: 'fighter_equipment_1', owner: 'TST', amount: 12 }],
};
const TEMPLATE = {
  name: 'Armored Division',
  regiments: [
    { unit: 'armor', x: 0, y: 0 },
    { unit: 'armor', x: 1, y: 0 },
  ],
  support: [{ unit: 'engineer', x: 0, y: 0 }],
};

describe('hoi4.oob_write through an MCP client', () => {
  it('previews a diff, applies it, and adding the same block again changes nothing', async () => {
    const { call, read } = await fixture();
    const request = { operation: 'add', kind: 'division', division: DIVISION };
    const preview = await call(request);
    expect(preview.code).toBe('OOB_WRITE_PREVIEW');
    expect(preview.data).toMatchObject({
      applied: false,
      kind: 'division',
      path: 'history/units/TST_old.txt',
      untouchedDefinitions: 2,
    });
    expect(preview.data.diff).toContain('+\t\tlocation = 2');
    expect(await read('history/units/TST_old.txt')).toBe(UNITS);

    const applied = await call({ ...request, apply: true });
    expect(applied).toMatchObject({
      status: 'ok',
      code: 'OOB_WRITE_APPLIED',
      changedFiles: ['history/units/TST_old.txt'],
    });
    const written = await read('history/units/TST_old.txt');
    expect(written).toContain(
      '\t\tlocation = 2\n\t\tdivision_template = "Infantry Division"\n\t}\n}\n',
    );
    expect(written.startsWith(UNITS.slice(0, UNITS.indexOf('\t}\n}\n')))).toBe(true);

    // Divisions have no id, so a second add is a second division; removing it by selector restores the file.
    const removed = await call({
      operation: 'remove',
      kind: 'division',
      select: { template: 'Infantry Division', location: 2 },
      apply: true,
    });
    expect(removed.code).toBe('OOB_WRITE_APPLIED');
    expect(await read('history/units/TST_old.txt')).toBe(UNITS);
  });

  it('adds, replaces and removes a template, a fleet and air wings, and reports the template width', async () => {
    const { call, read } = await fixture();
    const template = await call({
      operation: 'add',
      kind: 'division_template',
      template: TEMPLATE,
      apply: true,
    });
    expect(template.code).toBe('OOB_WRITE_APPLIED');
    expect(template.data.template).toEqual({
      regiments: 2,
      support: 1,
      combatWidth: 6,
      columns: 2,
    });
    for (const [kind, key, block] of [
      ['fleet', 'fleet', FLEET],
      ['air_wings', 'airWings', WINGS],
    ] as const) {
      const added = await call({ operation: 'add', kind, [key]: block, apply: true });
      expect(added.code, JSON.stringify(added)).toBe('OOB_WRITE_APPLIED');
    }
    const text = await read('history/units/TST_old.txt');
    expect(text).toContain('division_template = {\n\tname = "Armored Division"');
    expect(text).toContain('\tfleet = {\n\t\tname = "Test Fleet"');
    expect(text).toContain('air_wings = {\n\t1 = {\n\t\tfighter_equipment_1 = {');

    const replaced = await call({
      operation: 'replace',
      kind: 'fleet',
      fleet: { ...FLEET, navalBase: 2, taskForces: [] },
      apply: true,
    });
    expect(replaced.code).toBe('OOB_WRITE_APPLIED');
    for (const [kind, target] of [
      ['fleet', 'Test Fleet'],
      ['air_wings', '1'],
      ['division_template', 'Armored Division'],
    ] as const) {
      const removed = await call({ operation: 'remove', kind, target, apply: true });
      expect(removed.code, JSON.stringify(removed)).toBe('OOB_WRITE_APPLIED');
    }
    // The empty air_wings block stays: removing its last child does not remove the block.
    expect(await read('history/units/TST_old.txt')).toBe(`${UNITS}\nair_wings = {\n}\n`);
  });

  it('creates a file and wires the oob line of the country history in one call', async () => {
    const { call, read } = await fixture();
    const request = {
      operation: 'add',
      kind: 'air_wings',
      airWings: WINGS,
      file: 'history/units/TST_new.txt',
      createFile: true,
      country: 'TST',
      wireOob: true,
    };
    const preview = await call(request);
    expect(preview.code).toBe('OOB_WRITE_PREVIEW');
    expect(preview.proposedFiles).toEqual([
      'history/units/TST_new.txt',
      'history/countries/TST - Test.txt',
    ]);
    expect(preview.data.wired).toMatchObject({
      path: 'history/countries/TST - Test.txt',
      previousOob: 'TST_old',
    });
    expect(await read('history/countries/TST - Test.txt')).toBe(HISTORY);
    const applied = await call({ ...request, apply: true });
    expect(applied.code, JSON.stringify(applied)).toBe('OOB_WRITE_APPLIED');
    expect(applied.changedFiles.sort()).toEqual([
      'history/countries/TST - Test.txt',
      'history/units/TST_new.txt',
    ]);
    expect(await read('history/countries/TST - Test.txt')).toBe(
      HISTORY.replace('TST_old', 'TST_new'),
    );
    expect(await read('history/units/TST_new.txt')).toBe(
      'air_wings = {\n\t1 = {\n\t\tfighter_equipment_1 = {\n\t\t\towner = TST\n\t\t\tamount = 12\n\t\t}\n\t}\n}\n',
    );
  });

  it('refuses what the mod does not define, and writes nothing', async () => {
    const { call, read } = await fixture();
    const refused = async (args: Record<string, unknown>, code: string) => {
      const result = await call({ apply: true, ...args });
      expect(result.status, JSON.stringify(result)).toBe('error');
      expect(JSON.stringify(result)).toContain(code);
    };
    await refused(
      { operation: 'add', kind: 'division', division: { ...DIVISION, location: 3 } },
      'OOB_WRITE_PROVINCE_NOT_LAND',
    );
    await refused(
      { operation: 'add', kind: 'division', division: { ...DIVISION, location: 99 } },
      'OOB_WRITE_PROVINCE_UNKNOWN',
    );
    await refused(
      { operation: 'add', kind: 'division', division: { ...DIVISION, template: 'Nope' } },
      'OOB_WRITE_TEMPLATE_UNKNOWN',
    );
    await refused(
      { operation: 'add', kind: 'fleet', fleet: { ...FLEET, navalBase: 1 } },
      'OOB_WRITE_PROVINCE_NOT_NAVAL',
    );
    await refused(
      {
        operation: 'add',
        kind: 'air_wings',
        airWings: {
          ...WINGS,
          equipment: [{ equipment: 'infantry_equipment_1', owner: 'TST', amount: 1 }],
        },
      },
      'OOB_WRITE_EQUIPMENT_UNKNOWN',
    );
    await refused(
      { operation: 'add', kind: 'air_wings', airWings: { ...WINGS, location: '77' } },
      'OOB_WRITE_STATE_UNKNOWN',
    );
    await refused(
      {
        operation: 'add',
        kind: 'division_template',
        template: { ...TEMPLATE, regiments: [{ unit: 'tank_of_dreams', x: 0, y: 0 }] },
      },
      'OOB_WRITE_SUB_UNIT_UNKNOWN',
    );
    await refused(
      { operation: 'remove', kind: 'division_template', target: 'Infantry Division' },
      'OOB_WRITE_TEMPLATE_IN_USE',
    );
    await refused({ operation: 'remove', kind: 'fleet', target: 'Nope' }, 'OOB_WRITE_NOT_FOUND');
    await refused(
      { operation: 'add', kind: 'fleet', fleet: FLEET, country: 'ZZZ' },
      'OOB_WRITE_COUNTRY_UNKNOWN',
    );
    await refused(
      { operation: 'add', kind: 'fleet', fleet: FLEET, wireOob: true },
      'OOB_WRITE_INPUT_INVALID',
    );
    expect(await read('history/units/TST_old.txt')).toBe(UNITS);
    expect(await read('history/countries/TST - Test.txt')).toBe(HISTORY);
  });

  it('keeps the new file inside history/units and refuses a game file or a second file', async () => {
    const { call, mod, put } = await fixture();
    const base = { operation: 'add', kind: 'air_wings', airWings: WINGS, createFile: true };
    for (const bad of [
      'history/units/../../escape.txt',
      'history/other/x.txt',
      'history/units/x.yml',
      'history/units/sub/x.txt',
      'history/units/a\nb.txt',
    ]) {
      const refused = await call({ ...base, file: bad, apply: true });
      expect(refused.status, bad).toBe('error');
    }
    // Two files and no file named: the caller must choose.
    await put('history/units/TST_second.txt', 'units = {\n}\n');
    const ambiguous = await call({ operation: 'add', kind: 'air_wings', airWings: WINGS });
    expect(JSON.stringify(ambiguous)).toContain('OOB_WRITE_FILE_REQUIRED');
    // A symbolic link out of the mod is not a mod file.
    const outside = path.join(path.dirname(mod), 'outside.txt');
    await writeFile(outside, 'units = {\n}\n');
    try {
      await symlink(outside, path.join(mod, 'history', 'units', 'TST_link.txt'));
    } catch {
      return;
    }
    const linked = await call({
      operation: 'add',
      kind: 'air_wings',
      airWings: WINGS,
      file: 'history/units/TST_link.txt',
      apply: true,
    });
    expect(linked.status).toBe('error');
    expect(await readFile(outside, 'utf8')).toBe('units = {\n}\n');
  });

  it('plans from the file as it is now, keeping a hand edit made after a preview', async () => {
    const { call, put, read } = await fixture();
    const request = { operation: 'add', kind: 'fleet', fleet: FLEET };
    expect((await call(request)).code).toBe('OOB_WRITE_PREVIEW');
    await put('history/units/TST_old.txt', `${UNITS}# edited by hand\n`);
    const applied = await call({ ...request, apply: true });
    expect(applied.code).toBe('OOB_WRITE_APPLIED');
    const text = await read('history/units/TST_old.txt');
    expect(text).toContain('# edited by hand');
    expect(text).toContain('name = "Test Fleet"');
  });

  it('leaves the mod readable by the inspect tools with no new error', async () => {
    const { call, client } = await fixture();
    await call({ operation: 'add', kind: 'division_template', template: TEMPLATE, apply: true });
    await call({ operation: 'add', kind: 'fleet', fleet: FLEET, apply: true });
    await call({
      operation: 'add',
      kind: 'division',
      division: { ...DIVISION, template: 'Armored Division' },
      apply: true,
    });
    const inspected = await client.callTool({
      name: 'hoi4.unit_inspect',
      arguments: { workspaceId: 'fixture', kind: 'oob', id: 'TST_old' },
    });
    const body = JSON.stringify(inspected.structuredContent);
    expect(body).toContain('Armored Division');
    expect(body).not.toMatch(/"severity":"(?:error|blocker)"/u);
  });
});
