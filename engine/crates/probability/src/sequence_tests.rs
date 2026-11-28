//! Tests of `sequence.rs`, ported from the sequence cases of `tests/unit/probability.test.ts`
//! (declared transitions, small independent pools, recovery, cap, cooldown, category reset and
//! termination) and `tests/acceptance/probability-acceptance.test.ts` (the stateful pool and the
//! Monte Carlo method metadata), plus cases for the expression and condition rules the
//! TypeScript tests reach only through them.

use serde_json::{Value, json};

use super::*;

fn manifest(value: Value) -> CustomWeightedPoolManifest {
    serde_json::from_value(value).expect("a manifest of the declared shape")
}

fn scenario(state: Value) -> Scenario {
    serde_json::from_value(json!({ "id": "baseline", "state": state })).expect("a scenario of the declared shape")
}

fn never() -> bool {
    false
}

fn analyze(pool: &CustomWeightedPoolManifest, horizon: f64, steps: f64) -> SequenceAnalysis {
    analyze_sequence(pool, &scenario(json!({})), horizon, steps, 1_000.0, 81.0, 0.95, &never).expect("the analysis runs")
}

fn state_with(values: Value) -> SequenceState {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "alpha", "weight": 2, "category": "major" }, { "id": "beta", "weight": 3 }], "transitions": []
    }));
    initial_state(&pool, &scenario(values)).expect("an initial state")
}

fn eval(expression: &str, values: Value) -> Option<bool> {
    condition(expression, &state_with(values), None)
}

fn number(expression: &str, values: Value) -> Option<f64> {
    number_expression_text(expression, &state_with(values), None)
}

#[test]
fn removes_a_one_time_candidate_after_it_is_selected() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "pool",
        "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "once", "weight": 1, "oneTime": true }, { "id": "repeat", "weight": 1 }],
        "transitions": [{ "when": "selected.one_time == true", "actions": [{ "operation": "remove", "target": "selected.candidate", "value": null }] }]
    }));
    let analysis = analyze(&pool, 3.0, 3.0);
    assert_eq!(analysis.summary.method, "exact_state_distribution");
    let once = analysis.summary.candidates.iter().find(|candidate| candidate.id == "once").expect("once");
    assert!((once.expected_selections - 0.875).abs() < 1e-12);
}

#[test]
fn enumerates_a_small_independent_pool_exactly() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "independent-pool",
        "selection": { "mode": "independent_chances", "cadence": "daily" },
        "candidates": [{ "id": "coin", "weight": 50 }, { "id": "quarter", "weight": 25 }], "transitions": []
    }));
    let analysis = analyze(&pool, 1.0, 1.0);
    assert_eq!(analysis.summary.method, "exact_state_distribution");
    assert_eq!((analysis.summary.candidates[0].expected_selections, analysis.summary.candidates[0].ever_selected_probability), (0.5, 0.5));
    assert_eq!((analysis.summary.candidates[1].expected_selections, analysis.summary.candidates[1].ever_selected_probability), (0.25, 0.25));
    assert_eq!(analysis.summary.state_count, 4.0);
}

#[test]
fn recovery_raises_a_zero_weight_to_its_cap() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "recovery", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "recovering", "weight": 0, "cap": 1 }],
        "recovery": [{ "cadence": "daily", "target": "candidate.recovering.weight", "amount": 1, "cap": 1 }], "transitions": []
    }));
    let candidate = &analyze(&pool, 1.0, 1.0).summary.candidates[0];
    assert_eq!((candidate.next_selection_probability, candidate.expected_selections), (1.0, 1.0));
}

#[test]
fn a_zero_weight_without_recovery_is_never_drawn() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "no-recovery", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "recovering", "weight": 0, "cap": 1 }], "transitions": []
    }));
    let candidate = &analyze(&pool, 1.0, 1.0).summary.candidates[0];
    assert_eq!((candidate.next_selection_probability, candidate.starvation_probability), (0.0, 1.0));
}

#[test]
fn a_cap_action_reduces_a_weight_to_the_reduced_cap() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "cap", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "capped", "weight": 1, "cap": 1 }],
        "transitions": [{ "when": "selected.id == capped", "actions": [
            { "operation": "multiply", "target": "candidate.capped.cap", "value": 0 },
            { "operation": "cap", "target": "candidate.capped.weight", "value": "candidate.capped.cap" }
        ] }]
    }));
    let candidate = &analyze(&pool, 3.0, 3.0).summary.candidates[0];
    assert_eq!(candidate.count_distribution, vec![CountProbability { count: 1.0, probability: 1.0 }]);
}

