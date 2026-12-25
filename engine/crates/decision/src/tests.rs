//! Tests of the decision analyzer on synthetic Clausewitz text.
//!
//! Ported from `tests/unit/decision-source-inventory.test.ts`, `decision-evaluation.test.ts`,
//! `decision-comparison.test.ts` and the inventory, inspection and comparison cases of
//! `decision-service.test.ts` (the cases that check the AI weight analysis or the report artifact
//! stay with the TypeScript service), commit `a21e67d8`, plus the request checks of
//! `service.ts`.

use hoi4_conditions::corpus::{Corpus, TextStore};
use hoi4_conditions::model::{Scenario, TriState};
use hoi4_core::files::{RootKind, ScannedFile};
use serde_json::{Value, json};

use crate::comparison::compare_decision_scenarios;
use crate::cost::{CostKind, inspect_decision_cost};
use crate::evaluation::{GateEvaluation, evaluate_decision_gates};
use crate::inventory::{DecisionKind, DecisionSource, Field, SnapshotFacts, decision_target_catalog};
use crate::lifecycle::inspect_decision_lifecycle;
use crate::service::{InspectRequest, Mode, SnapshotInput, inspect};
use crate::snapshot::Snapshot;
use crate::testing::{file, file_in};

macro_rules! scan {
    ($name:ident, $revision:expr, $files:expr) => {
        let store = TextStore::new($files);
        let corpus = Corpus::new(&store);
        let $name = Snapshot::build(&SnapshotFacts { revision: $revision, complete: true, skipped_source_count: 0 }, &corpus).unwrap();
    };
}

fn scenario(value: Value) -> Scenario {
    serde_json::from_value(value).expect("scenario")
}

fn decision<'s, 'a>(scan: &'s Snapshot<'a>, id: &str) -> &'s DecisionSource<'a> {
    scan.inventory.decisions.iter().find(|candidate| candidate.id == id).unwrap_or_else(|| panic!("decision {id}"))
}

fn gates(scan: &Snapshot<'_>, id: &str, scenario: &Scenario) -> GateEvaluation {
    evaluate_decision_gates(scan, decision(scan, id), scenario)
}

// ---------------------------------------------------------------------------------------------
// source inventory
// ---------------------------------------------------------------------------------------------

#[test]
fn joins_category_fragments_with_active_decisions_and_keeps_actor_target_and_mission_fields_distinct() {
    scan!(
        result,
        "fixture-revision",
        vec![
            file(
                "common/decisions/categories/categories.txt",
                "political_actions = { allowed = { original_tag = GER } visible = { has_country_flag = unlocked } }"
            ),
            file(
                "common/decisions/actions.txt",
                "political_actions = {
          target_country = {
            targets = { FRA BEL }
            target_root_trigger = { has_country_flag = unlocked }
            target_trigger = { FROM = { has_idea = target_idea } }
            available = { FROM = { has_idea = target_idea } }
            custom_cost_trigger = { has_political_power > 20 }
            custom_cost_text = custom_cost
            complete_effect = { add_to_variable = { treasury = -20 } }
            ai_will_do = { factor = 1 }
          }
          mission = {
            activation = { has_country_flag = mission_ready }
            days_mission_timeout = 30
            available = { has_country_flag = mission_complete }
            timeout_effect = { set_country_flag = mission_failed }
            cancel_trigger = { has_country_flag = mission_cancelled }
          }
        }",
            ),
        ]
    );
    let inventory = &result.inventory;
    assert!(inventory.complete);
    assert!(inventory.unresolved_definitions.is_empty());
    let listed: Vec<(&str, DecisionKind)> = inventory.decisions.iter().map(|source| (source.id.as_str(), source.kind)).collect();
    assert_eq!(listed, [("mission", DecisionKind::Mission), ("target_country", DecisionKind::Decision)]);
    let target = &inventory.decisions[1];
    assert_eq!(target.category, "political_actions");
    for (field, count) in [
        (Field::Targets, 1),
        (Field::TargetRootTrigger, 1),
        (Field::TargetTrigger, 1),
        (Field::CustomCostTrigger, 1),
        (Field::CompleteEffect, 1),
        (Field::AiWillDo, 1),
        (Field::DaysMissionTimeout, 0),
    ] {
        assert_eq!(target.fields.get(field).len(), count, "{}", field.name());
    }
    let catalog = decision_target_catalog(target);
    assert!(catalog.targeted && catalog.has_target_root_trigger && catalog.has_target_trigger);
    assert_eq!(catalog.explicit_targets, ["FRA", "BEL"]);
    assert!(catalog.target_arrays.is_empty() && catalog.state_filters.is_empty());
    assert_eq!(inventory.decisions[0].fields.get(Field::TimeoutEffect).len(), 1);
    assert!(inventory.categories.iter().any(|category| category.fields.get(Field::Allowed).len() == 1));
}

