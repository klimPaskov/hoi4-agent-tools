//! Tests of `custom_pool.rs`, ported from the declared dynamic pool cases of
//! `tests/integration/mcp-probability-workflow.test.ts` ("evaluates and compares complete declared
//! dynamic candidate pools") and `tests/integration/job-operations-inprocess.test.ts` (declared
//! weighted-pool inspection and evaluation), on synthetic manifests.

use serde_json::{Value, json};

use super::*;
use crate::model::{CustomWeightedPoolManifest, Scenario, ScenarioSet};

fn manifest(value: Value) -> CustomWeightedPoolManifest {
    serde_json::from_value(value).expect("a manifest of the declared shape")
}

fn scenario_set(scenarios: Value) -> ScenarioSet {
    serde_json::from_value(json!({ "schemaVersion": "1.0", "id": "set", "scenarios": scenarios })).expect("a scenario set of the declared shape")
}

fn owner_actions(second_weight: f64) -> CustomWeightedPoolManifest {
    manifest(json!({
        "schemaVersion": "1.0", "id": "owner-action-pool",
        "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "state": { "reserve_weight": 3 },
        "candidates": [
            { "id": "advisor", "weight": "state.reserve_weight", "eligibleWhen": "state.can_advise == true" },
            { "id": "law", "weight": second_weight, "eligibleWhen": "state.can_change_law == true" },
            { "id": "command", "weight": 2, "eligibleWhen": "state.at_war == true" }
        ],
        "transitions": []
    }))
}

fn run(pool: &CustomWeightedPoolManifest, scenarios: Value) -> Vec<ScenarioAnalysis> {
    let surface = custom_surface(pool, "revision", "hash");
    custom_pool_scenarios(&surface, pool, &scenario_set(scenarios)).expect("the pool evaluates")
}

fn probabilities(analysis: &ScenarioAnalysis) -> Vec<(String, f64)> {
    analysis.candidates.iter().map(|candidate| (candidate.id.clone(), candidate.conditional_probability.flatten().expect("a probability"))).collect()
}

fn ranks(analysis: &ScenarioAnalysis) -> Vec<Option<f64>> {
    analysis.candidates.iter().map(|candidate| candidate.rank.expect("a rank field")).collect()
}

#[test]
fn the_surface_has_a_candidate_per_declaration_with_manifest_provenance() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "pool", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1.5, "category": "major", "oneTime": true }, { "id": "b", "weight": "state.x * 2" }], "transitions": []
    }));
    let surface = custom_surface(&pool, "rev-1", "abc");
    assert_eq!((surface.id.as_str(), surface.pool_complete, surface.source_revision.as_str(), surface.source_hash.as_str()), ("pool", true, "rev-1", "abc"));
    assert!(surface.files_scanned.is_empty() && surface.unsupported.is_empty());
    assert_eq!(surface.adapter.id, AdapterId::CustomWeightedPool);
    let [first, second] = &surface.candidates[..] else { panic!("two candidates") };
    assert_eq!((first.default_value.as_str(), first.value_expression.as_deref(), first.source_kind.as_str()), ("1.5", Some("1.5"), "custom_pool_candidate"));
    assert_eq!((second.default_value.as_str(), second.value_expression.as_deref()), ("state.x * 2", Some("state.x * 2")));
    assert_eq!(first.adapter_id, AdapterId::CustomWeightedPool);
    assert!(first.weight_block.is_none() && first.eligibility_block.is_none() && first.document.is_none() && first.parent_random_pools.is_none());
    assert_eq!(serde_json::to_value(&first.metadata).unwrap(), json!({ "category": "major", "oneTime": true }));
    assert_eq!(serde_json::to_value(&second.metadata).unwrap(), json!({ "oneTime": false }));
    assert_eq!(
        serde_json::to_value(&first.provenance).unwrap(),
        json!([{ "path": "manifest:pool", "rootKind": "fixture", "loadOrder": 0, "sourceHash": "abc", "symbol": "a" }])
    );
}

