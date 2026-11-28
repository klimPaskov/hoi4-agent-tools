//! Tests of `sweep.rs`: the sweep cases of `tests/unit/probability.test.ts` and
//! `tests/unit/probability-requested-outputs.test.ts`, the range defaulting, the refusals, the
//! summaries on synthetic points, and a cross-check of whole sweeps against the recorded output of
//! the TypeScript analyzer (`testdata/sampling_cases.json`, number for number).

use serde_json::{Value, json};

use super::*;
use crate::model::AdapterId;
use crate::simulation::test_support::{inline, recorded, scanned, scenarios, with_surface};
use crate::source_analysis::SourceInput;

fn request(paths: &[&str], steps: u64, pairwise: bool) -> SweepRequest {
    SweepRequest { paths: paths.iter().map(|path| (*path).to_string()).collect(), steps, pairwise, find_rank_reversals: true }
}

fn sweep_files(
    files: Vec<hoi4_core::files::ScannedFile>,
    adapter: AdapterId,
    source: &SourceInput,
    pool: &[&str],
    scenario_list: Value,
    sweep: &SweepRequest,
) -> Result<SweepResult, SweepError> {
    let pool: Vec<String> = pool.iter().map(|id| (*id).to_string()).collect();
    let list = scenarios(scenario_list);
    with_surface(files, adapter, source, &pool, |surface, definitions| sweep_surface(surface, &list, definitions, sweep, &|| false))
}

fn sweep(adapter: AdapterId, text: &str, scenario_list: Value, sweep: &SweepRequest) -> SweepResult {
    sweep_files(Vec::new(), adapter, &inline(text), &[], scenario_list, sweep).expect("sweep")
}

const DECISIONS: &str = "
death_decisions = {
  death_consume_another_island = {
    days_remove = -1
    available = { check_variable = { var = death_souls value = 5 compare = greater_than } }
    ai_will_do = { base = 1 modifier = { factor = 3 check_variable = { var = death_souls value = 8 compare = greater_than } } }
    complete_effect = { add_political_power = 1 }
  }
  death_timed_mission = {
    days_mission_timeout = 30
    ai_will_do = { base = 2 }
    timeout_effect = { add_political_power = -1 }
  }
}
";

fn conditional_probabilities(result: &SweepResult) -> Vec<Option<f64>> {
    result.body.points.iter().map(|point| point.candidates[0].conditional_probability).collect()
}

// ---------------------------------------------------------------------------------------------
// The cases of the TypeScript tests
// ---------------------------------------------------------------------------------------------

#[test]
fn scoped_values_are_swept_through_the_scope_that_holds_them() {
    let result = sweep(
        AdapterId::DirectRandom,
        "random = { chance = FROM.chance }",
        json!([{ "id": "range", "state": {}, "scopes": { "FROM": { "id": "origin", "state": { "variable.chance": 10 } } },
            "uncertainInputs": [{ "path": "scopes.FROM.variable.chance", "range": { "min": 10, "max": 90 } }] }]),
        &request(&["scopes.FROM.variable.chance"], 3, false),
    );
    assert_eq!(conditional_probabilities(&result), [Some(0.1), Some(0.5), Some(0.9)]);
    assert!(result.defaulted_ranges.is_empty());
}

#[test]
fn a_sweep_that_never_reaches_a_target_band_still_measures_local_elasticities() {
    let result = sweep(
        AdapterId::EventOptionAiChance,
        "country_event = { id = sweep.1 option = { name = sweep.1.a ai_chance = { base = variable.pressure } } option = { name = sweep.1.b ai_chance = { base = 100 } } }",
        json!([{ "id": "range", "state": {}, "uncertainInputs": [{ "path": "variable.pressure", "range": { "min": 0, "max": 10 } }] }]),
        &request(&["variable.pressure"], 11, false),
    );
    assert_eq!(result.body.points.len(), 11);
    assert!(!result.body.local_elasticities.is_empty());
    let elasticity = result
        .body
        .local_elasticities
        .iter()
        .find(|item| item.candidate_id == "sweep.1.a" && item.metric == "conditional_probability" && item.between == (1.0, 2.0))
        .expect("elasticity");
    // p(a) = x / (x + 100): the slope between 1 and 2 is 2/102 - 1/101 over 1.
    assert!((elasticity.slope - (2.0 / 102.0 - 1.0 / 101.0)).abs() < 1e-15);
    assert!(elasticity.elasticity.expect("elasticity") > 0.0);
}