#[test]
fn selects_the_active_decision_without_silently_dropping_overridden_source_evidence() {
    let vanilla = file_in(
        "common/decisions/vanilla.txt",
        "political_actions = { shared = { cost = 10 complete_effect = { add_political_power = 1 } } }",
        RootKind::Game,
        0,
    );
    let modded = file("common/decisions/mod.txt", "political_actions = { shared = { cost = 20 complete_effect = { add_political_power = 2 } } }");
    let (mod_path, mod_hash, vanilla_path) = (modded.display_path.clone(), modded.sha256.clone(), vanilla.display_path.clone());
    scan!(result, "fixture-revision", vec![vanilla, modded]);
    let inventory = &result.inventory;
    assert_eq!(inventory.decisions.len(), 1);
    let shared = &inventory.decisions[0];
    assert_eq!((shared.id.as_str(), shared.path.as_str(), shared.source_hash.as_str()), ("shared", mod_path.as_str(), mod_hash.as_str()));
    let cost = shared.fields.get(Field::Cost)[0];
    assert!(matches!(&cost.value, hoi4_engine::symbol_index::reader::Value::Scalar(scalar) if scalar.value == "20"));
    assert_eq!(inventory.overrides.len(), 1);
    assert_eq!(
        (inventory.overrides[0].kind, inventory.overrides[0].id.as_str(), inventory.overrides[0].path.as_str()),
        ("decision", "shared", vanilla_path.as_str())
    );
}

// ---------------------------------------------------------------------------------------------
// gate, cost and lifecycle evaluation
// ---------------------------------------------------------------------------------------------

fn evaluation_files() -> Vec<ScannedFile> {
    vec![
        file("common/decisions/categories/actions.txt", "actions = { allowed = { original_tag = GER } visible = { has_country_flag = unlocked } }"),
        file(
            "common/decisions/actions.txt",
            "actions = {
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
        controlled_state_action = { state_trigger = any_controlled_state }
        european_state_action = { state_trigger = europe }
        untargeted_action = { state_trigger = no }
        invalid_allowed = { allowed = { FROM = { has_idea = ready } } }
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
        fund_without_payment = {
          custom_cost_trigger = { check_variable = { treasury = 10 compare = greater_than_or_equals } }
          custom_cost_text = treasury_cost
          complete_effect = { set_country_flag = plan_funded }
        }
        fund_twice = {
          custom_cost_trigger = { check_variable = { treasury = 10 } }
          complete_effect = {
            subtract_from_variable = { treasury = 10 }
            subtract_from_variable = { treasury = 10 }
          }
        }
        fund_engine_twice = {
          cost = 10
          complete_effect = { add_political_power = -10 }
        }
        timed_action = {
          visible = { has_country_flag = action_visible }
          cancel_if_not_visible = yes
          cancel_trigger = { has_country_flag = action_cancelled }
          remove_trigger = { has_country_flag = action_removed }
          days_remove = 30
          remove_effect = { set_country_flag = action_expired }
        }
        clock = {
          activation = { has_country_flag = mission_ready }
          visible = { always = no }
          days_mission_timeout = 30
          available = { has_country_flag = mission_complete }
          timeout_effect = { set_country_flag = failed }
          cancel_trigger = { has_country_flag = mission_cancelled }
          cancel_effect = { set_country_flag = cancellation_recorded }
        }
      }",
        ),
        file("common/script_constants/economy.txt", "economy = { decision_cost = 25 }"),
    ]
}

#[test]
fn uses_declared_owner_controller_and_continent_for_state_target_selection() {
    scan!(scan, "revision-one", evaluation_files());
    let actor = json!({ "id": "state_target", "actor": "GER", "state": {}, "scopes": { "FROM": { "id": "123", "type": "state", "state": { "owner": "GER", "controller": "FRA", "continent": "europe" } } } });
    let eligible = |id: &str, scenario: Value| gates(&scan, id, &self::scenario(scenario)).eligible;
    assert_eq!(eligible("owned_state_action", actor.clone()), TriState::True);
    assert_eq!(eligible("controlled_state_action", actor.clone()), TriState::False);
    assert_eq!(eligible("european_state_action", actor.clone()), TriState::True);
    assert_eq!(eligible("untargeted_action", json!({ "id": "untargeted", "actor": "GER", "state": {} })), TriState::True);
    let mut without_declared = actor.clone();
    without_declared["scopes"] = json!({ "FROM": { "id": "123", "type": "state", "state": {} } });
    assert_eq!(eligible("owned_state_action", without_declared), TriState::Unresolved);
    let mut without_type = actor.clone();
    without_type["scopes"] = json!({ "FROM": { "id": "123", "state": { "owner": "GER" } } });
    assert_eq!(eligible("owned_state_action", without_type), TriState::Unresolved);
    let mut wrong_scope = actor;
    wrong_scope["scopes"] = json!({ "FROM": { "id": "FRA", "type": "country", "state": { "has_idea": "ready" } } });
    assert_eq!(gates(&scan, "invalid_allowed", &scenario(wrong_scope)).decision_allowed.state, TriState::Unresolved);
}