#[test]
fn a_number_weight_is_written_as_javascript_writes_it() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "pool", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1000 }, { "id": "b", "weight": 0.25 }, { "id": "c", "weight": 1e21 }], "transitions": []
    }));
    let defaults: Vec<String> = custom_surface(&pool, "r", "h").candidates.iter().map(|candidate| candidate.default_value.clone()).collect();
    assert_eq!(defaults, vec!["1000", "0.25", "1e+21"]);
}

#[test]
fn the_manifest_hash_follows_the_canonical_content() {
    let one = owner_actions(5.0);
    assert_eq!(manifest_hash(&one), manifest_hash(&owner_actions(5.0)));
    assert_ne!(manifest_hash(&one), manifest_hash(&owner_actions(6.0)));
    assert_eq!(manifest_hash(&one).len(), 64);
}

#[test]
fn evaluates_the_owner_action_pool_in_each_scenario() {
    let pool = owner_actions(5.0);
    let analyses = run(
        &pool,
        json!([
            { "id": "all-valid", "state": { "can_advise": true, "can_change_law": true, "at_war": true } },
            { "id": "peace", "label": "At peace", "prevalence": 0.25, "state": { "can_advise": true, "can_change_law": true, "at_war": false } }
        ]),
    );
    let [all_valid, peace] = &analyses[..] else { panic!("two scenarios") };
    assert!(all_valid.pool_complete && peace.pool_complete);
    assert_eq!(all_valid.support_level, SupportLevel::Exact);
    assert_eq!(probabilities(all_valid), vec![("advisor".to_string(), 0.3), ("law".to_string(), 0.5), ("command".to_string(), 0.2)]);
    assert_eq!(ranks(all_valid), vec![Some(2.0), Some(1.0), Some(3.0)]);
    assert_eq!(all_valid.pool_total.as_ref().unwrap().0.to_decimal(18), "10");
    assert_eq!(all_valid.summary.top_outcomes, vec!["law", "advisor", "command"]);
    assert_eq!(all_valid.summary.bottom_eligible_outcomes, vec!["law", "advisor", "command"]);
    assert!(
        all_valid.summary.impossible_outcomes.is_empty() && all_valid.summary.unresolved_outcomes.is_empty() && all_valid.summary.dominant_factors.is_empty()
    );
    assert_eq!((peace.label.as_deref(), peace.prevalence), (Some("At peace"), Some(0.25)));
    assert_eq!(probabilities(peace), vec![("advisor".to_string(), 0.375), ("law".to_string(), 0.625), ("command".to_string(), 0.0)]);
    assert_eq!(ranks(peace), vec![Some(2.0), Some(1.0), None]);
    assert_eq!(peace.candidates[2].eligibility, TriState::False);
    assert_eq!(peace.summary.top_outcomes, vec!["law", "advisor"]);
    assert_eq!(peace.summary.bottom_eligible_outcomes, vec!["law", "advisor"]);
    assert_eq!(peace.summary.impossible_outcomes, vec!["command"]);
    assert_eq!(peace.pool_total.as_ref().unwrap().0.to_decimal(18), "8");
}

#[test]
fn candidate_analyses_carry_exact_values_and_the_manifest_provenance() {
    let pool = owner_actions(5.0);
    let analyses = run(&pool, json!([{ "id": "peace", "state": { "can_advise": true, "can_change_law": true, "at_war": false } }]));
    let value = serde_json::to_value(&analyses[0]).unwrap();
    let advisor = &value["candidates"][0];
    assert_eq!(advisor["id"], json!("advisor"));
    assert_eq!(advisor["rawValue"]["decimal"], json!("3"));
    assert_eq!(advisor["exactConditionalProbability"]["numerator"], json!("3"));
    assert_eq!(advisor["exactConditionalProbability"]["denominator"], json!("8"));
    assert_eq!(advisor["conditionalProbability"], json!(0.375));
    assert_eq!(advisor["rank"], json!(2.0));
    assert_eq!(advisor["trace"], json!([]));
    assert_eq!(advisor["unresolved"], json!([]));
    assert_eq!(advisor["supportLevel"], json!("exact"));
    assert_eq!(advisor["provenance"][0]["path"], json!("manifest:owner-action-pool"));
    let command = &value["candidates"][2];
    assert_eq!(command["rank"], Value::Null);
    assert_eq!(command["eligibility"], json!("false"));
    assert_eq!(command["exactConditionalProbability"]["decimal"], json!("0"));
    assert!(value["candidates"][0].get("pathProbability").is_none());
    assert_eq!(value["poolTotal"]["decimal"], json!("8"));
    assert_eq!(value["poolComplete"], json!(true));
    assert!(value.get("label").is_none() && value.get("prevalence").is_none());
}

