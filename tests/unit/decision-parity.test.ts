import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { ConditionScenario } from '../../src/hoi4_agent_tools/core/condition-model.js';
import { serverConfigurationSchema } from '../../src/hoi4_agent_tools/core/configuration.js';
import { CoreEngine, type ScanSnapshot } from '../../src/hoi4_agent_tools/core/engine.js';
import { buildProposedSourceOverlay } from '../../src/hoi4_agent_tools/core/source-overlay.js';
import { WorkspaceResolver } from '../../src/hoi4_agent_tools/core/workspace.js';
import {
  compareDecisionScenarios,
  inspectDecisionScenario,
} from '../../src/hoi4_agent_tools/decision/comparison.js';
import { inspectDecisionOnEngine } from '../../src/hoi4_agent_tools/decision/engine-inspect.js';
import {
  decisionSourceInventory,
  decisionTargetCatalog,
} from '../../src/hoi4_agent_tools/decision/source-inventory.js';
import { nearestNames } from '../../src/hoi4_agent_tools/reference/suggestions.js';

/**
 * `decision.inspect` of the engine against the TypeScript analysis on the same files (ADR 0089):
 * every mode, each decision, and the refusals. Needs a built engine (`tests/helpers/engine-binary.ts`).
 */

const categories = `actions = {
  allowed = { original_tag = GER }
  visible = { has_country_flag = unlocked }
}
empty_category = { }`;

const decisions = `actions = {
  pressure_target = {
    targets = { FRA BEL }
    target_root_trigger = { has_country_flag = unlocked }
    target_trigger = { FROM = { has_idea = ready } }
    available = { FROM = { has_idea = ready } }
  }
  state_action = {
    targets = { 123 }
    state_trigger = any
    target_trigger = { FROM = { is_owned_by = ROOT } }
  }
  owned_state_action = { state_trigger = any_owned_state }
  fund_plan = {
    cost = constant:economy.decision_cost
    days_remove = -1
    days_re_enable = 60
    complete_effect = { set_country_flag = plan_funded }
  }
  fund_custom = {
    custom_cost_trigger = { check_variable = { treasury = 10 compare = greater_than_or_equals } }
    custom_cost_text = treasury_cost
    complete_effect = { subtract_from_variable = { treasury = 10 } }
  }
  timed_mission = {
    activation = { has_country_flag = unlocked }
    available = { has_country_flag = done }
    days_mission_timeout = 30
    complete_effect = { set_country_flag = won }
    timeout_effect = { set_country_flag = lost }
  }
  fund = {
    available = { has_country_flag = approved }
    cost = 10
    days_re_enable = 7
    complete_effect = { set_country_flag = funded }
  }
}`;

const scenarios: ConditionScenario[] = [
  { id: 'empty', state: {} },
  {
    id: 'actor',
    actor: 'GER',
    state: { political_power: 15, 'variable:treasury': 20 },
    flags: ['unlocked', 'approved'],
    closedFlags: true,
  },
];

const decisionsPath = 'common/decisions/actions.txt';

let temporary: string;
let engine: CoreEngine;
let before: ScanSnapshot;

beforeAll(async () => {
  temporary = await mkdtemp(path.join(os.tmpdir(), 'hoi4-decision-parity-test-'));
  const mod = path.join(temporary, 'mod');
  await mkdir(path.join(mod, 'common', 'decisions', 'categories'), { recursive: true });
  await writeFile(path.join(mod, 'common', 'decisions', 'categories', 'actions.txt'), categories);
  await writeFile(path.join(mod, decisionsPath), decisions);
  engine = new CoreEngine(
    await WorkspaceResolver.create(
      serverConfigurationSchema.parse({
        version: 1,
        serverStateRoot: path.join(temporary, 'state'),
        workspaces: [{ id: 'fixture', name: 'Decision parity', root: mod }],
      }),
    ),
  );
  before = await engine.scan('fixture', {});
});

afterAll(async () => {
  await rm(temporary, { recursive: true, force: true });
});

/** A JSON round trip drops `undefined` fields, which the wire cannot carry. */
const plain = (value: unknown): unknown => JSON.parse(JSON.stringify(value ?? null));