#[test]
fn keeps_root_actor_and_from_target_separate_and_fails_closed_on_missing_target_state() {
    scan!(scan, "revision-one", evaluation_files());
    let base = json!({ "id": "france", "actor": "GER", "state": {}, "flags": ["unlocked"], "scopes": { "FROM": { "id": "FRA", "actor": "FRA", "type": "country", "state": { "has_idea": "ready" } } } });
    let eligible = gates(&scan, "pressure_target", &scenario(base.clone()));
    assert_eq!((eligible.actor.as_deref(), eligible.target.as_deref()), (Some("GER"), Some("FRA")));
    assert_eq!((eligible.eligible, eligible.visible, eligible.available), (TriState::True, Some(TriState::True), TriState::True));
    assert!(eligible.complete);
    let mut soviet = base.clone();
    soviet["scopes"] = json!({ "FROM": { "id": "SOV", "actor": "SOV", "type": "country", "state": { "has_idea": "ready" } } });
    assert_eq!(gates(&scan, "pressure_target", &scenario(soviet)).eligible, TriState::False);
    let mut no_scopes = base.clone();
    no_scopes["scopes"] = json!({});
    assert_eq!(gates(&scan, "pressure_target", &scenario(no_scopes)).eligible, TriState::Unresolved);
    let mut italy = base;
    italy["actor"] = json!("ITA");
    assert_eq!(gates(&scan, "pressure_target", &scenario(italy)).eligible, TriState::False);
}

#[test]
fn treats_mission_activation_and_completion_separately_from_ignored_mission_visibility() {
    scan!(scan, "revision-one", evaluation_files());
    let result = gates(&scan, "clock", &scenario(json!({ "id": "mission", "actor": "GER", "state": {}, "flags": ["mission_ready"], "closedFlags": true })));
    assert_eq!(result.kind, DecisionKind::Mission);
    assert_eq!(result.activation.as_ref().map(|activation| activation.state), Some(TriState::True));
    assert!(result.decision_visible.is_none());
    assert!(result.visible.is_none());
    assert_eq!(result.eligible, TriState::True);
    assert_eq!(result.available, TriState::False);
    assert!(result.complete);
}

#[test]
fn requires_a_state_binding_when_an_explicit_target_list_also_has_a_state_filter() {
    scan!(scan, "revision-one", evaluation_files());
    let base = json!({ "id": "state", "actor": "GER", "state": {}, "scopes": { "FROM": { "id": "123", "type": "state", "state": { "is_owned_by": "GER" } } } });
    assert_eq!(gates(&scan, "state_action", &scenario(base.clone())).eligible, TriState::True);
    let mut country = base.clone();
    country["scopes"] = json!({ "FROM": { "id": "123", "type": "country", "state": { "is_owned_by": "GER" } } });
    assert_eq!(gates(&scan, "state_action", &scenario(country)).eligible, TriState::False);
    let unknown_actor = gates(&scan, "state_action", &scenario(json!({ "id": "state", "state": {}, "scopes": base["scopes"].clone() })));
    assert_eq!(unknown_actor.target_trigger.state, TriState::Unresolved);
    assert!(!unknown_actor.complete);
}

#[test]
fn separates_engine_political_power_payment_from_custom_affordability_and_effect_payment() {
    scan!(scan, "revision-one", evaluation_files());
    let costs = scenario(json!({ "id": "costs", "actor": "GER", "state": { "political_power": 30, "treasury": 20 } }));
    let fund_plan = inspect_decision_cost(&scan, decision(&scan, "fund_plan"), &costs);
    assert_eq!(fund_plan.kind, CostKind::EnginePoliticalPower);
    assert_eq!(fund_plan.expression.as_deref(), Some("constant:economy.decision_cost"));
    assert_eq!((fund_plan.amount, fund_plan.affordable), (Some(25.0), TriState::True));
    assert!(fund_plan.payment_effects.is_empty());
    let poor = scenario(json!({ "id": "costs", "actor": "GER", "state": { "political_power": 20, "treasury": 20 } }));
    assert_eq!(inspect_decision_cost(&scan, decision(&scan, "fund_plan"), &poor).affordable, TriState::False);

    let custom = inspect_decision_cost(&scan, decision(&scan, "fund_custom"), &costs);
    assert_eq!(custom.kind, CostKind::Custom);
    assert_eq!(custom.expression.as_deref(), Some("treasury_cost"));
    assert_eq!(custom.affordable, TriState::True);
    assert_eq!(custom.payment_effects.len(), 1);
    let payment = &custom.payment_effects[0];
    assert_eq!((payment.resource.as_str(), payment.amount, payment.operation), ("variable.treasury", Some(10.0), "subtract"));
    assert!(custom.unresolved.is_empty());

    let without = inspect_decision_cost(&scan, decision(&scan, "fund_without_payment"), &costs);
    assert!(without.unresolved.iter().any(|finding| finding.code == "DECISION_COST_UNRESOLVED"));

    let duplicate = inspect_decision_cost(&scan, decision(&scan, "fund_twice"), &costs);
    assert_eq!(duplicate.payment_effects.len(), 2);
    assert!(duplicate.unresolved.iter().any(|finding| finding.message.contains("Multiple direct payments")));

    let engine_duplicate = inspect_decision_cost(&scan, decision(&scan, "fund_engine_twice"), &costs);
    assert_eq!(engine_duplicate.payment_effects.len(), 1);
    let deduction = &engine_duplicate.payment_effects[0];
    assert_eq!((deduction.resource.as_str(), deduction.amount, deduction.operation), ("political_power", Some(10.0), "subtract"));
    assert!(engine_duplicate.unresolved.iter().any(|finding| finding.message.contains("also has")));
}