#[test]
fn a_scenario_value_overrides_the_manifest_state_that_sets_a_weight() {
    let pool = owner_actions(5.0);
    let analyses = run(&pool, json!([{ "id": "heavy", "state": { "reserve_weight": 7, "can_advise": true, "can_change_law": true, "at_war": false } }]));
    assert_eq!(analyses[0].candidates[0].raw_value.clone().unwrap().unwrap().0.to_decimal(18), "7");
    assert_eq!(probabilities(&analyses[0])[0].1, 7.0 / 12.0);
}

#[test]
fn an_unresolved_eligibility_makes_the_candidate_and_the_scenario_unsupported() {
    let pool = owner_actions(5.0);
    let analyses = run(&pool, json!([{ "id": "partial", "state": { "can_advise": true, "can_change_law": true } }]));
    let analysis = &analyses[0];
    assert_eq!(analysis.support_level, SupportLevel::Unsupported);
    assert_eq!(analysis.unresolved.len(), 1);
    assert_eq!((analysis.unresolved[0].code.as_str(), analysis.unresolved[0].candidate_id.as_deref()), ("SEQUENCE_ELIGIBILITY_UNRESOLVED", Some("command")));
    let supports: Vec<SupportLevel> = analysis.candidates.iter().map(|candidate| candidate.support_level).collect();
    assert_eq!(supports, vec![SupportLevel::Exact, SupportLevel::Exact, SupportLevel::Unsupported]);
    assert_eq!(analysis.candidates[2].unresolved.len(), 1);
    assert!(analysis.candidates[0].unresolved.is_empty());
    assert_eq!(analysis.summary.unresolved_outcomes, vec!["command"]);
    assert_eq!(analysis.candidates[2].eligibility, TriState::False);
}

#[test]
fn an_independent_pool_reports_each_chance_clamped_to_one() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "chances", "selection": { "mode": "independent_chances", "cadence": "daily" },
        "candidates": [{ "id": "coin", "weight": 50 }, { "id": "sure", "weight": 250 }, { "id": "off", "weight": 0 }, { "id": "third", "weight": "100 / 3" }], "transitions": []
    }));
    let analyses = run(&pool, json!([{ "id": "baseline", "state": {} }]));
    let analysis = &analyses[0];
    assert_eq!(probabilities(analysis).iter().map(|(_, probability)| *probability).collect::<Vec<f64>>(), vec![0.5, 1.0, 0.0, 100.0 / 3.0 / 100.0]);
    let exact: Vec<String> = analysis
        .candidates
        .iter()
        .map(|candidate| candidate.exact_conditional_probability.as_ref().map_or("none".to_string(), |value| value.0.to_decimal(18)))
        .collect();
    assert_eq!(exact[..3], ["0.5", "1", "0"]);
    assert_eq!(analysis.candidates[1].exact_conditional_probability.as_ref().unwrap().0, Rational::one());
    // The chances do not sum to one, and the pool total is the sum of the eligible weights.
    assert_eq!(analysis.pool_total.as_ref().unwrap().0.to_decimal(5), "333.33333");
    assert_eq!(ranks(analysis), vec![Some(2.0), Some(1.0), None, Some(3.0)]);
}

#[test]
fn equal_probabilities_rank_by_utf16_code_units() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "ties", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "b", "weight": 1 }, { "id": "a", "weight": 1 }, { "id": "B", "weight": 1 }, { "id": "\u{1F600}", "weight": 1 }, { "id": "\u{FF21}", "weight": 1 }], "transitions": []
    }));
    let analyses = run(&pool, json!([{ "id": "baseline", "state": {} }]));
    // Code units: "B" < "a" < "b" < U+1F600 (the surrogate pair starts at 0xD83D) < U+FF21.
    assert_eq!(ranks(&analyses[0]), vec![Some(3.0), Some(2.0), Some(1.0), Some(4.0), Some(5.0)]);
    assert_eq!(analyses[0].summary.top_outcomes, vec!["B", "a", "b"]);
    assert_eq!(analyses[0].summary.bottom_eligible_outcomes, vec!["b", "\u{1F600}", "\u{FF21}"]);
}