#[test]
fn a_cooldown_keeps_a_candidate_out_of_the_next_days() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "cooldown", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "cooling", "weight": 1, "cooldownDays": 2 }], "transitions": []
    }));
    let candidate = &analyze(&pool, 3.0, 3.0).summary.candidates[0];
    assert_eq!(candidate.count_distribution, vec![CountProbability { count: 2.0, probability: 1.0 }]);
}

#[test]
fn a_category_reset_a_timer_reset_and_a_terminate_end_the_run() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "reset-and-terminate",
        "selection": { "mode": "categorical_weighted", "cadence": "timer", "timerMinDays": 2, "timerMaxDays": 2 },
        "candidates": [{ "id": "major", "category": "major", "weight": 1 }],
        "transitions": [{ "when": "selected.category == major", "actions": [
            { "operation": "reset_category", "target": "category.major", "value": 0 },
            { "operation": "compress_timer", "target": "selection.timer_max_days", "value": 1 },
            { "operation": "reset_timer", "target": "selection", "value": null },
            { "operation": "terminate", "target": "selection", "value": null }
        ] }]
    }));
    let analysis = analyze(&pool, 10.0, 5.0);
    assert_eq!(analysis.summary.terminal_probability, 1.0);
    assert_eq!(analysis.summary.steps, 2.0);
    assert_eq!(
        analysis.summary.categories,
        vec![SequenceCategory {
            id: "major".to_string(),
            next_selection_probability: 1.0,
            expected_selections: 1.0,
            ever_selected_probability: 1.0,
            starvation_probability: 0.0,
            expected_first_selection_day: Some(2.0),
        }]
    );
    let path = &analysis.summary.top_paths[0];
    assert_eq!((path.candidate_ids.clone(), path.terminal, path.end_day), (vec!["major".to_string()], true, 2.0));
    assert_eq!(analysis.summary.timeline.len(), 2);
    assert_eq!(analysis.summary.timeline[1].terminal_probability, 1.0);
    assert_eq!(analysis.summary.timeline[1].leading_candidate.as_deref(), Some("major"));
}

fn adaptive_pool() -> CustomWeightedPoolManifest {
    manifest(json!({
        "schemaVersion": "1.0", "id": "synthetic_adaptive_pool",
        "selection": { "mode": "categorical_weighted", "cadence": "timer", "timerMinDays": 45, "timerMaxDays": 60, "rounding": "nearest" },
        "state": { "minor_events_since_major": 0, "major_gain": 150, "timer_compression": 0 },
        "candidates": [
            { "id": "minor_fire_once", "category": "fire_once", "weight": 1000, "cap": 1000, "eligibleWhen": "not selected.minor_fire_once", "oneTime": true },
            { "id": "minor_repeatable", "category": "repeatable", "weight": 1000, "cap": 1000, "eligibleWhen": "true", "cooldownDays": 75 },
            { "id": "major_crisis", "category": "major", "weight": 0, "cap": 1000, "eligibleWhen": "not selected.major_crisis", "oneTime": true }
        ],
        "recovery": [{ "cadence": "monthly", "target": "candidate.minor_repeatable.weight", "amount": 20, "cap": "candidate.minor_repeatable.cap" }],
        "transitions": [
            { "when": "selected.category != major", "actions": [
                { "operation": "add", "target": "state.minor_events_since_major", "value": 1 },
                { "operation": "add", "target": "candidate.major_crisis.weight", "value": "state.major_gain" },
                { "operation": "compress_timer", "target": "selection.timer_max_days", "value": "floor(state.minor_events_since_major / 3)" }
            ] },
            { "when": "selected.id == minor_repeatable", "actions": [
                { "operation": "multiply", "target": "candidate.minor_repeatable.cap", "value": 0.5 },
                { "operation": "cap", "target": "candidate.minor_repeatable.weight", "value": "candidate.minor_repeatable.cap" }
            ] },
            { "when": "selected.category == major", "actions": [
                { "operation": "set", "target": "state.minor_events_since_major", "value": 0 },
                { "operation": "reset_category", "target": "category.major", "value": 0 },
                { "operation": "reset_timer", "target": "selection", "value": null },
                { "operation": "terminate", "target": "selection", "value": null }
            ] },
            { "when": "selected.one_time == true", "actions": [{ "operation": "remove", "target": "selected.candidate", "value": null }] }
        ]
    }))
}