#[test]
fn reports_cooldown_indefinite_removal_and_each_mission_outcome_path_without_executing_them() {
    scan!(scan, "revision-one", evaluation_files());
    let base = json!({ "id": "lifecycle", "actor": "GER", "state": {}, "closedFlags": true });
    let lifecycle = |id: &str, scenario_value: Value| inspect_decision_lifecycle(&scan, decision(&scan, id), &scenario(scenario_value));

    let plan = lifecycle("fund_plan", base.clone());
    assert_eq!(plan.kind, DecisionKind::Decision);
    assert_eq!(plan.fire_only_once, Some(false));
    assert_eq!(plan.cooldown.as_ref().map(|d| (d.expression.as_deref(), d.days)), Some((Some("60"), Some(60.0))));
    assert_eq!(plan.removal.as_ref().map(|d| (d.expression.as_deref(), d.days)), Some((Some("-1"), Some(-1.0))));
    assert!(plan.has_completion_effect);
    assert!(plan.unresolved.is_empty());

    let clock = lifecycle("clock", base.clone());
    assert_eq!(clock.kind, DecisionKind::Mission);
    assert_eq!(clock.selectable_mission, Some(false));
    assert_eq!(clock.mission_timeout.as_ref().map(|d| (d.expression.as_deref(), d.days)), Some((Some("30"), Some(30.0))));
    assert!(
        clock.has_activation && clock.has_cancellation_trigger && clock.has_cancellation_effect && clock.has_timeout_effect && clock.ignored_mission_visible
    );
    let trigger = clock.cancellation_trigger.as_ref().expect("cancel trigger");
    assert_eq!(trigger.state, TriState::False);
    assert!(trigger.unresolved.is_empty());
    assert_eq!(clock.cancellation_trigger_state, TriState::False);
    assert!(clock.unresolved.is_empty());

    let timed = lifecycle("timed_action", base.clone());
    assert_eq!(timed.removal_trigger.as_ref().map(|t| t.state), Some(TriState::False));
    assert_eq!(timed.cancellation_trigger.as_ref().map(|t| t.state), Some(TriState::False));
    assert_eq!(timed.cancel_if_not_visible, Some(true));
    assert_eq!(timed.visibility_cancellation, Some(TriState::True));
    assert_eq!(timed.cancellation_trigger_state, TriState::True);
    assert!(timed.unresolved.is_empty());

    let mut flagged = base;
    flagged["flags"] = json!(["action_visible", "action_removed"]);
    let timed = lifecycle("timed_action", flagged);
    assert_eq!(timed.removal_trigger.as_ref().map(|t| t.state), Some(TriState::True));
    assert_eq!(timed.cancellation_trigger.as_ref().map(|t| t.state), Some(TriState::False));
    assert_eq!(timed.visibility_cancellation, Some(TriState::False));
    assert_eq!(timed.cancellation_trigger_state, TriState::False);
}

#[test]
fn lifecycle_findings_name_repeated_fields_unsupported_durations_and_mission_misuse() {
    scan!(
        scan,
        "r",
        vec![file(
            "common/decisions/a.txt",
            "cat = {
          repeated = { fire_only_once = yes fire_only_once = no days_re_enable = 1.5 days_remove = -2 }
          odd_boolean = { fire_only_once = maybe cancel_if_not_visible = maybe }
          stray_timeout = { timeout_effect = { } }
          mission_cancel = { days_mission_timeout = 5 cancel_if_not_visible = yes }
        }"
        )]
    );
    let scenario = scenario(json!({ "id": "s", "actor": "GER", "state": {}, "closedFlags": true }));
    let repeated = inspect_decision_lifecycle(&scan, decision(&scan, "repeated"), &scenario).unresolved;
    assert_eq!(
        repeated,
        ["fire_only_once is repeated or not a recognized Boolean", "days_re_enable is not a supported day count", "days_remove is not a supported day count"]
    );
    let odd = inspect_decision_lifecycle(&scan, decision(&scan, "odd_boolean"), &scenario);
    assert_eq!(odd.fire_only_once, None);
    assert_eq!(odd.unresolved, ["fire_only_once is repeated or not a recognized Boolean", "cancel_if_not_visible is repeated or not a recognized Boolean"]);
    assert_eq!(inspect_decision_lifecycle(&scan, decision(&scan, "stray_timeout"), &scenario).unresolved, ["A non-mission declares timeout_effect"]);
    let mission = inspect_decision_lifecycle(&scan, decision(&scan, "mission_cancel"), &scenario);
    assert_eq!(mission.unresolved, ["cancel_if_not_visible on a mission has unsupported visibility semantics"]);
    assert!(mission.visibility_cancellation.is_none());
}

