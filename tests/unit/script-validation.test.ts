import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import { ReferenceService } from '../../src/hoi4_agent_tools/reference/service.js';
import {
  validateScript,
  type IdentifierContext,
} from '../../src/hoi4_agent_tools/reference/script-validation.js';
import {
  scriptValidateDataSchema,
  scriptValidateRequestSchema,
} from '../../src/hoi4_agent_tools/schemas/script-validation.js';

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
});
const docs = (entries: Array<[string, string]>) =>
  entries
    .map(
      ([name, scope]) =>
        `## ${name}\n\n* Supported Scopes: ${scope}\n* Supported Targets: none\n\nDocumentation for ${name}.\n`,
    )
    .join('\n');
async function fixture() {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'hoi4-script-check-')));
  roots.push(root);
  const mod = path.join(root, 'mod');
  const game = path.join(root, 'game');
  const generated = path.join(mod, 'script_docs');
  await Promise.all([
    mkdir(path.join(game, 'documentation'), { recursive: true }),
    mkdir(path.join(mod, 'paradox_wiki'), { recursive: true }),
    mkdir(generated, { recursive: true }),
  ]);
  const effects = path.join(game, 'documentation', 'effects_documentation.md');
  await writeFile(
    effects,
    docs([
      ['add_power', 'COUNTRY'],
      ['add_population', 'STATE'],
      ['if', 'any'],
      ['every_state', 'any'],
      ['hidden_effect', 'any'],
      ['set_variable', 'any'],
      ['add_ideas', 'COUNTRY'],
      ['set_country_flag', 'COUNTRY'],
      ['create_unit', 'any'],
      ['add_timed_idea', 'COUNTRY'],
      ['country_event', 'COUNTRY'],
    ]),
  );
  await writeFile(
    path.join(game, 'documentation', 'triggers_documentation.md'),
    docs([
      ['has_flag', 'COUNTRY'],
      ['is_core', 'STATE'],
      ['and', 'any'],
      ['not', 'any'],
      ['or', 'any'],
    ]),
  );
  await writeFile(
    path.join(mod, 'paradox_wiki', 'Effects.md'),
    docs([['wiki_only_command', 'COUNTRY']]),
  );
  const resolver = await WorkspaceResolver.create(
    serverConfigurationSchema.parse({
      version: 1,
      serverStateRoot: path.join(root, 'state'),
      workspaces: [{ id: 'fixture', name: 'Fixture', root: mod, gameRoot: game }],
    }),
  );
  const service = new ReferenceService();
  const check = async (
    source: string,
    options: Record<string, unknown> = {},
    identifiers?: IdentifierContext,
  ) =>
    scriptValidateDataSchema.parse(
      await validateScript(
        service,
        resolver.get('fixture'),
        scriptValidateRequestSchema.parse({
          workspaceId: 'fixture',
          source,
          kind: 'effect',
          scope: 'country',
          ...options,
        }),
        undefined,
        undefined,
        identifiers,
      ),
    );
  return { effects, generated, check, service, workspace: resolver.get('fixture') };
}