#[test]
fn executes_the_declared_adaptive_stateful_pool() {
    let pool = adaptive_pool();
    let analysis = analyze_sequence(&pool, &scenario(json!({})), 180.0, 6.0, 10_000.0, 991.0, 0.95, &never).expect("the analysis runs");
    let summary = &analysis.summary;
    assert_eq!(summary.candidates.len(), 3);
    assert!(summary.steps > 0.0);
    assert!(summary.terminal_probability > 0.0 && summary.terminal_probability <= 1.0);
    assert!(!summary.top_paths.is_empty());
    let once = summary.candidates.iter().find(|candidate| candidate.id == "minor_fire_once").expect("minor_fire_once");
    assert!(once.count_distribution.iter().all(|entry| entry.count <= 1.0));
    let major = summary.candidates.iter().find(|candidate| candidate.id == "major_crisis").expect("major_crisis");
    assert!(major.ever_selected_probability > 0.0);
    // The same inputs give the same answer, byte for byte.
    let again = analyze_sequence(&pool, &scenario(json!({})), 180.0, 6.0, 10_000.0, 991.0, 0.95, &never).expect("the analysis runs");
    assert_eq!(serde_json::to_string(&analysis.summary).unwrap(), serde_json::to_string(&again.summary).unwrap());
}

#[test]
fn a_pool_above_twenty_candidates_runs_the_seeded_monte_carlo() {
    let candidates: Vec<Value> = (0..25).map(|index| json!({ "id": format!("candidate_{index}"), "weight": 1 })).collect();
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "large-sequence", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": candidates, "transitions": []
    }));
    let analysis = analyze_sequence(&pool, &scenario(json!({})), 10.0, 10.0, 2_000.0, 445.0, 0.9, &never).expect("the analysis runs");
    let summary = &analysis.summary;
    assert_eq!(summary.method, "seeded_monte_carlo");
    assert_eq!((summary.samples, summary.seed, summary.confidence_level), (Some(2_000.0), Some(445.0), Some(0.9)));
    assert_eq!((summary.rng.as_deref(), summary.stopping_rule.as_deref()), (Some("mulberry32"), Some("fixed_sample_budget")));
    assert_eq!((summary.state_count, summary.steps, summary.timeline.len()), (2_000.0, 10.0, 0));
    let total: f64 = summary.candidates.iter().map(|candidate| candidate.expected_selections).sum();
    assert!((total - 10.0).abs() < 1e-9);
    let again = analyze_sequence(&pool, &scenario(json!({})), 10.0, 10.0, 2_000.0, 445.0, 0.9, &never).expect("the analysis runs");
    assert_eq!(analysis.summary, again.summary);
    let other_seed = analyze_sequence(&pool, &scenario(json!({})), 10.0, 10.0, 2_000.0, 446.0, 0.9, &never).expect("the analysis runs");
    assert_ne!(analysis.summary.candidates, other_seed.summary.candidates);
}

#[test]
fn the_monte_carlo_matches_the_exact_probability_of_a_two_candidate_pool() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "two", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "light", "weight": 1, "category": "c" }, { "id": "heavy", "weight": 3, "category": "c" }], "transitions": []
    }));
    // More than 250 steps selects the sampler although the horizon ends the run after one.
    let analysis = analyze_sequence(&pool, &scenario(json!({})), 1.0, 300.0, 4_000.0, 12.0, 0.95, &never).expect("the analysis runs");
    assert_eq!(analysis.summary.method, "seeded_monte_carlo");
    assert!((analysis.summary.candidates[0].next_selection_probability - 0.25).abs() < 0.05);
    assert!((analysis.summary.candidates[1].ever_selected_probability - 0.75).abs() < 0.05);
    assert_eq!(analysis.summary.categories.len(), 1);
    assert_eq!(analysis.summary.categories[0].ever_selected_probability, 1.0);
    assert_eq!(analysis.summary.categories[0].expected_first_selection_day, Some(1.0));
}

#[test]
fn an_exact_distribution_above_the_state_limit_keeps_the_best_five_thousand_states() {
    let candidates: Vec<Value> = (0..8).map(|index| json!({ "id": format!("c{index}"), "weight": 50 })).collect();
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "beam", "selection": { "mode": "independent_chances", "cadence": "daily" },
        "candidates": candidates, "transitions": []
    }));
    let summary = analyze(&pool, 5.0, 2.0).summary;
    assert_eq!(summary.method, "bounded_beam");
    assert_eq!(summary.state_count, 5_000.0);
    let omitted = summary.omitted_probability.expect("a beam omits probability");
    assert!((omitted - (1.0 - 5_000.0 / 65_536.0)).abs() < 1e-9);
}

#[test]
fn an_exact_run_omits_no_probability() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1 }], "transitions": []
    }));
    let summary = analyze(&pool, 2.0, 2.0).summary;
    assert_eq!(summary.omitted_probability, None);
    assert_eq!(serde_json::to_value(&summary).unwrap().get("omittedProbability"), None);
}

#[test]
fn refuses_a_duplicate_candidate_id() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "same", "weight": 1 }, { "id": "same", "weight": 2 }], "transitions": []
    }));
    let error = analyze_sequence(&pool, &scenario(json!({})), 1.0, 1.0, 100.0, 1.0, 0.95, &never).expect_err("duplicates are refused");
    assert_eq!((error.code, error.details), ("SEQUENCE_CANDIDATE_DUPLICATE", json!({ "id": "same" })));
    let error = evaluate_custom_pool_point(&pool, &scenario(json!({}))).expect_err("the point evaluation refuses too");
    assert_eq!(error.code, "SEQUENCE_CANDIDATE_DUPLICATE");
}