#[test]
fn repeated_gate_blocks_and_category_fragments_are_unresolved_not_guessed() {
    scan!(
        scan,
        "r",
        vec![
            file("common/decisions/categories/a.txt", "cat = { allowed = { always = yes } }"),
            file("common/decisions/categories/b.txt", "cat = { allowed = { always = yes } }"),
            file("common/decisions/d.txt", "cat = { twice = { available = { always = yes } available = { always = yes } } scalar = { available = yes } }"),
        ]
    );
    let scenario = scenario(json!({ "id": "s", "actor": "GER", "state": {}, "closedFlags": true }));
    let twice = gates(&scan, "twice", &scenario);
    assert_eq!(twice.category_allowed.state, TriState::Unresolved);
    assert!(twice.category_allowed.unresolved[0].message.contains("Multiple active category fragments define allowed"));
    assert_eq!(twice.decision_available.state, TriState::Unresolved);
    assert!(twice.decision_available.unresolved[0].message.starts_with("Multiple available blocks in mod:common/decisions/d.txt"));
    assert!(!twice.complete);
    let scalar = gates(&scan, "scalar", &scenario);
    assert_eq!(scalar.decision_available.state, TriState::Unresolved);
    assert_eq!(scalar.decision_available.unresolved[0].message, "available is not a trigger block");
}

#[test]
fn serialises_a_scenario_inspection_with_the_typescript_field_names() {
    scan!(scan, "revision-one", evaluation_files());
    let inspection =
        crate::comparison::inspect_decision_scenario(&scan, "fund_plan", &scenario(json!({ "id": "s", "actor": "GER", "state": { "political_power": 30 } })))
            .expect("found");
    let value = serde_json::to_value(&inspection).unwrap();
    for key in ["targeting", "gates", "cost", "lifecycle"] {
        assert!(value.get(key).is_some(), "{key}");
    }
    let gates = &value["gates"];
    assert_eq!(gates["sourceRevision"], "revision-one");
    assert_eq!(gates["decisionVisible"]["state"], "true");
    assert!(gates["activation"].is_null());
    assert!(gates["visible"].is_string());
    assert_eq!(value["cost"]["kind"], "engine_political_power");
    assert_eq!(value["cost"]["amount"], 25.0);
    assert!(value["lifecycle"]["selectableMission"].is_null());
    assert!(crate::comparison::inspect_decision_scenario(&scan, "missing", &scenario(json!({ "id": "s", "state": {} }))).is_none());
}

// ---------------------------------------------------------------------------------------------
// comparison
// ---------------------------------------------------------------------------------------------

const POLICY: &str = "common/decisions/policy.txt";
const SOURCE_BEFORE: &str = "policy = { fund = {
  available = { has_country_flag = approved }
  cost = 10
  days_re_enable = 7
  complete_effect = { set_country_flag = funded }
} }";
const SOURCE_AFTER: &str = "policy = { fund = {
  available = { has_country_flag = ready }
  cost = 20
  days_re_enable = 14
  complete_effect = { set_country_flag = funded }
} }";

fn comparison_scenarios() -> Vec<Scenario> {
    vec![
        scenario(json!({ "id": "approved_actor", "actor": "AAA", "state": { "political_power": 15 }, "flags": ["approved"], "closedFlags": true })),
        scenario(json!({ "id": "ready_actor", "actor": "BBB", "state": { "political_power": 25 }, "flags": ["ready"], "closedFlags": true })),
    ]
}

#[test]
fn attributes_gate_affordability_and_lifecycle_changes_per_actor() {
    scan!(before, "decision-baseline", vec![file(POLICY, SOURCE_BEFORE)]);
    scan!(after, "decision-proposal", vec![file(POLICY, SOURCE_AFTER)]);
    let comparison = compare_decision_scenarios(&before, &after, "fund", &comparison_scenarios()).unwrap();
    assert_eq!((comparison.before_revision.as_str(), comparison.after_revision.as_str()), ("decision-baseline", "decision-proposal"));
    let first = &comparison.cases[0];
    assert_eq!(first.scenario_id, "approved_actor");
    let (b, a) = (first.before.as_ref().unwrap(), first.after.as_ref().unwrap());
    assert_eq!((b.gates.available, b.cost.affordable), (TriState::True, TriState::True));
    assert_eq!((a.gates.available, a.cost.affordable), (TriState::False, TriState::False));
    assert_eq!(first.changed, ["decision_available", "available", "cost_amount", "affordable", "lifecycle"]);
    let second = &comparison.cases[1];
    assert_eq!(second.before.as_ref().unwrap().gates.available, TriState::False);
    assert_eq!(second.after.as_ref().unwrap().gates.available, TriState::True);
    assert!(comparison.complete);
}