describe('documentation-backed script checks', () => {
  it('checks native command kinds and scopes with exact local citations', async () => {
    const { check, effects } = await fixture();
    const good = await check('add_power = 2');
    expect(good.valid).toBe(true);
    expect(good.parametersChecked).toBe(false);
    expect(good.findings[0]).toMatchObject({
      code: 'SCRIPT_COMMAND_SUPPORTED',
      reference: { path: effects, heading: 'add_power', startLine: 1 },
    });
    const wrongScope = await check('add_power = 2', { scope: 'state' });
    expect(wrongScope.valid).toBe(false);
    expect(wrongScope.findings[0]?.code).toBe('SCRIPT_COMMAND_WRONG_SCOPE');
    const wrongKind = await check('has_flag = x');
    expect(wrongKind.valid).toBe(false);
    expect(wrongKind.findings[0]?.code).toBe('SCRIPT_COMMAND_WRONG_KIND');
  });

  it('checks conditional limits and iterator scopes without treating argument fields as commands', async () => {
    const { check } = await fixture();
    const result = await check(
      'if = { limit = { AND = { has_flag = x } } every_state = { limit = { is_core = yes } add_population = 5 } }',
    );
    expect(result.valid).toBe(true);
    expect(result.checkedCommands).toBe(6);
    const bad = await check('every_state = { add_power = 5 }');
    expect(bad.valid).toBe(false);
    expect(bad.findings[0]).toMatchObject({ code: 'SCRIPT_COMMAND_WRONG_SCOPE', scope: 'state' });
    const args = await check('set_variable = { value = 5 }');
    expect(args.valid).toBeNull();
    expect(args.argumentBlocksUnchecked).toBe(1);
    // A partial result names what is partial (#65).
    expect(args.partialReasons?.length).toBeGreaterThan(0);
    expect(args.findings.some(({ command }) => command === 'value')).toBe(false);
  });

  it('tracks ROOT, PREV and declared external bindings', async () => {
    const { check } = await fixture();
    expect(
      (await check('12 = { add_population = 5 PREV = { add_power = 2 } ROOT = { add_power = 1 } }'))
        .valid,
    ).toBe(true);
    expect((await check('event_target:recipient = { add_power = 1 }')).valid).toBeNull();
    expect(
      (
        await check('event_target:recipient = { add_power = 1 }', {
          bindings: [{ name: 'event_target:recipient', scope: 'country' }],
        })
      ).valid,
    ).toBe(true);
    await expect(
      check('add_power = 1', { bindings: [{ name: 'ROOT', scope: 'state' }] }),
    ).rejects.toMatchObject({ code: 'SCRIPT_BINDING_RESERVED' });
  });

  it('enters documented scope links and rejects them outside their source scopes', async () => {
    const { check } = await fixture();
    const linked = await check('capital_scope = { add_population = 1 OWNER = { add_power = 1 } }');
    expect(linked.valid).toBe(true);
    expect(linked.checkedCommands).toBe(4);
    const misplaced = await check('capital_scope = { faction_leader = { add_power = 1 } }');
    expect(misplaced.valid).toBe(false);
    expect(misplaced.findings[0]).toMatchObject({
      code: 'SCRIPT_SCOPE_LINK_WRONG_SCOPE',
      command: 'faction_leader',
    });
    // A link compared with a target is not a trigger: the game drops it (in-game run26), so it
    // is an error that names the trigger to use.
    for (const [source, replacement] of [
      ['owner = ROOT', 'is_owned_by'],
      ['owner = GER', 'is_owned_by'],
      ['controller = event_target:x', 'is_controlled_by'],
    ] as const)
      expect(
        (await check(source, { kind: 'trigger', scope: 'state' })).findings[0],
        source,
      ).toMatchObject({
        code: 'SCRIPT_SCOPE_LINK_AS_TRIGGER',
        status: 'error',
        suggestions: [replacement],
      });
    // Vanilla 1.19.4.1 uses controller in country scope and capital_scope in state scope.
    expect((await check('controller = { add_power = 1 }')).valid).toBe(true);
    expect((await check('capital_scope = { add_population = 1 }', { scope: 'state' })).valid).toBe(
      true,
    );
  });

  it('keeps a parser warning a warning and a parser error an error', async () => {
    const { check } = await fixture();
    // No game limit is recorded for long quoted strings, so one must not make the script invalid.
    const long = await check(`add_ideas = "${'x'.repeat(300)}"`);
    expect(long.valid).not.toBe(false);
    expect(long.findings).toContainEqual(
      expect.objectContaining({ code: 'SOURCE_STRING_TOO_LONG', status: 'warning' }),
    );
    expect(long.findings.some(({ status }) => status === 'error')).toBe(false);
    const broken = await check('log = "never closed');
    expect(broken.valid).toBe(false);
    expect(broken.findings.some(({ status }) => status === 'error')).toBe(true);
  });

  it('checks identifier arguments against the definitions the workspace has', async () => {
    const { check } = await fixture();
    const identifiers = (complete: boolean): IdentifierContext => ({
      ids: new Map([
        ['idea', new Set(['GER_mefo_bills_1'])],
        ['event', new Set(['news.1'])],
      ]),
      complete,
    });
    const wrong = await check(
      'add_timed_idea = { idea = GER_mefo_bill_1 days = 10 } add_ideas = { GER_mefo_bills_1 no_idea } country_event = { id = news.2 }',
      {},
      identifiers(true),
    );
    expect(wrong.parametersChecked).toBe(true);
    expect(wrong.checksPerformed).toContain('identifier_arguments');
    expect(
      wrong.findings
        .filter(({ code }) => code === 'SCRIPT_ARGUMENT_UNKNOWN_ID')
        .map(({ status, message, suggestions }) => ({ status, message, suggestions })),
    ).toEqual([
      {
        status: 'warning',
        message:
          'add_timed_idea names idea GER_mefo_bill_1, which no loaded file defines; the game loads the file, but this command does nothing',
        suggestions: ['GER_mefo_bills_1'],
      },
      {
        status: 'warning',
        message:
          'add_ideas names idea no_idea, which no loaded file defines; the game loads the file, but this command does nothing',
        suggestions: [],
      },
      {
        status: 'warning',
        message:
          'country_event names event news.2, which no loaded file defines; the game loads the file, but this command does nothing',
        suggestions: ['news.1'],
      },
    ]);
    // Real ids pass in any case, as the game finds them; computed values are not read, and a
    // partial index cannot rule an id out.
    expect(
      (
        await check(
          'add_timed_idea = { idea = GER_mefo_bills_1 days = 10 } add_ideas = $idea$ country_event = news.1 add_ideas = ger_MEFO_bills_1 country_event = NEWS.1',
          {},
          identifiers(true),
        )
      ).findings.filter(({ code }) => code === 'SCRIPT_ARGUMENT_UNKNOWN_ID'),
    ).toEqual([]);
    const partial = await check('add_ideas = no_idea', {}, identifiers(false));
    expect(partial.findings[0]).toMatchObject({
      code: 'SCRIPT_ARGUMENT_UNKNOWN_ID',
      status: 'unresolved',
    });
    expect((await check('add_ideas = no_idea')).parametersChecked).toBe(false);
  });

  it('keeps undocumented helpers unresolved and suggests close documented names', async () => {
    const { check } = await fixture();
    const result = await check('add_powre = 1 custom_helper = yes wiki_only_command = yes');
    expect(result.valid).toBeNull();
    expect(result.unresolvedCount).toBe(3);
    expect(result.findings[0]?.suggestions).toContain('add_power');
    // The message says it too, for a caller that reads the diagnostics and not the findings.
    expect(result.findings[0]?.message).toContain('Did you mean add_power');
    expect(result.findings[1]?.message).not.toContain('Did you mean');
    expect(result.findings.some(({ code }) => code === 'SCRIPT_COMMAND_SUPPORTED')).toBe(false);
  });

  it('reports parse failures and malformed known control blocks', async () => {
    const { check } = await fixture();
    expect((await check('if = {')).valid).toBe(false);
    const malformed = await check('if = yes');
    expect(malformed.valid).toBe(false);
    expect(malformed.findings[0]?.code).toBe('SCRIPT_EXPECTED_BLOCK');
    expect((await check('if = { limit = yes add_power = 1 }')).valid).toBe(false);
    expect((await check('every_state = yes')).valid).toBe(false);
    expect((await check('has_flag >= x', { kind: 'trigger' })).findings[0]?.code).toBe(
      'SOURCE_UNSUPPORTED_OPERATOR',
    );
    await expect(check('add_power = 1', { scope: 'countri' })).rejects.toThrow();
  });

  it('does not silently substitute another source when generated documentation is absent', async () => {
    const { check, generated } = await fixture();
    expect((await check('add_power = 1', { documentation: 'script_doc' })).valid).toBeNull();
    await writeFile(
      path.join(generated, 'effect_docs.log'),
      'add_power\n  Supported Scopes: STATE\n  Adds power in the generated fixture.\n',
    );
    const generatedResult = await check('add_power = 1', {
      documentation: 'script_doc',
      scope: 'state',
    });
    expect(generatedResult.valid).toBe(true);
    expect(generatedResult.findings[0]?.reference?.source).toBe('script_doc');
    expect((await check('add_power = 1', { scope: 'state' })).valid).toBe(false);
  });

  it('detects changed and conflicting documentation', async () => {
    const { check, effects } = await fixture();
    const before = await check('add_power = 1');
    await writeFile(effects, docs([['add_power', 'STATE']]));
    const after = await check('add_power = 1');
    expect(after.documentation?.revision).not.toBe(before.documentation?.revision);
    expect(after.valid).toBe(false);
    await writeFile(
      effects,
      docs([
        ['add_power', 'COUNTRY'],
        ['add_power', 'STATE'],
      ]),
    );
    const conflict = await check('add_power = 1');
    expect(conflict.valid).toBeNull();
    expect(conflict.findings[0]?.code).toBe('SCRIPT_DOCUMENTATION_CONFLICT');
  });

  it('prioritizes problems in bounded replies and never treats budget exhaustion as full coverage', async () => {
    const { check } = await fixture();
    const result = await check('add_power = 1 add_population = 1', { limit: 1 });
    expect(result.valid).toBe(false);
    expect(result.findings[0]?.code).toBe('SCRIPT_COMMAND_WRONG_SCOPE');
    expect(result.omittedFindings).toBe(1);
    const large = await check('add_power = 1\n'.repeat(300));
    expect(large.valid).toBeNull();
    expect(large.truncated).toBe(true);
    expect(large.checkedCommands).toBe(256);
    expect(large.partialReasons).toContainEqual('only the first 256 commands were checked');
    expect(result.partialReasons).toBeUndefined();
    await expect(check(`add_power = "${'🟢'.repeat(20_000)}"`)).rejects.toMatchObject({
      code: 'SCRIPT_SOURCE_TOO_LARGE',
    });
  });

  it('bounds citation-heavy replies without changing the result of checks that were performed', async () => {
    const { check, effects } = await fixture();
    const names = Array.from({ length: 32 }, (_, index) => `command_${index}`);
    await writeFile(
      effects,
      names
        .map((name) => `## ${name}\n${'界'.repeat(300)}\n* Supported Scopes: COUNTRY\n`)
        .join('\n'),
    );
    const result = await check(names.map((name) => `${name} = 1`).join('\n'), { limit: 32 });
    expect(result.valid).toBe(true);
    expect(result.checkedCommands).toBe(32);
    expect(result.omittedFindings).toBeGreaterThan(0);
    expect(Buffer.byteLength(JSON.stringify(result))).toBeLessThanOrEqual(16_000);
  });
});