#[test]
fn refuses_an_initial_weight_or_cap_that_does_not_resolve_to_a_finite_number() {
    for (weight, cap) in [
        (json!("state.missing"), json!(1)),
        (json!("1 / 0"), json!(1)),
        (json!("state.huge * state.huge"), json!(1)),
        (json!(1), json!("state.huge * state.huge")),
    ] {
        let pool = manifest(json!({
            "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
            "state": { "huge": 1e300 }, "candidates": [{ "id": "bad", "weight": weight, "cap": cap }], "transitions": []
        }));
        let error = evaluate_custom_pool_point(&pool, &scenario(json!({}))).expect_err("an unresolved weight is refused");
        assert_eq!((error.code, error.details), ("SEQUENCE_INITIAL_VALUE_INVALID", json!({ "id": "bad" })), "{weight} / {cap}");
    }
    // A declared cap that does not resolve is not a refusal: the weight stands uncapped.
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "ok", "weight": 4, "cap": "state.missing" }], "transitions": []
    }));
    assert_eq!(evaluate_custom_pool_point(&pool, &scenario(json!({}))).unwrap().candidates[0].weight, 4.0);
}

#[test]
fn the_initial_weight_is_bounded_by_the_cap_and_rounded() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily", "rounding": "floor" },
        "state": { "base": 7.9 }, "candidates": [{ "id": "a", "weight": "state.base", "cap": 5.5 }, { "id": "b", "weight": "state.base" }], "transitions": []
    }));
    let weights: Vec<f64> =
        evaluate_custom_pool_point(&pool, &scenario(json!({ "base": 7.9 }))).unwrap().candidates.iter().map(|candidate| candidate.weight).collect();
    assert_eq!(weights, vec![5.0, 7.0]);
}

#[test]
fn scenario_state_overrides_the_manifest_state() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "state": { "base": 2 }, "candidates": [{ "id": "a", "weight": "state.base" }], "transitions": []
    }));
    assert_eq!(evaluate_custom_pool_point(&pool, &scenario(json!({}))).unwrap().candidates[0].weight, 2.0);
    assert_eq!(evaluate_custom_pool_point(&pool, &scenario(json!({ "base": 9 }))).unwrap().candidates[0].weight, 9.0);
}

#[test]
fn an_unresolved_eligibility_excludes_the_candidate_and_is_recorded_once() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "gated", "weight": 1, "eligibleWhen": "state.missing == 1" }, { "id": "open", "weight": 1 }], "transitions": []
    }));
    let analysis = analyze(&pool, 3.0, 3.0);
    assert_eq!(analysis.summary.candidates[0].ever_selected_probability, 0.0);
    assert_eq!(analysis.summary.candidates[1].expected_selections, 3.0);
    assert_eq!(analysis.unresolved.len(), 1);
    let issue = &analysis.unresolved[0];
    assert_eq!(
        (issue.code.as_str(), issue.candidate_id.as_deref(), issue.message.as_str()),
        ("SEQUENCE_ELIGIBILITY_UNRESOLVED", Some("gated"), "Cannot resolve eligibility state.missing == 1")
    );
}

#[test]
fn an_unresolved_transition_is_recorded_when_nothing_was_selected() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "independent_chances", "cadence": "daily" },
        "candidates": [{ "id": "never", "weight": 0 }],
        "transitions": [{ "when": "selected.category != major", "actions": [] }]
    }));
    let analysis = analyze(&pool, 1.0, 1.0);
    assert_eq!(analysis.unresolved.len(), 1);
    assert_eq!(
        (analysis.unresolved[0].code.as_str(), analysis.unresolved[0].message.as_str()),
        ("SEQUENCE_TRANSITION_UNRESOLVED", "Cannot resolve transition selected.category != major")
    );
}