#[test]
fn an_unchanged_proposal_changes_nothing() {
    scan!(before, "a", vec![file(POLICY, SOURCE_BEFORE)]);
    scan!(after, "b", vec![file(POLICY, SOURCE_BEFORE)]);
    let comparison = compare_decision_scenarios(&before, &after, "fund", &comparison_scenarios()).unwrap();
    assert!(comparison.cases.iter().all(|case| case.changed.is_empty()));
}

#[test]
fn reports_a_removed_decision_as_a_definition_change() {
    scan!(before, "decision-baseline", vec![file(POLICY, SOURCE_BEFORE)]);
    scan!(after, "decision-proposal", Vec::new());
    let comparison = compare_decision_scenarios(&before, &after, "fund", &comparison_scenarios()[..1]).unwrap();
    assert!(comparison.cases[0].before.is_some());
    assert!(comparison.cases[0].after.is_none());
    assert_eq!(comparison.cases[0].changed, ["definition"]);
}

#[test]
fn an_incomplete_snapshot_or_an_absent_decision_makes_the_comparison_incomplete() {
    scan!(before, "a", vec![file(POLICY, SOURCE_BEFORE)]);
    scan!(missing, "b", Vec::new());
    // The decision is absent on both sides: no evidence either way.
    let comparison = compare_decision_scenarios(&missing, &missing, "fund", &comparison_scenarios()[..1]).unwrap();
    assert!(!comparison.complete);
    // One side absent still compares as a definition change and stays complete.
    assert!(compare_decision_scenarios(&before, &missing, "fund", &comparison_scenarios()[..1]).unwrap().complete);
    let store = TextStore::new(vec![file(POLICY, SOURCE_BEFORE)]);
    let corpus = Corpus::new(&store);
    let partial = Snapshot::build(&SnapshotFacts { revision: "c", complete: false, skipped_source_count: 1 }, &corpus).unwrap();
    assert!(!compare_decision_scenarios(&before, &partial, "fund", &comparison_scenarios()[..1]).unwrap().complete);
}

#[test]
fn the_comparison_checks_its_arguments() {
    scan!(before, "a", vec![file(POLICY, SOURCE_BEFORE)]);
    let scenarios = comparison_scenarios();
    assert!(compare_decision_scenarios(&before, &before, "fund", &[]).unwrap_err().message.contains("1-64"));
    let many: Vec<Scenario> = (0..65).map(|i| scenario(json!({ "id": format!("s{i}"), "state": {} }))).collect();
    assert!(compare_decision_scenarios(&before, &before, "fund", &many).unwrap_err().message.contains("1-64"));
    assert!(compare_decision_scenarios(&before, &before, "", &scenarios).unwrap_err().message.contains("identifier"));
    assert!(compare_decision_scenarios(&before, &before, &"x".repeat(513), &scenarios).unwrap_err().message.contains("identifier"));
    let twice = vec![scenarios[0].clone(), scenarios[0].clone()];
    assert!(compare_decision_scenarios(&before, &before, "fund", &twice).unwrap_err().message.contains("Duplicate decision scenario: approved_actor"));
}

// ---------------------------------------------------------------------------------------------
// service
// ---------------------------------------------------------------------------------------------

const SERVICE_SOURCE: &str = "policy = { fund = {
\tavailable = { has_country_flag = approved }
\tcost = 10
\tdays_re_enable = 7
\tcomplete_effect = { set_country_flag = funded }
} }";

fn input(revision: &str, files: Vec<ScannedFile>) -> SnapshotInput {
    SnapshotInput { workspace_id: Some("fixture".into()), revision: revision.into(), complete: true, skipped_source_count: 0, files }
}

fn request(mode: Mode, id: Option<&str>, scenarios: Vec<Scenario>) -> InspectRequest {
    InspectRequest {
        mode,
        id: id.map(String::from),
        scenarios,
        baseline: input("baseline", vec![file(POLICY, SERVICE_SOURCE)]),
        proposed: None,
        expected_revision: None,
    }
}

fn approved() -> Scenario {
    scenario(json!({ "id": "approved_actor", "actor": "AAA", "state": { "political_power": 15 }, "flags": ["approved"], "closedFlags": true }))
}