#[test]
fn pairwise_sweeps_measure_the_mixed_difference_of_each_cell() {
    let result = sweep(
        AdapterId::EventOptionAiChance,
        "country_event = {\n id = interaction.1\n option = {\n  name = interaction.1.a\n  ai_chance = {\n   base = variable.left\n   modifier = { factor = 3 check_variable = { var = right value = 5 compare = greater_than_or_equals } }\n  }\n }\n option = { name = interaction.1.b ai_chance = { base = 10 } }\n}",
        json!([{ "id": "grid", "state": {}, "uncertainInputs": [
            { "path": "variable.left", "range": { "min": 1, "max": 10 } },
            { "path": "variable.right", "range": { "min": 0, "max": 10 } }
        ] }]),
        &request(&["variable.left", "variable.right"], 3, true),
    );
    assert!(result.body.pairwise_interactions.iter().any(|item| item.candidate_id == "interaction.1.a" && item.mixed_difference.abs() > 0.0));
    let first = &result.body.points[0];
    assert_eq!(first.path, "variable.left|variable.right");
    assert_eq!(
        first.values.as_ref().map(|values| values.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["variable.left".to_string(), "variable.right".to_string()])
    );
    // Pairwise points are not one-path points, so they give no local elasticity.
    assert!(result.body.local_elasticities.is_empty());
}

#[test]
fn numeric_alternatives_are_swept_without_inventing_intermediate_values() {
    let result = sweep(
        AdapterId::DirectRandom,
        "random = { chance = variable.chance }",
        json!([{ "id": "alternatives", "state": {}, "uncertainInputs": [{ "path": "variable.chance", "alternatives": [5, 15, 95] }] }]),
        &request(&["variable.chance"], 10, false),
    );
    let values: Vec<f64> = result.body.points.iter().map(|point| point.value).collect();
    assert_eq!(values, [5.0, 15.0, 95.0]);
}

#[test]
fn alternatives_are_sorted_deduplicated_and_filtered_to_numbers() {
    let result = sweep(
        AdapterId::DirectRandom,
        "random = { chance = variable.chance }",
        json!([{ "id": "a", "state": { "variable.chance": 7 }, "uncertainInputs": [{ "path": "variable.chance", "alternatives": [95, "high", 5, 95, 15, 0] }] }]),
        &request(&["variable.chance"], 10, false),
    );
    let values: Vec<f64> = result.body.points.iter().map(|point| point.value).collect();
    assert_eq!(values, [0.0, 5.0, 15.0, 95.0]);
    // Alternatives that hold no number fall back to the declared state value and its default range.
    let fallback = sweep(
        AdapterId::DirectRandom,
        "random = { chance = variable.chance }",
        json!([{ "id": "a", "state": { "variable.chance": 7 }, "uncertainInputs": [{ "path": "variable.chance", "alternatives": ["high", "low"] }] }]),
        &request(&["variable.chance"], 3, false),
    );
    let values: Vec<f64> = fallback.body.points.iter().map(|point| point.value).collect();
    assert_eq!(values, [0.0, 7.0, 14.0]);
    assert_eq!(fallback.defaulted_ranges.len(), 1);
}

fn death_files() -> Vec<hoi4_core::files::ScannedFile> {
    vec![scanned("common/decisions/010_death.txt", DECISIONS)]
}

fn death_source() -> SourceInput {
    SourceInput { path: Some("common/decisions/010_death.txt".to_string()), ..SourceInput::default() }
}

#[test]
fn a_decision_sweep_spreads_the_requested_steps_over_a_default_range() {
    let result = sweep_files(
        death_files(),
        AdapterId::DecisionAiWillDo,
        &death_source(),
        &["death_consume_another_island"],
        json!([{ "id": "ger", "state": { "variable.death_souls": 10 } }]),
        &request(&["variable.death_souls"], 5, false),
    )
    .expect("sweep");
    assert_eq!(result.body.points.len(), 5);
    assert_eq!(
        result.defaulted_ranges,
        [DefaultedSweepRange { scenario_id: "ger".into(), path: "variable.death_souls".into(), current: 10.0, min: 0.0, max: 20.0 }]
    );
    let raw: Vec<Option<f64>> = result.body.points.iter().map(|point| point.candidates[0].raw_value).collect();
    assert_eq!(raw, [Some(0.0), Some(0.0), Some(3.0), Some(3.0), Some(3.0)]);
}