#[test]
fn unresolved_targets_values_and_recoveries_are_recorded() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1 }],
        "recovery": [{ "cadence": "daily", "target": "candidate.ghost.weight", "amount": 1 }],
        "transitions": [{ "when": "true", "actions": [
            { "operation": "remove", "target": "candidate.ghost" },
            { "operation": "add", "target": "candidate.a.weight", "value": "state.missing" },
            { "operation": "compress_timer", "target": "selection.timer_max_days", "value": "state.missing" },
            { "operation": "cooldown", "target": "candidate.ghost", "value": 2 },
            { "operation": "set", "target": "candidate.a.active", "value": 1 }
        ] }]
    }));
    let analysis = analyze(&pool, 1.0, 1.0);
    let found: Vec<(&str, &str)> = analysis.unresolved.iter().map(|issue| (issue.code.as_str(), issue.message.as_str())).collect();
    assert_eq!(
        found,
        vec![
            ("SEQUENCE_RECOVERY_UNRESOLVED", "Cannot resolve recovery candidate.ghost.weight"),
            ("SEQUENCE_TARGET_UNRESOLVED", "Cannot remove candidate.ghost"),
            ("SEQUENCE_VALUE_UNRESOLVED", "Cannot resolve state.missing"),
            ("SEQUENCE_VALUE_UNRESOLVED", "Cannot resolve state.missing"),
            ("SEQUENCE_VALUE_UNRESOLVED", "Cannot apply cooldown candidate.ghost"),
            ("SEQUENCE_TARGET_UNRESOLVED", "Cannot update candidate.a.active"),
        ]
    );
    assert_eq!(analysis.unresolved[1].path.as_deref(), Some("candidate.ghost"));
}

#[test]
fn state_actions_set_add_multiply_and_cap_a_number() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "state": { "text": "words" }, "candidates": [{ "id": "a", "weight": 1 }],
        "transitions": [{ "when": "true", "actions": [
            { "operation": "add", "target": "state.fresh", "value": 4 },
            { "operation": "multiply", "target": "state.fresh", "value": 3 },
            { "operation": "cap", "target": "state.fresh", "value": 10 },
            { "operation": "add", "target": "state.text", "value": 2 },
            { "operation": "set", "target": "state.set", "value": "1 + 2" }
        ] }]
    }));
    let state = initial_state(&pool, &scenario(json!({}))).unwrap();
    let mut unresolved = Vec::new();
    let next = advance(&state, &pool, &[0], &mut unresolved);
    assert!(unresolved.is_empty());
    let read = |key: &str| match next.values.get(key) {
        Some(ScenarioValue::Scalar(ScenarioScalar::Number(value))) => Some(*value),
        _ => None,
    };
    assert_eq!((read("fresh"), read("text"), read("set")), (Some(10.0), Some(2.0), Some(3.0)));
    assert_eq!((next.step, next.selected_ids.clone(), next.selection_days.get("a").cloned()), (1.0, vec!["a".to_string()], Some(vec![0.0])));
}

#[test]
fn rounding_modes_apply_to_resets_and_updates() {
    for (mode, expected) in [("floor", 2.0), ("ceil", 3.0), ("nearest", 3.0), ("exact", 2.5)] {
        let pool = manifest(json!({
            "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily", "rounding": mode },
            "candidates": [{ "id": "a", "weight": 1, "category": "g" }, { "id": "b", "weight": 1 }],
            "transitions": [{ "when": "true", "actions": [{ "operation": "reset_category", "target": "category.g", "value": 2.5 }] }]
        }));
        let state = initial_state(&pool, &scenario(json!({}))).unwrap();
        let next = advance(&state, &pool, &[1], &mut Vec::new());
        assert_eq!((next.candidates[0].weight, next.candidates[1].weight), (expected, 1.0), "{mode}");
    }
}

#[test]
fn a_selected_candidate_with_a_cooldown_is_unavailable_until_the_day_it_ends() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1, "cooldownDays": 2 }], "transitions": [{ "when": "true", "actions": [{ "operation": "cooldown", "target": "selected.candidate", "value": 5 }] }]
    }));
    let mut state = initial_state(&pool, &scenario(json!({}))).unwrap();
    state.day = 1.0;
    let next = advance(&state, &pool, &[0], &mut Vec::new());
    // The declared cooldown sets day + 2, then the transition action replaces it with day + 5.
    assert_eq!(next.candidates[0].cooldown_until, 6.0);
    let mut later = next.clone();
    later.day = 5.0;
    assert!(eligible_candidates(&later, &pool, &mut Vec::new()).is_empty());
    later.day = 6.0;
    assert_eq!(eligible_candidates(&later, &pool, &mut Vec::new()), vec![0]);
}

#[test]
fn a_non_finite_state_number_stops_the_exact_distribution() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "state": { "x": 1e308 }, "candidates": [{ "id": "a", "weight": 1 }],
        "transitions": [{ "when": "true", "actions": [{ "operation": "multiply", "target": "state.x", "value": 10 }] }]
    }));
    let error = analyze_sequence(&pool, &scenario(json!({})), 2.0, 2.0, 100.0, 1.0, 0.95, &never).expect_err("a non-finite number cannot be a state key");
    assert_eq!((error.code, error.message.as_str()), ("TYPE_ERROR", "Canonical JSON cannot contain non-finite numbers"));
}