describe('script extender and measured rules in a snippet', () => {
  const codes = async (source: string, options: Record<string, unknown> = {}) => {
    const { check } = await fixture();
    const result = await check(source, options);
    return result.findings
      .filter(({ status }) => status === 'error' || status === 'warning')
      .map(({ status, code }) => (status === 'error' ? code : `warning ${code}`));
  };

  it('names a missing stub, an unknown trigger and flag, and a flag of the wrong kind', async () => {
    expect(await codes('hse_present = yes', { kind: 'trigger' })).toEqual([
      'SCRIPT_HSE_STUB_MISSING',
    ]);
    expect(await codes('hse_feature_mapp = yes', { kind: 'trigger' })).toEqual([
      'SCRIPT_HSE_UNKNOWN_NAME',
    ]);
    // A flag may be the mod's own, so an unknown one is a warning at most.
    expect(await codes('set_country_flag = hse_demo_told')).toEqual([
      'warning SCRIPT_HSE_UNKNOWN_NAME',
    ]);
    expect(await codes('set_country_flag = hse_closed')).toEqual(['SCRIPT_HSE_FLAG_SCOPE']);
    expect(await codes('set_country_flag = hse_battle_win')).toEqual([]);
  });

  it('refuses create_unit in a country scope and accepts it in a state', async () => {
    expect(await codes('create_unit = { owner = ROOT }')).toEqual([
      'SCRIPT_CREATE_UNIT_IN_COUNTRY',
    ]);
    expect(await codes('create_unit = { owner = ROOT }', { scope: 'state' })).toEqual([]);
  });
});