#[test]
fn an_all_zero_pool_has_no_probability_and_no_total_of_eligible_weight() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "empty", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 0 }, { "id": "b", "weight": 1, "eligibleWhen": "false" }], "transitions": []
    }));
    let analyses = run(&pool, json!([{ "id": "baseline", "state": {} }]));
    let analysis = &analyses[0];
    assert_eq!(probabilities(analysis).iter().map(|(_, probability)| *probability).collect::<Vec<f64>>(), vec![0.0, 0.0]);
    assert_eq!(ranks(analysis), vec![None, None]);
    assert_eq!(analysis.pool_total.as_ref().unwrap().0.to_decimal(18), "0");
    assert!(analysis.summary.top_outcomes.is_empty() && analysis.summary.bottom_eligible_outcomes.is_empty());
    assert_eq!(analysis.summary.impossible_outcomes, vec!["a", "b"]);
    assert_eq!(analysis.candidates[0].exact_conditional_probability.as_ref().unwrap().0, Rational::zero());
}

#[test]
fn a_pool_with_more_than_three_eligible_candidates_lists_the_first_and_last_three() {
    let candidates: Vec<Value> = (1..=5).map(|index| json!({ "id": format!("c{index}"), "weight": index })).collect();
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "five", "selection": { "mode": "categorical_weighted", "cadence": "daily" }, "candidates": candidates, "transitions": []
    }));
    let analyses = run(&pool, json!([{ "id": "baseline", "state": {} }]));
    assert_eq!(analyses[0].summary.top_outcomes, vec!["c5", "c4", "c3"]);
    assert_eq!(analyses[0].summary.bottom_eligible_outcomes, vec!["c3", "c2", "c1"]);
}

#[test]
fn a_set_without_scenarios_has_no_analyses_and_a_duplicate_candidate_is_refused() {
    let pool = owner_actions(5.0);
    assert!(run(&pool, json!([])).is_empty());
    let duplicate = manifest(json!({
        "schemaVersion": "1.0", "id": "dup", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1 }, { "id": "a", "weight": 1 }], "transitions": []
    }));
    let surface = custom_surface(&duplicate, "r", "h");
    let error = custom_pool_scenarios(&surface, &duplicate, &scenario_set(json!([{ "id": "baseline", "state": {} }]))).expect_err("a duplicate id is refused");
    assert_eq!(error.code, "SEQUENCE_CANDIDATE_DUPLICATE");
}

#[test]
fn the_inprocess_pool_follows_its_scenario_state() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "inprocess-pool", "selection": { "mode": "categorical_weighted", "cadence": "daily" }, "state": {},
        "candidates": [{ "id": "first", "weight": 2, "eligibleWhen": "state.available == true" }, { "id": "second", "weight": 1 }], "transitions": []
    }));
    let analyses = run(&pool, json!([{ "id": "available", "state": { "available": true } }, { "id": "away", "state": { "available": false } }]));
    assert_eq!(probabilities(&analyses[0]), vec![("first".to_string(), 2.0 / 3.0), ("second".to_string(), 1.0 / 3.0)]);
    assert_eq!(probabilities(&analyses[1]), vec![("first".to_string(), 0.0), ("second".to_string(), 1.0)]);
    let scenario: Scenario = serde_json::from_value(json!({ "id": "x", "state": {} })).unwrap();
    assert_eq!(scenario.id, "x");
}

#[test]
fn the_typed_manifest_hash_tells_a_declared_null_from_a_missing_value() {
    let with = |action: Value| {
        manifest(json!({
            "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
            "candidates": [{ "id": "a", "weight": 1 }], "transitions": [{ "when": "true", "actions": [action] }]
        }))
    };
    let null = with(json!({ "operation": "terminate", "target": "selection", "value": null }));
    let missing = with(json!({ "operation": "terminate", "target": "selection" }));
    assert_ne!(manifest_hash(&null), manifest_hash(&missing));
}