#[test]
fn a_declared_range_gets_the_steps_and_no_default() {
    let result = sweep_files(
        death_files(),
        AdapterId::DecisionAiWillDo,
        &death_source(),
        &["death_consume_another_island"],
        json!([{ "id": "ger", "state": { "variable.death_souls": 10 }, "uncertainInputs": [{ "path": "variable.death_souls", "range": { "min": 0, "max": 4 } }] }]),
        &request(&["variable.death_souls"], 5, false),
    )
    .expect("sweep");
    assert_eq!(result.body.points.len(), 5);
    assert!(result.defaulted_ranges.is_empty());
}

#[test]
fn a_timed_mission_stays_on_the_mission_adapter() {
    let result = sweep_files(
        death_files(),
        AdapterId::MissionAiWillDo,
        &death_source(),
        &["death_timed_mission"],
        json!([{ "id": "ger", "state": { "variable.death_souls": 10 } }]),
        &request(&["variable.death_souls"], 5, false),
    )
    .expect("sweep");
    assert_eq!(result.body.points.len(), 5);
    assert_eq!(result.body.points[0].candidates[0].id, "death_timed_mission");
}

#[test]
fn rank_reversals_name_the_interval_and_the_breakpoints_are_its_two_points() {
    let result = sweep(
        AdapterId::EventOptionAiChance,
        "country_event = { id = rev.1 option = { name = rev.1.a ai_chance = { base = variable.pressure modifier = { factor = 2 check_variable = { var = pressure value = 7 compare = greater_than } } } } option = { name = rev.1.b ai_chance = { base = 5 } } }",
        json!([{ "id": "flip", "state": {}, "uncertainInputs": [{ "path": "variable.pressure", "range": { "min": 0, "max": 20 } }] }]),
        &request(&["variable.pressure"], 6, false),
    );
    assert_eq!(
        result.body.rank_reversals,
        [RankReversal {
            scenario_id: "flip".into(),
            path: "variable.pressure".into(),
            between: (4.0, 6.999999993),
            before_leader: "rev.1.b".into(),
            after_leader: "rev.1.a".into()
        }]
    );
    let breakpoints: Vec<f64> = result.body.breakpoints.iter().map(|point| point.value).collect();
    assert_eq!(breakpoints, [4.0, 6.999999993]);
    // The threshold of the surface is part of the swept values, with a neighbour on either side.
    let values: Vec<f64> = result.body.points.iter().map(|point| point.value).collect();
    assert!(values.contains(&7.0) && values.contains(&7.000000007) && values.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn the_reversal_search_can_be_switched_off() {
    let mut off = request(&["variable.pressure"], 6, false);
    off.find_rank_reversals = false;
    let result = sweep(
        AdapterId::EventOptionAiChance,
        "country_event = { id = rev.1 option = { name = rev.1.a ai_chance = { base = variable.pressure } } option = { name = rev.1.b ai_chance = { base = 5 } } }",
        json!([{ "id": "flip", "state": {}, "uncertainInputs": [{ "path": "variable.pressure", "range": { "min": 0, "max": 20 } }] }]),
        &off,
    );
    assert!(result.body.rank_reversals.is_empty() && result.body.breakpoints.is_empty());
    assert_eq!(result.body.points.len(), 6);
}

// ---------------------------------------------------------------------------------------------
// Range defaulting and the values of a range
// ---------------------------------------------------------------------------------------------

#[test]
fn the_default_range_runs_from_zero_to_twice_the_current_value() {
    assert_eq!(default_range(10.0), (0.0, 20.0));
    assert_eq!(default_range(0.0), (0.0, 1.0));
    assert_eq!(default_range(-4.0), (-8.0, 0.0));
    assert_eq!(default_range(0.5), (0.0, 1.0));
}

#[test]
fn zero_and_negative_state_values_get_their_own_default_ranges_reported_once_per_path() {
    let result = sweep(
        AdapterId::EventOptionAiChance,
        "country_event = { id = neg.1 option = { name = neg.1.a ai_chance = { base = variable.a } } option = { name = neg.1.b ai_chance = { base = variable.b } } }",
        json!([{ "id": "zero", "state": { "variable.a": 0, "variable.b": -4 } }]),
        &request(&["variable.a", "variable.b"], 3, false),
    );
    let ranges: Vec<(&str, f64, f64, f64)> = result.defaulted_ranges.iter().map(|item| (item.path.as_str(), item.current, item.min, item.max)).collect();
    assert_eq!(ranges, [("variable.a", 0.0, 0.0, 1.0), ("variable.b", -4.0, -8.0, 0.0)]);
    let values: Vec<f64> = result.body.points.iter().map(|point| point.value).collect();
    assert_eq!(values, [0.0, 0.5, 1.0, -8.0, -4.0, 0.0]);
}

#[test]
fn a_range_has_evenly_spread_steps_and_a_degenerate_range_one_value() {
    assert_eq!(range_values(10.0, 90.0, 3), [10.0, 50.0, 90.0]);
    assert_eq!(range_values(30.0, 30.0, 4), [30.0]);
    assert_eq!(range_values(0.0, 1.0, 0), Vec::<f64>::new());
    // One step over a real range divides by zero, as the TypeScript does.
    assert!(range_values(10.0, 90.0, 1)[0].is_nan());
    assert_eq!(range_values(0.0, 1.0, 3), [0.0, 0.5, 1.0]);
    assert_eq!(range_values(-2.0, 2.0, 5), [-2.0, -1.0, 0.0, 1.0, 2.0]);
}

#[test]
fn distinct_sorted_values_follow_set_semantics() {
    assert_eq!(distinct_sorted(vec![3.0, 1.0, 3.0, 2.0]), [1.0, 2.0, 3.0]);
    let zeros = distinct_sorted(vec![-0.0, 0.0, 1.0]);
    assert_eq!(zeros.len(), 2);
    assert!(zeros[0].is_sign_positive());
    assert_eq!(distinct_sorted(vec![f64::NAN, 1.0, f64::NAN]).len(), 2);
    assert_eq!(distinct_sorted(vec![0.1 + 0.2, 0.3]).len(), 2);
}

// ---------------------------------------------------------------------------------------------
// Refusals and cancellation
// ---------------------------------------------------------------------------------------------

#[test]
fn a_path_without_a_range_alternatives_or_numeric_value_is_refused() {
    let outcome = sweep_files(
        Vec::new(),
        AdapterId::DirectRandom,
        &inline("random = { chance = variable.chance }"),
        &[],
        json!([{ "id": "none", "state": { "variable.chance": "text" } }]),
        &request(&["variable.chance"], 3, false),
    );
    let Err(SweepError::Service(error)) = outcome else { panic!("expected a refusal") };
    assert_eq!(error.code, "PROBABILITY_SWEEP_RANGE_REQUIRED");
    assert_eq!(error.message, "Every sweep path requires a scenario range, numeric alternatives, or numeric state value");
    assert_eq!(error.details, Some([("scenarioId".to_string(), json!("none")), ("path".to_string(), json!("variable.chance"))].into_iter().collect()));
}

#[test]
fn a_sweep_over_the_point_limit_is_refused_before_any_point_is_evaluated() {
    let outcome = sweep_files(
        Vec::new(),
        AdapterId::DirectRandom,
        &inline("random = { chance = variable.chance }"),
        &[],
        json!([{ "id": "big", "state": { "variable.chance": 3 } }]),
        &request(&["variable.chance"], 300_000, false),
    );
    let Err(SweepError::Service(error)) = outcome else { panic!("expected a refusal") };
    assert_eq!((error.code.as_str(), error.message.as_str()), ("PROBABILITY_SWEEP_LIMIT", "Requested sweep exceeds the analysis point limit"));
    assert_eq!(error.to_json()["details"], json!({ "estimatedPoints": 300000, "limit": 250000 }));
    // Pairwise grids count steps squared for every pair.
    let pairwise = sweep_files(
        Vec::new(),
        AdapterId::DirectRandom,
        &inline("random = { chance = variable.chance }"),
        &[],
        json!([{ "id": "big", "state": { "variable.chance": 3, "variable.other": 1 } }]),
        &request(&["variable.chance", "variable.other"], 600, true),
    );
    let Err(SweepError::Service(error)) = pairwise else { panic!("expected a refusal") };
    assert_eq!(error.to_json()["details"]["estimatedPoints"], json!(360000));
}

#[test]
fn the_expanded_point_count_is_limited_too() {
    let points: Vec<SweepPoint> = (0..MAX_SWEEP_POINTS).map(|index| synthetic("s", "p", index as f64, &[])).collect();
    let Err(SweepError::Service(error)) = check_point(&points, &|| false) else { panic!("expected a refusal") };
    assert_eq!((error.code.as_str(), error.message.as_str()), ("PROBABILITY_SWEEP_LIMIT", "Expanded threshold-aware sweep exceeds the analysis point limit"));
    assert_eq!(error.to_json()["details"], json!({ "limit": 250000 }));
    assert!(check_point(&points[..MAX_SWEEP_POINTS - 1], &|| false).is_ok());
}

#[test]
fn cancellation_is_checked_at_every_1024th_point() {
    let points: Vec<SweepPoint> = (0..2048).map(|index| synthetic("s", "p", index as f64, &[])).collect();
    assert_eq!(check_point(&points[..0], &|| true), Err(SweepError::Cancelled(Cancelled)));
    assert_eq!(check_point(&points[..1024], &|| true), Err(SweepError::Cancelled(Cancelled)));
    assert!(check_point(&points[..1023], &|| true).is_ok());
    assert!(check_point(&points[..1024], &|| false).is_ok());
}

#[test]
fn a_running_sweep_stops_when_the_caller_cancels() {
    let list = scenarios(json!([{ "id": "s", "state": { "variable.chance": 5 } }]));
    let source = inline("random = { chance = variable.chance }");
    let sweep_request = request(&["variable.chance"], 1_100, false);
    let calls = std::cell::Cell::new(0u32);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 1
    };
    let outcome = with_surface(Vec::new(), AdapterId::DirectRandom, &source, &[], |surface, definitions| {
        sweep_surface(surface, &list, definitions, &sweep_request, &cancelled)
    });
    assert_eq!(outcome, Err(SweepError::Cancelled(Cancelled)));
    assert_eq!(calls.get(), 2);
    let finished = with_surface(Vec::new(), AdapterId::DirectRandom, &source, &[], |surface, definitions| {
        sweep_surface(surface, &list, definitions, &sweep_request, &|| false)
    });
    assert_eq!(finished.expect("sweep").body.points.len(), 1_100);
}

// ---------------------------------------------------------------------------------------------
// The summaries on synthetic points
// ---------------------------------------------------------------------------------------------

type Row<'a> = (&'a str, Option<f64>, Option<f64>, Option<f64>);