#[test]
fn a_cancelled_analysis_stops_with_an_abort() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1 }], "transitions": []
    }));
    let error = analyze_sequence(&pool, &scenario(json!({})), 2.0, 2.0, 100.0, 1.0, 0.95, &|| true).expect_err("the exact run polls the callback");
    assert_eq!(error.code, "ABORT_ERROR");
    let error = analyze_sequence(&pool, &scenario(json!({})), 2.0, 300.0, 100.0, 1.0, 0.95, &|| true).expect_err("the sampler polls the callback");
    assert_eq!(error.code, "ABORT_ERROR");
}

#[test]
fn an_independent_pool_above_twenty_eligible_candidates_asks_for_monte_carlo() {
    let candidates: Vec<Value> = (0..21).map(|index| json!({ "id": format!("c{index}"), "weight": 10 })).collect();
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "independent_chances", "cadence": "daily" },
        "candidates": candidates, "transitions": []
    }));
    let state = initial_state(&pool, &scenario(json!({}))).unwrap();
    let mut unresolved = Vec::new();
    let branches = selection_branches(&state, &pool, &mut unresolved);
    assert_eq!((branches.len(), branches[0].selected.len(), branches[0].probability), (1, 0, 1.0));
    assert_eq!(unresolved[0].code, "SEQUENCE_INDEPENDENT_COMBINATION_LIMIT");
    // Candidates that always fire leave one subset of positive probability.
    let three: Vec<Value> = (0..3).map(|index| json!({ "id": format!("c{index}"), "weight": 100 })).collect();
    let small = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "independent_chances", "cadence": "daily" }, "candidates": three, "transitions": []
    }));
    let state = initial_state(&small, &scenario(json!({}))).unwrap();
    assert_eq!(selection_branches(&state, &small, &mut Vec::new()).len(), 1);
}

#[test]
fn timer_cadence_counts_whole_days_without_building_the_range() {
    let pool = |cadence: &str, min: Value, max: Value| {
        manifest(json!({
            "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": cadence, "timerMinDays": min, "timerMaxDays": max },
            "candidates": [{ "id": "a", "weight": 1 }], "transitions": []
        }))
    };
    let days = |pool: &CustomWeightedPoolManifest| {
        cadence_days(pool, &initial_state(pool, &scenario(json!({}))).unwrap()).map(|cadence| (cadence.length(), cadence.at(0.0)))
    };
    assert_eq!(days(&pool("daily", json!(3), json!(9))), Ok((1.0, 1.0)));
    assert_eq!(days(&pool("weekly", json!(3), json!(9))), Ok((1.0, 7.0)));
    assert_eq!(days(&pool("monthly", json!(3), json!(9))), Ok((1.0, 30.0)));
    assert_eq!(days(&pool("timer", json!(2.5), json!(6.5))), Ok((4.0, 3.0)));
    assert_eq!(days(&pool("timer", json!(2.5), json!(2.9))), Ok((1.0, 2.5)));
    assert_eq!(days(&pool("timer", json!(0), json!(5_000_000_000.0))).unwrap_err().code, "RANGE_ERROR");
    assert_eq!(days(&pool("timer", json!(0), json!(1_000_000))), Ok((1_000_001.0, 0.0)));
    let range = Cadence::Range { min: 4.0, length: 3.0 };
    assert_eq!((range.at(2.0), range.at(3.0).is_nan(), range.at(-1.0).is_nan()), (6.0, true, true));
}

// ---------------------------------------------------------------------------------------------
// Expressions and conditions
// ---------------------------------------------------------------------------------------------

#[test]
fn arithmetic_has_the_precedence_and_functions_of_the_tokenizer() {
    let none = json!({});
    assert_eq!(number("1 + 2 * 3", none.clone()), Some(7.0));
    assert_eq!(number("(1 + 2) * 3", none.clone()), Some(9.0));
    assert_eq!(number("10 - 4 - 3", none.clone()), Some(3.0));
    assert_eq!(number("8 / 2 / 2", none.clone()), Some(2.0));
    assert_eq!(number("floor(3.7) + ceil(1.2)", none.clone()), Some(5.0));
    assert_eq!(number("round(2.5)", none.clone()), Some(3.0));
    assert_eq!(number("round(-2.5)", none.clone()), Some(-2.0));
    assert_eq!(number("round(-2.6)", none.clone()), Some(-3.0));
    assert_eq!(number("-5 + 2", none.clone()), Some(-3.0));
    assert_eq!(number("candidate.beta.weight * 2 + selection.timer_min_days", none.clone()), Some(6.0));
    assert_eq!(number("state.n * state.n", json!({ "n": 4 })), Some(16.0));
}