#[test]
fn inventories_decisions_and_narrows_to_a_category_or_a_decision() {
    let all = inspect(&request(Mode::Inventory, None, Vec::new())).unwrap();
    assert_eq!((all.decisions, all.categories, all.overrides), (1, 1, 0));
    assert!(all.source_complete && all.files_scanned.is_none() && all.decision_ids.is_none());
    assert_eq!(all.analysis["decisions"][0]["id"], "fund");
    assert_eq!(all.analysis["decisions"][0]["fields"], json!({ "available": 1, "cost": 1, "days_re_enable": 1, "complete_effect": 1 }));
    assert_eq!(all.analysis["decisions"][0]["targeting"]["targeted"], false);
    assert_eq!(all.analysis["categories"][0]["path"], "mod:common/decisions/policy.txt");
    assert_eq!(all.analysis["decisions"][0]["location"]["symbol"], "fund");
    // An id narrows the inventory to that category or decision (#59).
    for id in ["policy", "fund"] {
        let scoped = inspect(&request(Mode::Inventory, Some(id), Vec::new())).unwrap();
        assert_eq!((scoped.decisions, scoped.categories), (1, 1), "{id}");
        assert_eq!(scoped.decision_ids, Some(vec!["fund".to_string()]));
        assert_eq!(scoped.decision_ids_truncated, Some(false));
    }
}

#[test]
fn a_scoped_inventory_lists_at_most_64_decision_ids() {
    let body: String = (0..70).map(|i| format!("d{i:02} = {{ cost = 1 }} ")).collect();
    let mut asked = request(Mode::Inventory, Some("many"), Vec::new());
    asked.baseline = input("baseline", vec![file(POLICY, &format!("many = {{ {body} }}"))]);
    let scoped = inspect(&asked).unwrap();
    assert_eq!(scoped.decisions, 70);
    assert_eq!(scoped.decision_ids.as_ref().map(Vec::len), Some(64));
    assert_eq!(scoped.decision_ids_truncated, Some(true));
}

#[test]
fn an_unknown_scope_is_not_found_with_close_names() {
    let refusal = inspect(&request(Mode::Inventory, Some("polcy"), Vec::new())).unwrap_err();
    assert_eq!(refusal.code, "DECISION_NOT_FOUND");
    let details = refusal.details.expect("details");
    assert!(details["suggestions"].as_array().unwrap().contains(&json!("policy")));
    assert_eq!(details["scanComplete"], true);
    assert!(refusal.message.starts_with("No decision or decision category polcy is defined; did you mean "));
    let mut incomplete = request(Mode::Inventory, Some("polcy"), Vec::new());
    incomplete.baseline.complete = false;
    let message = inspect(&incomplete).unwrap_err().message;
    assert!(message.contains(" is defined in the scanned files (the scan is incomplete); did you mean "), "{message}");
}

#[test]
fn answers_an_unknown_decision_with_not_found_and_close_names() {
    let refusal = inspect(&request(Mode::Inspect, Some("fnd"), vec![scenario(json!({ "id": "base", "actor": "AAA", "state": {} }))])).unwrap_err();
    assert_eq!(refusal.code, "DECISION_NOT_FOUND");
    assert!(refusal.message.contains("fnd"));
    assert_eq!(refusal.details.expect("details")["suggestions"], json!(["fund"]));
    // A category name is not a decision: inspect does not accept it.
    assert_eq!(inspect(&request(Mode::Inspect, Some("policy"), vec![approved()])).unwrap_err().code, "DECISION_NOT_FOUND");
}

#[test]
fn inspects_a_decision_under_declared_scenarios() {
    let mut asked = request(Mode::Inspect, Some("fund"), vec![approved()]);
    asked.expected_revision = Some("baseline".into());
    let inspected = inspect(&asked).unwrap();
    assert!(inspected.source_complete);
    // An inspection lists the decision's own file only (#66).
    assert_eq!(inspected.files_scanned, Some(vec!["mod:common/decisions/policy.txt".to_string()]));
    assert_eq!(
        inspected.outcomes,
        Some(vec![json!({ "scenarioId": "approved_actor", "found": true, "eligible": "true", "visible": "true", "available": "true" })])
    );
    assert_eq!(inspected.analysis[0]["scenarioId"], "approved_actor");
    assert_eq!(inspected.analysis[0]["inspection"]["gates"]["available"], "true");
}

#[test]
fn an_ai_weight_in_the_source_does_not_change_the_gate_outcome() {
    let mut asked = request(Mode::Inspect, Some("fund"), vec![approved()]);
    asked.baseline = input("baseline", vec![file(POLICY, &SERVICE_SOURCE.replace("cost = 10", "cost = 10\n\tai_will_do = { base = 5 }"))]);
    let inspected = inspect(&asked).unwrap();
    assert!(inspected.source_complete);
    assert_eq!(inspected.outcomes.unwrap()[0]["available"], "true");
}