/// A point of `scenario` and `path` with candidates `(id, raw value, probability, rank)`.
fn synthetic(scenario: &str, path: &str, value: f64, candidates: &[Row<'_>]) -> SweepPoint {
    SweepPoint {
        scenario_id: scenario.to_string(),
        path: path.to_string(),
        value,
        values: None,
        candidates: candidates
            .iter()
            .map(|(id, raw_value, probability, rank)| SweepPointCandidate {
                id: (*id).to_string(),
                raw_value: *raw_value,
                conditional_probability: *probability,
                rank: *rank,
            })
            .collect(),
    }
}

fn gridded(scenario: &str, path: &str, left: (&str, f64), right: (&str, f64), candidates: &[Row<'_>]) -> SweepPoint {
    let mut point = synthetic(scenario, path, left.1, candidates);
    point.values = Some([(left.0.to_string(), left.1), (right.0.to_string(), right.1)].into_iter().collect());
    point
}

#[test]
fn reversals_compare_sorted_neighbours_of_one_group_and_skip_points_without_a_leader() {
    let lead = |id: &'static str| -> Vec<Row<'static>> { vec![(id, None, Some(0.6), Some(1.0)), ("z", None, Some(0.4), Some(2.0))] };
    let points = vec![
        synthetic("s", "p", 2.0, &lead("b")),
        synthetic("s", "p", 0.0, &lead("a")),
        synthetic("t", "p", 0.0, &lead("a")),
        synthetic("s", "p", 1.0, &lead("a")),
        synthetic("t", "p", 1.0, &[("a", None, None, Some(2.0))]),
        synthetic("t", "p", 2.0, &lead("b")),
    ];
    let reversals = discover_reversals(&points);
    assert_eq!(reversals.len(), 1);
    assert_eq!(
        (reversals[0].scenario_id.as_str(), reversals[0].between, reversals[0].before_leader.as_str(), reversals[0].after_leader.as_str()),
        ("s", (1.0, 2.0), "a", "b")
    );
}

type ElasticityRow<'a> = (&'a str, &'a str, (f64, f64), f64, Option<f64>);

#[test]
fn local_elasticities_use_sorted_one_path_neighbours_and_omit_a_zero_midpoint() {
    let points = vec![
        synthetic("s", "p", 3.0, &[("a", Some(6.0), Some(0.6), Some(1.0))]),
        synthetic("s", "p", 1.0, &[("a", Some(2.0), Some(0.2), Some(2.0))]),
        synthetic("s", "p", 1.0, &[("a", Some(2.0), Some(0.2), Some(2.0))]),
        gridded("s", "p", ("p", 2.0), ("q", 2.0), &[("a", Some(99.0), None, None)]),
        synthetic("s", "q", -1.0, &[("a", Some(1.0), None, None)]),
        synthetic("s", "q", 1.0, &[("a", Some(3.0), None, None)]),
    ];
    let result = local_elasticities(&points);
    let rows: Vec<ElasticityRow<'_>> =
        result.iter().map(|item| (item.path.as_str(), item.metric.as_str(), item.between, item.slope, item.elasticity)).collect();
    assert_eq!(
        rows,
        [
            ("p", "raw_value", (1.0, 3.0), 2.0, Some(1.0)),
            ("p", "conditional_probability", (1.0, 3.0), (0.6f64 - 0.2) / 2.0, Some(((0.6f64 - 0.2) / 2.0 * 2.0) / ((0.2 + 0.6) / 2.0))),
            // The two identical points have no input difference, and the midpoint input of q is zero.
            ("q", "raw_value", (-1.0, 1.0), 1.0, None),
        ]
    );
}

#[test]
fn a_metric_only_one_of_two_neighbours_has_gives_no_elasticity() {
    let points = vec![synthetic("s", "p", 0.0, &[("a", Some(1.0), None, None)]), synthetic("s", "p", 1.0, &[("a", None, Some(0.5), None)])];
    assert!(local_elasticities(&points).is_empty());
}

#[test]
fn pairwise_interactions_are_the_mixed_difference_of_each_grid_cell() {
    let cell = |left: f64, right: f64| gridded("s", "l|r", ("l", left), ("r", right), &[("a", Some(left * right), Some(left + right), Some(1.0))]);
    let points = vec![cell(1.0, 2.0), cell(0.0, 0.0), cell(1.0, 0.0), cell(0.0, 2.0)];
    let result = pairwise_interactions(&points);
    assert_eq!(result.len(), 2);
    assert_eq!((result[0].metric.as_str(), result[0].mixed_difference, result[0].mixed_difference_per_unit), ("raw_value", 2.0, 1.0));
    assert_eq!((result[1].metric.as_str(), result[1].mixed_difference), ("conditional_probability", 0.0));
    assert_eq!(
        (result[0].paths.clone(), result[0].cell.left, result[0].cell.right, result[0].scenario_id.as_str(), result[0].candidate_id.as_str()),
        (("l".to_string(), "r".to_string()), (0.0, 1.0), (0.0, 2.0), "s", "a")
    );
    // A path that is not two names joined by a bar is not a pairwise group.
    let triple = vec![gridded("s", "l|r|x", ("l", 0.0), ("r", 0.0), &[("a", Some(1.0), None, None)])];
    assert!(pairwise_interactions(&triple).is_empty());
}

#[test]
fn candidate_lookups_use_the_last_candidate_of_an_id() {
    let point = synthetic("s", "p", 0.0, &[("a", Some(1.0), None, None), ("a", Some(2.0), Some(0.5), None)]);
    assert_eq!(candidate_metrics(&point, "a"), [("raw_value", 2.0), ("conditional_probability", 0.5)]);
    assert!(candidate_metrics(&point, "missing").is_empty());
    assert_eq!(metric_value(&point, "a", "conditional_probability"), Some(0.5));
}

#[test]
fn coordinates_that_print_alike_share_a_key() {
    assert_eq!(coordinate_key(-0.0), coordinate_key(0.0));
    assert_eq!(coordinate_key(f64::NAN), coordinate_key(-f64::NAN));
    assert_ne!(coordinate_key(0.1 + 0.2), coordinate_key(0.3));
}

// ---------------------------------------------------------------------------------------------
// Recorded output of the TypeScript analyzer
// ---------------------------------------------------------------------------------------------

recorded!(
    sweep_scoped_range,
    sweep_target_band,
    sweep_pairwise,
    sweep_alternatives,
    sweep_alternatives_unsorted_duplicates,
    sweep_default_range,
    sweep_declared_range,
    sweep_mission,
    sweep_rank_reversal,
    sweep_no_reversal_search,
    sweep_default_zero_and_negative,
    sweep_two_scenarios_pairwise_defaults,
    sweep_single_step,
    sweep_degenerate_range,
    sweep_range_required,
    sweep_limit,
);