#[test]
fn arithmetic_refuses_what_the_tokenizer_and_parser_refuse() {
    let none = json!({});
    for expression in [
        "10 / 0",
        "1 +",
        "abs(3)",
        "1.5.2",
        "state.n-1",
        "1 2",
        "2 * (3",
        "floor 3",
        "floor(3",
        "state.text",
        "state.missing",
        "3 % 2",
        "",
        "1 = 1",
        "state.n - 1)",
    ] {
        assert_eq!(number(expression, json!({ "n": 4, "text": "words" })), None, "{expression}");
    }
    assert_eq!(number("state.n - 1", json!({ "n": 4 })), Some(3.0));
    assert_eq!(number("1", none), Some(1.0));
    // Nesting beyond the guard is unresolved instead of overflowing the stack.
    let deep = format!("{}1{}", "(".repeat(5_000), ")".repeat(5_000));
    assert_eq!(number(&deep, json!({})), None);
}

#[test]
fn javascript_number_helpers_keep_their_edge_cases() {
    assert_eq!(
        (js_round(0.49999999999999994), js_round(-0.5), js_round(1.5), js_round(-1.5), js_round(4503599627370497.0)),
        (0.0, -0.0, 2.0, -1.0, 4503599627370497.0)
    );
    assert!(js_min(f64::NAN, 1.0).is_nan() && js_max(1.0, f64::NAN).is_nan());
    assert!(js_min(0.0, -0.0).is_sign_negative() && js_max(-0.0, 0.0).is_sign_positive());
    assert_eq!((js_min(2.0, 3.0), js_max(2.0, 3.0)), (2.0, 3.0));
    assert_eq!(
        (js_number_text(1000.0), js_number_text(0.1), js_number_text(f64::NAN), js_number_text(-f64::INFINITY), js_number_text(1e21)),
        ("1000".into(), "0.1".into(), "NaN".into(), "-Infinity".into(), "1e+21".into())
    );
    assert_eq!((diff_order(f64::NAN), diff_order(-1.0), diff_order(2.0)), (Ordering::Equal, Ordering::Less, Ordering::Greater));
}

#[test]
fn conditions_split_at_the_first_and_or_or_with_the_regular_expression_rules() {
    let none = json!({});
    assert_eq!(eval("true", none.clone()), Some(true));
    assert_eq!(eval("  false  ", none.clone()), Some(false));
    assert_eq!(eval("not true", none.clone()), Some(false));
    assert_eq!(eval("not state.missing", none.clone()), None);
    assert_eq!(eval("true and false", none.clone()), Some(false));
    assert_eq!(eval("false or true", none.clone()), Some(true));
    assert_eq!(eval("true and state.missing", none.clone()), None);
    // The split is at the first operator and the right side is evaluated whole.
    assert_eq!(eval("false and false or true", none.clone()), Some(false));
    // A line terminator cannot sit inside either side, so the split moves to the next operator.
    assert_eq!(eval("false and false\nor true", none.clone()), Some(true));
    assert_eq!(eval("true\nand false", none.clone()), Some(false));
    // An operator needs white space on both sides.
    assert_eq!(eval("true andfalse", none.clone()), None);
    assert_eq!(eval("true and", none.clone()), None);
    assert_eq!(eval("not  true", none.clone()), Some(false));
    assert_eq!(eval("not true and not false", none), Some(false));
}

#[test]
fn conditions_compare_numbers_text_and_booleans_by_strict_equality() {
    let values = json!({ "n": 3, "mode": "fast", "flag": true, "nothing": null, "list": [1, 2], "other": [1, 2], "text_number": "3" });
    for (expression, expected) in [
        ("state.n == 3", Some(true)),
        ("state.n != 3", Some(false)),
        ("state.n <= 3", Some(true)),
        ("state.n >= 4", Some(false)),
        ("state.n < 4", Some(true)),
        ("state.n > 2", Some(true)),
        ("2 < state.n", Some(true)),
        ("state.n+1 == 4", Some(true)),
        ("state.n  ==  3", Some(true)),
        ("state.n==3", Some(true)),
        ("state.mode == fast", Some(true)),
        ("state.mode != fast", Some(false)),
        ("state.mode == state.mode", Some(true)),
        ("state.mode < fast", None),
        ("state.n == three", Some(false)),
        ("state.text_number == 3", Some(false)),
        ("state.flag == true", Some(true)),
        ("state.flag", Some(true)),
        ("state.flag == false", Some(false)),
        ("state.missing == 1", None),
        ("state.nothing == 1", None),
        ("state.n-1 == 2", None),
        ("state.list == state.list", Some(true)),
        ("state.list == state.other", Some(false)),
        ("state.list != state.other", Some(true)),
        ("state.list < 2", None),
        ("state.n === 3", Some(false)),
        ("state.n =< 3", None),
        ("== 3", None),
        ("state.n ==", Some(false)),
        ("candidate.alpha.weight == 2", Some(true)),
        ("candidate.alpha.active", Some(true)),
        ("candidate.alpha.cap", None),
        ("candidate.ghost.weight > 0", None),
        ("selection.timer_max_days == 0", Some(true)),
        ("state.n == 3\n", Some(true)),
    ] {
        assert_eq!(eval(expression, values.clone()), expected, "{expression}");
    }
    // A line terminator inside a comparison side makes the comparison pattern fail.
    assert_eq!(eval("state.n\n== 3", values.clone()), Some(true));
    assert_eq!(eval("state.n == 3\n+ 1", values.clone()), None);
}