#[test]
fn only_the_first_16_outcomes_and_5_findings_are_listed() {
    let scenarios: Vec<Scenario> = (0..20).map(|i| scenario(json!({ "id": format!("s{i}"), "actor": "AAA", "state": {} }))).collect();
    let inspected = inspect(&request(Mode::Inspect, Some("fund"), scenarios)).unwrap();
    assert_eq!(inspected.outcomes.as_ref().map(Vec::len), Some(16));
    assert_eq!(inspected.analysis.as_array().map(Vec::len), Some(20));
    // The scenarios declare no political power and the flag catalog is open: not complete.
    assert!(!inspected.source_complete);
}

#[test]
fn compares_a_proposal_without_touching_the_baseline() {
    let mut asked = request(Mode::Compare, Some("fund"), vec![approved()]);
    asked.proposed = Some(input("proposal", vec![file(POLICY, &SERVICE_SOURCE.replace("cost = 10", "cost = 20"))]));
    let compared = inspect(&asked).unwrap();
    assert!(compared.source_complete);
    assert_eq!(compared.analysis["beforeRevision"], "baseline");
    assert_eq!(compared.analysis["afterRevision"], "proposal");
    assert!(compared.analysis["cases"][0]["changed"].as_array().unwrap().contains(&json!("cost_amount")));
    assert!(compared.outcomes.is_none());
    assert_eq!(compared.files_scanned, Some(vec!["mod:common/decisions/policy.txt".to_string()]));
}

#[test]
fn a_stale_revision_is_refused() {
    let mut asked = request(Mode::Inventory, None, Vec::new());
    asked.expected_revision = Some("0".repeat(64));
    let refusal = inspect(&asked).unwrap_err();
    assert_eq!(refusal.code, "DECISION_SOURCE_STALE");
    let details = refusal.details.expect("details");
    assert_eq!((details["expectedRevision"].as_str(), details["observedRevision"].as_str()), (Some("0".repeat(64).as_str()), Some("baseline")));
}

#[test]
fn each_mode_checks_its_arguments_in_the_service_order() {
    assert_eq!(inspect(&request(Mode::Inspect, None, vec![approved()])).unwrap_err().code, "DECISION_ID_REQUIRED");
    assert_eq!(inspect(&request(Mode::Compare, None, Vec::new())).unwrap_err().code, "DECISION_ID_REQUIRED");
    assert_eq!(inspect(&request(Mode::Inspect, Some("fund"), Vec::new())).unwrap_err().code, "DECISION_SCENARIOS_REQUIRED");
    assert_eq!(inspect(&request(Mode::Compare, Some("fund"), vec![approved()])).unwrap_err().code, "DECISION_PROPOSAL_REQUIRED");
    let mut proposal = request(Mode::Inspect, Some("fund"), vec![approved()]);
    proposal.proposed = Some(input("proposal", Vec::new()));
    assert_eq!(inspect(&proposal).unwrap_err().code, "DECISION_PROPOSAL_MODE");
    let mut inventory = request(Mode::Inventory, None, Vec::new());
    inventory.proposed = Some(input("proposal", Vec::new()));
    assert_eq!(inspect(&inventory).unwrap_err().code, "DECISION_PROPOSAL_MODE");
    let mut crossing = request(Mode::Compare, Some("fund"), vec![approved()]);
    let mut other = input("proposal", Vec::new());
    other.workspace_id = Some("other".into());
    crossing.proposed = Some(other);
    assert!(inspect(&crossing).unwrap_err().message.contains("workspace"));
}

#[test]
fn a_changed_file_is_refused_instead_of_analysed() {
    let mut asked = request(Mode::Inventory, None, Vec::new());
    asked.baseline.files[0].sha256 = "0".repeat(64);
    assert_eq!(inspect(&asked).unwrap_err().code, "DECISION_SOURCE_UNREADABLE");
}

#[test]
fn the_scenario_mapping_keeps_only_the_condition_fields() {
    let probability = scenario(json!({
        "id": "p", "label": "L", "prevalence": 0.5, "actor": "GER", "date": "1936.1.1", "controls": { "a": "b" },
        "state": { "x": 1 }, "flags": ["f"], "globalFlags": ["g"], "eventTargets": { "t": "GER" },
        "scopes": { "FROM": { "id": "FRA", "type": "country", "actor": "FRA", "state": {}, "flags": ["q"], "eventTargets": {}, "weight": 2 } },
        "candidateOverrides": { "d": true }, "closedFlags": false
    }));
    let mapped = crate::service::condition_scenario(&probability);
    assert_eq!(mapped.label, None);
    assert_eq!(mapped.prevalence, None);
    assert_eq!(mapped.controls, None);
    assert_eq!(mapped.global_flags, None);
    assert_eq!((mapped.actor.as_deref(), mapped.date.as_deref(), mapped.closed_flags), (Some("GER"), Some("1936.1.1"), Some(false)));
    assert_eq!(mapped.scopes, probability.scopes);
    assert_eq!(mapped.candidate_overrides, probability.candidate_overrides);
}