describe('extender on_action scopes in a file', () => {
  it('checks commands against ROOT and FROM and reports an unset FROM', async () => {
    const { service, workspace } = await fixture();
    const source = `on_actions = {
  hse_on_province_captured = { effect = { add_population = 1 FROM = { add_population = 1 } FROM.FROM = { add_population = 1 } } }
  hse_on_technology_finished = { effect = { add_power = 1 FROM = { add_power = 1 } } }
}`;
    const result = await validateScript(
      service,
      workspace,
      scriptValidateRequestSchema.parse({
        workspaceId: 'fixture',
        path: 'common/on_actions/a.txt',
      }),
      undefined,
      {
        path: 'common/on_actions/a.txt',
        relativePath: 'common/on_actions/a.txt',
        bytes: Buffer.from(source),
        helpers: { effect: new Set(), trigger: new Set() },
        implicitTriggers: new Map(),
      },
    );
    expect(result.findings.map(({ code, line }) => [code, line])).toEqual([
      // The state command at ROOT, and in FROM, which is the country that lost the province.
      ['SCRIPT_COMMAND_WRONG_SCOPE', 2],
      ['SCRIPT_COMMAND_WRONG_SCOPE', 2],
      ['SCRIPT_HSE_FROM_UNSET', 3],
    ]);
  });
});