const ask = (
  mode: 'inventory' | 'inspect' | 'compare',
  id: string | undefined,
  asked: readonly ConditionScenario[] = scenarios,
  overlay?: ReturnType<typeof buildProposedSourceOverlay>,
) =>
  inspectDecisionOnEngine({
    mode,
    id,
    scenarios: mode === 'inventory' ? [] : asked,
    baseline: before,
    overlay,
    expectedRevision: undefined,
    signal: undefined,
  });

function inventoryAnalysis() {
  const inventory = decisionSourceInventory(before);
  return {
    decisions: inventory.decisions.map((source) => ({
      id: source.id,
      category: source.category,
      kind: source.kind,
      path: source.path,
      rootKind: source.rootKind,
      loadOrder: source.loadOrder,
      ...(source.location === undefined ? {} : { location: source.location }),
      targeting: decisionTargetCatalog(source),
      fields: Object.fromEntries(
        Object.entries(source.fields)
          .filter(([, occurrences]) => occurrences.length > 0)
          .map(([field, occurrences]) => [field, occurrences.length]),
      ),
    })),
    categories: inventory.categories.map(({ id, path: file, rootKind, loadOrder, location }) => ({
      id,
      path: file,
      rootKind,
      loadOrder,
      ...(location === undefined ? {} : { location }),
    })),
    overrides: inventory.overrides,
    unresolvedDefinitions: inventory.unresolvedDefinitions,
  };
}

const overlayOf = (content: string) =>
  buildProposedSourceOverlay(before, engine.resolver.get('fixture'), [
    { relativePath: decisionsPath, content },
  ]);

describe('decision.inspect answers what the TypeScript analysis answers', () => {
  it('for the inventory, whole and narrowed', async () => {
    const whole = await ask('inventory', undefined);
    expect(plain(whole.analysis)).toEqual(plain(inventoryAnalysis()));
    const one = await ask('inventory', 'fund');
    expect(one.decisionIds).toEqual(['fund']);
    const category = await ask('inventory', 'actions');
    expect(category.decisionIds).toEqual(
      decisionSourceInventory(before)
        .decisions.filter((source) => source.category === 'actions')
        .map(({ id }) => id),
    );
  });

  it('for each decision under each scenario', async () => {
    const ids = decisionSourceInventory(before).decisions.map(({ id }) => id);
    expect(ids.length).toBeGreaterThan(5);
    for (const id of ids) {
      const answer = await ask('inspect', id);
      expect(plain(answer.analysis), id).toEqual(
        plain(
          scenarios.map((scenario) => ({
            scenarioId: scenario.id,
            inspection: inspectDecisionScenario(before, id, scenario),
          })),
        ),
      );
    }
  });

  it('for a comparison with a changed, an unchanged and a removed decision', async () => {
    const changed = overlayOf(decisions.replace('cost = 10', 'cost = 25'));
    const removed = overlayOf('actions = { }');
    for (const [id, overlay] of [
      ['fund', changed],
      ['fund_plan', changed],
      ['fund', removed],
    ] as const) {
      const answer = await ask('compare', id, scenarios, overlay);
      expect(plain(answer.analysis), id).toEqual(
        plain(compareDecisionScenarios(before, overlay.snapshot, id, scenarios)),
      );
    }
  });

  it('for the refusals', async () => {
    const inventory = decisionSourceInventory(before);
    for (const [mode, known] of [
      [
        'inventory',
        [...inventory.categories.map(({ id }) => id), ...inventory.decisions.map(({ id }) => id)],
      ],
      ['inspect', inventory.decisions.map(({ id }) => id)],
    ] as const) {
      const suggestions = nearestNames('fnd', new Set(known));
      await expect(ask(mode, 'fnd')).rejects.toMatchObject({
        code: 'DECISION_NOT_FOUND',
        details: { id: 'fnd', suggestions, scanComplete: before.complete },
      });
    }
    const twice = [scenarios[0]!, scenarios[0]!];
    const overlay = overlayOf(decisions);
    let expected: { code?: string; message?: string } = {};
    try {
      compareDecisionScenarios(before, overlay.snapshot, 'fund', twice);
    } catch (error) {
      expected = error as { code?: string; message: string };
    }
    await expect(ask('compare', 'fund', twice, overlay)).rejects.toMatchObject({
      message: expected.message,
    });
  });
});