#[test]
fn selected_conditions_read_the_selection_and_the_history() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "alpha", "weight": 2, "category": "major", "oneTime": true }, { "id": "beta", "weight": 3 }], "transitions": []
    }));
    let mut state = initial_state(&pool, &scenario(json!({}))).unwrap();
    for (expression, selected, expected) in [
        ("selected.id == alpha", Some(0), Some(true)),
        ("selected.id == beta", Some(0), Some(false)),
        ("selected.category == major", Some(0), Some(true)),
        ("selected.category == major", Some(1), None),
        ("selected.category != major", None, None),
        ("selected.one_time", Some(0), Some(true)),
        ("selected.one_time", Some(1), Some(false)),
        ("selected.one_time == true", Some(0), Some(true)),
        ("selected.one_time", None, Some(false)),
        ("selected.alpha", Some(1), Some(false)),
        ("not selected.alpha", Some(1), Some(true)),
        ("selected.unknown_field == 1", Some(0), None),
        ("selected.candidate", Some(0), Some(false)),
    ] {
        assert_eq!(condition(expression, &state, selected), expected, "{expression} with {selected:?}");
    }
    state.selected_ids.push("alpha".to_string());
    assert_eq!(condition("selected.alpha", &state, None), Some(true));
    assert_eq!(condition("not selected.alpha and selected.beta", &state, None), Some(true));
}

#[test]
fn issues_with_the_same_code_path_candidate_and_message_are_recorded_once() {
    let mut issues = Vec::new();
    record_issue(&mut issues, issue("A", "m".to_string(), Some("p"), Some("c")));
    record_issue(&mut issues, issue("A", "m".to_string(), Some("p"), Some("c")));
    record_issue(&mut issues, issue("A", "m".to_string(), Some("p"), None));
    record_issue(&mut issues, issue("A", "m".to_string(), None, Some("c")));
    record_issue(&mut issues, issue("A", "n".to_string(), Some("p"), Some("c")));
    record_issue(&mut issues, issue("B", "m".to_string(), Some("p"), Some("c")));
    assert_eq!(issues.len(), 5);
}

#[test]
fn the_state_key_ignores_key_order_and_tells_states_apart() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1 }], "transitions": []
    }));
    let one = initial_state(&pool, &scenario(json!({ "x": 1, "y": [1, "t", null, true] }))).unwrap();
    let two = initial_state(&pool, &scenario(json!({ "y": [1, "t", null, true], "x": 1 }))).unwrap();
    assert_eq!(state_key(&one).unwrap(), state_key(&two).unwrap());
    let mut moved = two.clone();
    moved.day = 1.0;
    assert_ne!(state_key(&one).unwrap(), state_key(&moved).unwrap());
    let mut capped = two.clone();
    capped.candidates[0].cap = Some(2.0);
    assert_ne!(state_key(&one).unwrap(), state_key(&capped).unwrap());
    let mut negative_zero = two.clone();
    negative_zero.day = -0.0;
    assert_eq!(state_key(&one).unwrap(), state_key(&negative_zero).unwrap());
}

#[test]
fn a_null_action_value_and_a_missing_one_read_differently_in_a_refusal_message() {
    let pool = manifest(json!({
        "schemaVersion": "1.0", "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" },
        "candidates": [{ "id": "a", "weight": 1 }],
        "transitions": [{ "when": "true", "actions": [
            { "operation": "compress_timer", "target": "selection.timer_max_days", "value": null },
            { "operation": "compress_timer", "target": "selection.timer_min_days" },
            { "operation": "add", "target": "state.x", "value": true }
        ] }]
    }));
    let analysis = analyze(&pool, 1.0, 1.0);
    let messages: Vec<&str> = analysis.unresolved.iter().map(|issue| issue.message.as_str()).collect();
    assert_eq!(messages, vec!["Cannot resolve null", "Cannot resolve undefined", "Cannot resolve true"]);
    // The manifest keeps the declared null when it is written back.
    let written = serde_json::to_value(&pool).unwrap();
    let actions = &written["transitions"][0]["actions"];
    assert_eq!(actions[0].get("value"), Some(&Value::Null));
    assert_eq!(actions[1].get("value"), None);
    assert_eq!(actions[2]["value"], json!(true));
}
