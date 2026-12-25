//! Tests of `evaluation.rs`, `value_eval.rs` and `scope_pools.rs`, ported from the evaluation,
//! value, MTTH timing, scope-pool, selection-rule and ranking cases of
//! `tests/unit/probability.test.ts` and `tests/unit/probability-requested-outputs.test.ts`, on
//! synthetic Clausewitz text. Every case goes the way the service goes: files, then `Corpus`,
//! then `discover_weighted_surface`, then `evaluate_surface_scenarios`.

use hoi4_core::canonical::sha256_hex;
use hoi4_core::files::{RootKind, ScannedFile};
use serde_json::{Value, json};

use super::*;
use crate::corpus::{Corpus, TextStore};
use crate::source_analysis::{InlineSource, SourceInput, discover_weighted_surface};

fn scanned(relative: &str, text: &str) -> ScannedFile {
    let bytes = text.as_bytes().to_vec();
    ScannedFile {
        absolute_path: format!("C:/synthetic/{relative}"),
        display_path: format!("mod:{relative}"),
        relative_path: relative.to_string(),
        root_kind: RootKind::Mod,
        load_order: 1,
        size: bytes.len() as u64,
        modified_ms: 0,
        sha256: sha256_hex(&bytes),
        bytes,
        shadowed_by: None,
    }
}

fn inline(text: &str) -> SourceInput {
    SourceInput { inline_clausewitz: Some(text.to_string()), ..SourceInput::default() }
}

fn inline_line(text: &str, line: u32) -> SourceInput {
    SourceInput { inline_clausewitz: Some(text.to_string()), line: Some(line), ..SourceInput::default() }
}

fn inline_identifier(text: &str, identifier: &str) -> SourceInput {
    SourceInput { inline_clausewitz: Some(text.to_string()), identifier: Some(identifier.to_string()), ..SourceInput::default() }
}

fn scenarios(value: Value) -> Vec<Scenario> {
    serde_json::from_value(value).expect("scenarios")
}

fn baseline(state: Value) -> Value {
    json!([{ "id": "baseline", "state": state }])
}

/// Files in, analyses out; the surface and the definitions live only inside this call.
fn analyse_files(
    files: Vec<ScannedFile>,
    adapter: AdapterId,
    source: SourceInput,
    scenario_set: Value,
    pool: &[&str],
    horizon: Option<f64>,
) -> Vec<ScenarioAnalysis> {
    let store = TextStore::new(files);
    let corpus = Corpus::new(&store);
    let inline_source = InlineSource::from_input(&source);
    let document = inline_source.as_ref().map(InlineSource::document);
    let pool: Vec<String> = pool.iter().map(|id| (*id).to_string()).collect();
    let surface = discover_weighted_surface(&corpus, "rev-1", adapter, &source, document.as_ref(), &pool).expect("surface");
    let definitions = Definitions::build(&corpus);
    evaluate_surface_scenarios(&surface, &scenarios(scenario_set), &definitions, horizon)
}

fn analyse(adapter: AdapterId, source: SourceInput, scenario_set: Value) -> Vec<ScenarioAnalysis> {
    analyse_files(Vec::new(), adapter, source, scenario_set, &[], None)
}

fn probabilities(analysis: &ScenarioAnalysis) -> Vec<Option<f64>> {
    analysis.candidates.iter().map(|candidate| candidate.conditional_probability.flatten()).collect()
}

fn raw_values(analysis: &ScenarioAnalysis) -> Vec<Option<f64>> {
    analysis.candidates.iter().map(|candidate| candidate.raw_value.clone().flatten().map(|value| value.0.to_number())).collect()
}

fn codes(items: &[Unresolved]) -> Vec<&str> {
    items.iter().map(|item| item.code.as_str()).collect()
}

fn rounded(value: Option<f64>) -> Option<f64> {
    value.map(|value| (value * 10_000.0).round() / 10_000.0)
}

const FOCUS_SOURCE: &str = "focus_tree = {
 id = sample
 focus = { id = first ai_will_do = { factor = 1 } }
 focus = { id = second ai_will_do = { factor = 2 } }
}";

#[test]
fn evaluates_focus_score_races_and_event_option_proportional_pools_independently() {
    let focus = analyse_files(
        Vec::new(),
        AdapterId::NationalFocusAiWillDo,
        inline(FOCUS_SOURCE),
        baseline(json!({ "focus.external_factors_complete": true })),
        &["first", "second"],
        None,
    );
    assert_eq!(probabilities(&focus[0]), vec![Some(0.25), Some(0.75)]);
    assert_eq!(focus[0].support_level, SupportLevel::Exact);

    let event = analyse(
        AdapterId::EventOptionAiChance,
        inline(
            "country_event = {
 id = sample.1
 option = { name = sample.1.a ai_chance = { base = 1 } }
 option = { name = sample.1.b ai_chance = { base = 3 } }
}",
        ),
        baseline(json!({})),
    );
    assert_eq!(probabilities(&event[0]), vec![Some(0.25), Some(0.75)]);
    assert_eq!(event[0].pool_total.as_ref().map(|total| total.0.to_number()), Some(4.0));
    assert!(event[0].pool_complete);
}

#[test]
fn binds_chained_from_scopes_and_enumerates_dynamic_scope_pools() {
    let source = "country_event = {
 id = scoped.1
 option = {
  name = scoped.1.a
  ai_chance = {
   base = 1
   modifier = {
    factor = 4
    FROM = {
     check_variable = { var = pressure value = 5 compare = greater_than_or_equals }
     FROM = { tag = FRA }
    }
   }
  }
 }
 option = { name = scoped.1.b ai_chance = { base = 1 } }
}";
    let set = json!([{
        "id": "bound",
        "actor": "ROOT_TAG",
        "state": {},
        "eventTargets": { "coordinator": "origin_owner" },
        "scopes": {
            "FROM": { "id": "origin", "actor": "GER", "state": { "variable.pressure": 7 } },
            "FROM.FROM": { "id": "origin_owner", "actor": "FRA", "state": {} }
        },
        "scopePools": [
            {
                "id": "destination", "bindAs": "FROM", "selection": "uniform", "complete": true,
                "filter": { "inlineClausewitz": "event_target:coordinator = { tag = FRA } FROM = { is_ai = yes check_variable = { var = access value = 1 compare = greater_than_or_equals } }" },
                "candidates": [
                    { "id": "AAA", "actor": "AAA", "state": { "is_ai": true, "variable.access": 2 } },
                    { "id": "BBB", "actor": "BBB", "state": { "is_ai": false, "variable.access": 3 } },
                    { "id": "CCC", "actor": "CCC", "state": { "is_ai": true, "variable.access": 1 } }
                ]
            },
            {
                "id": "opposition", "bindAs": "FROM", "selection": "enumeration", "complete": true,
                "filter": { "inlineClausewitz": "FROM = { has_country_flag = opposition }" },
                "candidates": [
                    { "id": "AAA", "actor": "AAA", "state": {}, "flags": [] },
                    { "id": "BBB", "actor": "BBB", "state": {}, "flags": ["opposition"] }
                ]
            },
            {
                "id": "relief_donor", "bindAs": "FROM", "selection": "proportional_categorical", "complete": true,
                "filter": { "inlineClausewitz": "FROM = { check_variable = { var = relief_ready value = 1 compare = greater_than_or_equals } }" },
                "candidates": [
                    { "id": "AAA", "actor": "AAA", "state": { "variable.relief_ready": 1, "variable.donor_weight": 1 }, "weight": "FROM.donor_weight" },
                    { "id": "CCC", "actor": "CCC", "state": { "variable.relief_ready": 1, "variable.donor_weight": 3 }, "weight": "FROM.donor_weight" }
                ]
            }
        ]
    }]);
    let result = analyse(AdapterId::EventOptionAiChance, inline(source), set);
    assert_eq!(probabilities(&result[0]), vec![Some(0.8), Some(0.2)]);
    let pools = result[0].scope_pools.as_ref().expect("pools");
    let pool = |id: &str| pools.iter().find(|pool| pool.id == id).expect("pool");
    let destination = pool("destination");
    assert_eq!(destination.eligible_candidate_ids, vec!["AAA", "CCC"]);
    assert!(destination.unresolved_candidate_ids.is_empty());
    let destination_probabilities: Vec<(String, Option<f64>)> =
        destination.candidates.iter().map(|candidate| (candidate.id.clone(), candidate.conditional_probability)).collect();
    assert_eq!(destination_probabilities, vec![("AAA".to_string(), Some(0.5)), ("BBB".to_string(), Some(0.0)), ("CCC".to_string(), Some(0.5))]);
    assert_eq!(pool("opposition").eligible_candidate_ids, vec!["BBB"]);
    assert!(pool("opposition").pool_total.is_none());
    let donors: Vec<(String, Option<f64>)> =
        pool("relief_donor").candidates.iter().map(|candidate| (candidate.id.clone(), candidate.conditional_probability)).collect();
    assert_eq!(donors, vec![("AAA".to_string(), Some(0.25)), ("CCC".to_string(), Some(0.75))]);
    assert_eq!(pool("relief_donor").pool_total.as_ref().map(|total| total.0.to_number()), Some(4.0));
    assert_eq!(result[0].support_level, SupportLevel::Exact);
    assert!(result[0].unresolved.is_empty(), "{:?}", result[0].unresolved);
}

#[test]
fn a_scope_pool_that_binds_root_evaluates_the_filter_in_the_candidate() {
    let pool = |bind_as: &str| {
        json!([{
            "id": "root_scoped", "scopePools": [{
                "id": "countries", "bindAs": bind_as, "selection": "enumeration", "complete": true,
                "filter": { "inlineClausewitz": "ROOT = { has_country_flag = rootflag }" },
                "candidates": [
                    { "id": "AAA", "state": {}, "flags": ["rootflag"] },
                    { "id": "BBB", "state": {}, "flags": [] }
                ]
            }],
            "state": {}, "flags": ["rootflag"]
        }])
    };
    let rooted = analyse(AdapterId::DirectRandom, inline("random = { chance = 10 }"), pool("ROOT"));
    let rooted_pool = &rooted[0].scope_pools.as_ref().unwrap()[0];
    assert_eq!(rooted_pool.eligible_candidate_ids, vec!["AAA"]);
    // Bound as THIS, ROOT is the scenario, whose flag every candidate shares.
    let unrooted = analyse(AdapterId::DirectRandom, inline("random = { chance = 10 }"), pool("THIS"));
    assert_eq!(unrooted[0].scope_pools.as_ref().unwrap()[0].eligible_candidate_ids, vec!["AAA", "BBB"]);
}

#[test]
fn enumerates_thousands_of_dynamic_candidates_without_truncation() {
    let candidates: Vec<Value> =
        (0..2_048).map(|index| json!({ "id": format!("country_{index:04}"), "actor": format!("C{index:04}"), "state": { "is_ai": index % 2 == 0 } })).collect();
    let set = json!([{
        "id": "baseline", "state": {},
        "scopePools": [{
            "id": "destinations", "bindAs": "FROM", "selection": "enumeration", "complete": true,
            "filter": { "inlineClausewitz": "FROM = { is_ai = yes }" },
            "candidates": candidates
        }]
    }]);
    let result = analyse(AdapterId::DirectRandom, inline("random = { chance = 50 }"), set);
    let pool = &result[0].scope_pools.as_ref().unwrap()[0];
    assert_eq!(pool.candidates.len(), 2_048);
    assert_eq!(pool.eligible_candidate_ids.len(), 1_024);
    assert_eq!(probabilities(&result[0]), vec![Some(0.5)]);
}

#[test]
fn scope_pool_problems_are_reported_instead_of_normalised_over() {
    let candidate_set = |selection: &str, complete: bool, filter: Option<&str>, weights: [Value; 2]| {
        let mut pool = json!({
            "id": "pool", "bindAs": "FROM", "selection": selection, "complete": complete,
            "candidates": [
                { "id": "AAA", "state": { "ok": true }, "weight": weights[0] },
                { "id": "BBB", "state": { "ok": true }, "weight": weights[1] }
            ]
        });
        if let Some(filter) = filter {
            pool["filter"] = json!({ "inlineClausewitz": filter });
        }
        json!([{ "id": "s", "state": {}, "scopePools": [pool] }])
    };
    let pool_of = |result: &[ScenarioAnalysis]| result[0].scope_pools.as_ref().unwrap()[0].clone();
    let source = || inline("random = { chance = 10 }");

    // An incomplete catalog cannot be normalised.
    let incomplete = pool_of(&analyse(AdapterId::DirectRandom, source(), candidate_set("proportional_categorical", false, None, [json!(1), json!(3)])));
    assert!(codes(&incomplete.unresolved).contains(&"SCOPE_POOL_INCOMPLETE"));
    assert!(incomplete.candidates.iter().all(|candidate| candidate.conditional_probability.is_none()));

    // A negative weight is unresolved, and so is a weight that names nothing declared.
    let negative = pool_of(&analyse(AdapterId::DirectRandom, source(), candidate_set("proportional_categorical", true, None, [json!(-1), json!(3)])));
    assert!(codes(&negative.unresolved).contains(&"SCOPE_POOL_WEIGHT_UNRESOLVED"));
    assert!(negative.pool_total.is_none());
    let unknown =
        pool_of(&analyse(AdapterId::DirectRandom, source(), candidate_set("proportional_categorical", true, None, [json!("no.such.weight"), json!(3)])));
    assert_eq!(unknown.unresolved.iter().filter(|item| item.code == "SCOPE_POOL_WEIGHT_UNRESOLVED").count(), 1);
    assert_eq!(unknown.unresolved_candidate_ids, vec!["AAA"]);

    // No eligible candidate with a positive weight leaves nothing to divide by.
    let zero =
        pool_of(&analyse(AdapterId::DirectRandom, source(), candidate_set("proportional_categorical", true, Some("FROM = { ok = no }"), [json!(1), json!(3)])));
    assert!(codes(&zero.unresolved).contains(&"SCOPE_POOL_ZERO_TOTAL"));
    assert!(zero.eligible_candidate_ids.is_empty());

    // A filter without a trigger block is invalid, and every candidate stays unresolved.
    let invalid = pool_of(&analyse(AdapterId::DirectRandom, source(), candidate_set("enumeration", true, Some("filter = 5"), [json!(1), json!(1)])));
    assert!(codes(&invalid.unresolved).contains(&"SCOPE_POOL_FILTER_INVALID"));
    assert!(invalid.candidates.iter().all(|candidate| candidate.eligibility == TriState::Unresolved));
    assert!(invalid.pool_total.is_none());

    // Uniform pools ignore the declared weights; a scripted trigger filter reads the named trigger.
    let uniform = pool_of(&analyse(AdapterId::DirectRandom, source(), candidate_set("uniform", true, None, [json!(100), json!(1)])));
    assert_eq!(uniform.candidates.iter().map(|candidate| candidate.conditional_probability).collect::<Vec<_>>(), vec![Some(0.5), Some(0.5)]);
    let scripted = pool_of(&analyse_files(
        vec![scanned("common/scripted_triggers/pool_triggers.txt", "pool_is_ok = { FROM = { ok = yes } }")],
        AdapterId::DirectRandom,
        source(),
        json!([{ "id": "s", "state": {}, "scopePools": [{
            "id": "pool", "bindAs": "FROM", "selection": "enumeration", "complete": true,
            "filter": { "scriptedTrigger": "pool_is_ok" },
            "candidates": [ { "id": "AAA", "state": { "ok": true } }, { "id": "BBB", "state": { "ok": false } } ]
        }] }]),
        &[],
        None,
    ));
    assert_eq!(scripted.eligible_candidate_ids, vec!["AAA"]);
}

#[test]
fn scope_pools_are_ordered_by_id_and_their_candidates_by_id() {
    let set = json!([{ "id": "s", "state": {}, "scopePools": [
        { "id": "zeta", "selection": "enumeration", "complete": true, "candidates": [{ "id": "b", "state": {} }, { "id": "a", "state": {} }] },
        { "id": "alpha", "selection": "enumeration", "complete": true, "candidates": [{ "id": "z", "state": {} }, { "id": "Z", "state": {} }] }
    ] }]);
    let result = analyse(AdapterId::DirectRandom, inline("random = { chance = 10 }"), set);
    let pools = result[0].scope_pools.as_ref().unwrap();
    assert_eq!(pools.iter().map(|pool| pool.id.as_str()).collect::<Vec<_>>(), vec!["alpha", "zeta"]);
    assert_eq!(pools[0].candidates.iter().map(|candidate| candidate.id.as_str()).collect::<Vec<_>>(), vec!["Z", "z"]);
    assert_eq!(pools[1].bind_as, "THIS");
}

#[test]
fn keeps_ast_provenance_on_candidates_and_trace_steps() {
    let source = "country_event = {
 id = diagnostics.1
 option = {
  name = diagnostics.1.a
  ai_chance = {
   base = 0
   modifier = { factor = 2 has_war = yes }
   modifier = { factor = 2 has_war = yes }
   modifier = { factor = 3 has_war = yes }
  }
 }
 option = { name = diagnostics.1.b ai_chance = { base = 10 } }
}";
    let result = analyse(AdapterId::EventOptionAiChance, inline(source), json!([{ "id": "war", "state": { "has_war": true } }]));
    let first = &result[0].candidates[0];
    assert!(first.provenance[0].ast_path.is_some());
    assert!(first.trace.iter().any(|step| step.provenance.as_ref().is_some_and(|provenance| provenance.ast_path.is_some())));
    let modifier_steps: Vec<&ValueTraceStep> = first.trace.iter().filter(|step| step.operation == TraceOperation::Factor).collect();
    assert_eq!(modifier_steps.len(), 3);
    assert_eq!(modifier_steps[0].applied, TriState::True);
    assert!(modifier_steps[0].condition_expression.as_deref().is_some_and(|text| text.contains("has_war")));
    assert_eq!(first.raw_value.clone().flatten().map(|value| value.0.to_number()), Some(0.0));
    // The second modifier's path differs from the first's although both have the same key.
    let paths: Vec<Option<Vec<String>>> =
        modifier_steps.iter().map(|step| step.provenance.as_ref().and_then(|provenance| provenance.ast_path.clone())).collect();
    assert!(paths.iter().all(Option::is_some));
    assert_ne!(paths[0], paths[1]);
}

#[test]
fn withholds_non_finite_values() {
    let result = analyse(AdapterId::DirectRandom, inline("random = { chance = 1e309 }"), baseline(json!({})));
    let candidate = &result[0].candidates[0];
    assert_eq!(candidate.conditional_probability, Some(None));
    assert!(candidate.raw_value.is_none());
    assert!(codes(&candidate.unresolved).contains(&"VALUE_NON_FINITE"));
    assert_eq!(candidate.support_level, SupportLevel::Unsupported);

    // A chain that overflows after finite operands is withheld too.
    let chain = analyse(
        AdapterId::EventOptionAiChance,
        inline("country_event = { id = big.1 option = { name = big.1.a ai_chance = { base = 1e300 modifier = { factor = 1e300 always = yes } } } }"),
        baseline(json!({})),
    );
    assert!(codes(&chain[0].candidates[0].unresolved).contains(&"VALUE_NON_FINITE"));
    assert_eq!(chain[0].candidates[0].conditional_probability, Some(None));
    assert!(chain[0].candidates[0].raw_value.is_none());
}

#[test]
fn reports_unresolved_scheduled_timing_intervals() {
    let source = "country_event = { id = schedule.1 trigger = { has_war = yes } mean_time_to_happen = { days = 10 } option = { name = schedule.1.a } }";
    let result = analyse_files(
        Vec::new(),
        AdapterId::EventMeanTimeToHappen,
        inline(source),
        json!([{ "id": "missing-war-state", "state": {}, "schedule": [{ "atDay": 10, "set": {} }] }]),
        &[],
        Some(20.0),
    );
    let intervals = result[0].timing_intervals.as_ref().expect("intervals");
    assert_eq!(intervals.len(), 2);
    assert!(intervals.iter().all(|interval| interval.eligibility == TriState::Unresolved && interval.effective_mtth_days.is_none()));
    assert!(result[0].candidates[0].cumulative_chance.is_none());
    assert!(result[0].survival_chance.is_none());
    assert!(result[0].unresolved.iter().any(|item| item.candidate_id.as_deref() == Some("schedule.1")));
}

#[test]
fn does_not_normalize_a_filtered_pool_or_run_an_unresolved_score_race() {
    let event_source = "country_event = {
 id = sample.4
 option = { name = sample.4.a ai_chance = { base = 1 } }
 option = { name = sample.4.b ai_chance = { base = 2 } }
 option = { name = sample.4.c ai_chance = { base = 3 } }
}";
    let event = analyse_files(
        Vec::new(),
        AdapterId::EventOptionAiChance,
        inline_identifier(event_source, "sample.4"),
        baseline(json!({})),
        &["sample.4.a", "sample.4.b"],
        None,
    );
    assert!(!event[0].pool_complete);
    assert!(event[0].candidates.iter().all(|candidate| candidate.conditional_probability.flatten().is_none()));
    assert!(event[0].pool_total.is_some());

    let focus = analyse_files(Vec::new(), AdapterId::NationalFocusAiWillDo, inline(FOCUS_SOURCE), baseline(json!({})), &["first", "second"], None);
    assert_eq!(focus[0].support_level, SupportLevel::External);
    assert!(focus[0].candidates.iter().all(|candidate| candidate.support_level == SupportLevel::External));
    assert!(focus[0].candidates.iter().all(|candidate| candidate.conditional_probability == Some(None)));
    assert!(focus[0].unresolved.iter().any(|item| item.code == "FOCUS_EXTERNAL_FACTORS_UNDECLARED"));
}

#[test]
fn keeps_direct_random_independent_and_converts_verified_mtth_medians_into_horizon_chance() {
    let set = baseline(json!({ "has_war": true }));
    let random = analyse(AdapterId::DirectRandom, inline("random = { chance = 25 add_stability = 0.1 }"), set.clone());
    assert_eq!(probabilities(&random[0]), vec![Some(0.25)]);

    let source = "country_event = {
 id = sample.2
 trigger = { has_war = yes }
 mean_time_to_happen = { days = 10 modifier = { factor = 2 has_war = yes } }
 option = { name = sample.2.a }
}";
    let mtth = analyse_files(Vec::new(), AdapterId::EventMeanTimeToHappen, inline(source), set, &[], Some(20.0));
    let candidate = &mtth[0].candidates[0];
    assert_eq!(candidate.effective_mtth_days, Some(20.0));
    assert!((candidate.cumulative_chance.expect("chance") - 0.5).abs() < 1e-12);
    assert!((mtth[0].survival_chance.expect("survival") - 0.5).abs() < 1e-12);
    assert_eq!(mtth[0].horizon_days, Some(20.0));
    let quantiles = candidate.timing_quantiles_days.as_ref().expect("quantiles");
    assert_eq!(quantiles.p50, 20.0);
    assert!((quantiles.p10 - (-20.0 * 0.9f64.log2())).abs() < 1e-12 && quantiles.p90 > quantiles.p50 && quantiles.p95 > quantiles.p90);
    assert_eq!(candidate.timing_model.as_deref(), Some("verified daily discrete checks with median parameter"));
    let intervals = mtth[0].timing_intervals.as_ref().unwrap();
    assert_eq!(intervals.len(), 1);
    assert_eq!((intervals[0].start_day, intervals[0].end_day, intervals[0].effective_mtth_days), (0.0, 20.0, Some(20.0)));
    assert_eq!(mtth[0].support_level, SupportLevel::Exact);
}

const CHAOS_EVENTS: &str = "
add_namespace = chaos
country_event = {
  id = chaos.1
  trigger = { always = yes }
  mean_time_to_happen = { days = 10 modifier = { factor = 2 check_variable = { var = pressure value = 5 compare = greater_than } } }
  option = { name = chaos.1.a trigger = { always = no } ai_chance = { base = 1 } }
  option = { name = chaos.1.b ai_chance = { base = 3 } }
}
";

#[test]
fn computes_the_requested_mtth_metrics_for_an_event_file() {
    let source = SourceInput { path: Some("events/chaos.txt".to_string()), identifier: Some("chaos.1".to_string()), ..SourceInput::default() };
    let files = || vec![scanned("events/chaos.txt", CHAOS_EVENTS)];
    let with_pressure = analyse_files(files(), AdapterId::EventMeanTimeToHappen, source.clone(), baseline(json!({ "variable.pressure": 10 })), &[], Some(20.0));
    assert_eq!(with_pressure[0].candidates[0].effective_mtth_days, Some(20.0));
    assert!(with_pressure[0].candidates[0].cumulative_chance.expect("chance") > 0.0);
    assert_eq!(with_pressure[0].candidates[0].provenance[0].path, "mod:events/chaos.txt");

    // Without the declared variable the modifier is unresolved: the value is an interval, which the
    // candidate analysis does not report as a raw value, and the horizon chance is withheld.

    let without = analyse_files(files(), AdapterId::EventMeanTimeToHappen, source, baseline(json!({})), &[], Some(20.0));
    let candidate = &without[0].candidates[0];
    assert!(candidate.raw_value.is_none());
    assert!(candidate.raw_interval.is_none());
    assert!(candidate.effective_mtth_days.is_none() && candidate.timing_quantiles_days.is_none());
    assert_eq!(without[0].support_level, SupportLevel::Unsupported);
    assert!(!without[0].unresolved.is_empty());
    assert!(without[0].candidates[0].cumulative_chance.is_none());
}

#[test]
fn retains_full_path_probability_for_nested_random_list_candidates() {
    let source = "random_list = {
 25 = { add_stability = 0.1 }
 75 = {
  random_list = {
   1 = { add_war_support = 0.1 }
   3 = { add_political_power = 10 }
  }
 }
}";
    let result = analyse(AdapterId::RandomList, inline_line(source, 4), baseline(json!({})));
    let candidates = &result[0].candidates;
    assert_eq!(candidates.iter().map(|candidate| rounded(candidate.conditional_probability.flatten())).collect::<Vec<_>>(), vec![Some(0.25), Some(0.75)]);
    assert_eq!(candidates.iter().map(|candidate| rounded(candidate.path_probability.flatten())).collect::<Vec<_>>(), vec![Some(0.1875), Some(0.5625)]);
    assert!(candidates.iter().all(|candidate| candidate.provenance.len() >= 2));
    assert!(candidates.iter().all(|candidate| candidate.exact_path_probability.is_some()));
    // The outer list evaluated alone has no parent path: its path probability is not reported.
    let outer = analyse(AdapterId::RandomList, inline_line(source, 1), baseline(json!({})));
    assert_eq!(outer[0].candidates.iter().map(|candidate| rounded(candidate.path_probability.flatten())).collect::<Vec<_>>(), vec![Some(0.25), Some(0.75)]);
}

#[test]
fn unresolved_conditions_withhold_the_raw_value() {
    let source = "country_event = {
 id = interval.1
 option = { name = interval.1.a ai_chance = { base = 2 modifier = { factor = 3 has_war = yes } modifier = { add = 4 has_peace = yes } } }
 option = { name = interval.1.b ai_chance = { base = 1 } }
}";
    let open = analyse(AdapterId::EventOptionAiChance, inline(source), baseline(json!({})));
    assert!(open[0].candidates[0].raw_interval.is_none());
    assert!(!open[0].candidates[0].unresolved.is_empty());
    assert!(open[0].candidates[0].raw_value.is_none());
    assert!(open[0].candidates[0].conditional_probability == Some(None) || open[0].candidates[0].conditional_probability.is_none());
    assert_eq!(open[0].support_level, SupportLevel::Unsupported);
    let applied: Vec<TriState> =
        open[0].candidates[0].trace.iter().filter(|step| step.operation != TraceOperation::Eligibility).map(|step| step.applied).collect();
    assert_eq!(applied, vec![TriState::True, TriState::Unresolved, TriState::Unresolved]);

    let decided = analyse(AdapterId::EventOptionAiChance, inline(source), baseline(json!({ "has_war": true, "has_peace": false })));
    assert_eq!(raw_values(&decided[0]), vec![Some(6.0), Some(1.0)]);
    let skipped: Vec<TriState> = decided[0].candidates[0].trace.iter().filter(|step| step.operation == TraceOperation::Add).map(|step| step.applied).collect();
    assert_eq!(skipped, vec![TriState::False]);
    assert!(decided[0].candidates[0].trace.iter().find(|step| step.operation == TraceOperation::Add).unwrap().after.is_none());
    assert_eq!(probabilities(&decided[0]), vec![Some(6.0 / 7.0), Some(1.0 / 7.0)]);
}

#[test]
fn applies_base_add_factor_and_time_units_in_source_order() {
    let source = "country_event = { id = units.1
 mean_time_to_happen = { days = 1 months = 2 years = 1 factor = 0.5 add = 1 base = 40 days = 2 factor = 3 }
 option = { name = units.1.a }
}";
    let result = analyse(AdapterId::EventMeanTimeToHappen, inline(source), baseline(json!({})));
    // days 1 -> 1 + 60 -> + 365 -> 426, then x0.5 -> 213, +1 -> 214, base 40 resets, +2, x3.
    assert_eq!(raw_values(&result[0]), vec![Some(126.0)]);
    let operations: Vec<TraceOperation> =
        result[0].candidates[0].trace.iter().filter(|step| step.operation != TraceOperation::Eligibility).map(|step| step.operation).collect();
    assert_eq!(
        operations,
        vec![
            TraceOperation::Add,
            TraceOperation::Add,
            TraceOperation::Add,
            TraceOperation::Factor,
            TraceOperation::Add,
            TraceOperation::Base,
            TraceOperation::Add,
            TraceOperation::Factor
        ]
    );
}

#[test]
fn a_chain_of_declared_values_adds_up_and_an_mtth_loop_is_refused() {
    let files = || {
        vec![
            scanned("common/script_constants/weights.txt", "weights = { big = 8 }"),
            scanned("common/mtth/helpers.txt", "helper_days = { days = 4 modifier = { factor = 2 always = yes } }\nloop_a = { days = mtth:loop_a }"),
            scanned(
                "events/local.txt",
                "@bonus = 3\ncountry_event = { id = local.1\n mean_time_to_happen = { days = @bonus add = constant:weights.big add = mtth:helper_days add = variable_value add = var:other } option = { name = local.1.a } }\ncountry_event = { id = local.2\n mean_time_to_happen = { days = mtth:loop_a } option = { name = local.2.a } }",
            ),
        ]
    };
    let source =
        |identifier: &str| SourceInput { path: Some("events/local.txt".to_string()), identifier: Some(identifier.to_string()), ..SourceInput::default() };
    let set = baseline(json!({ "variable_value": "0.25", "variable.other": 1 }));
    let sum = analyse_files(files(), AdapterId::EventMeanTimeToHappen, source("local.1"), set.clone(), &[], None);
    assert_eq!(raw_values(&sum[0]), vec![Some(22.25)]);
    assert!(sum[0].candidates[0].unresolved.is_empty(), "{:?}", sum[0].candidates[0].unresolved);
    let looped = analyse_files(files(), AdapterId::EventMeanTimeToHappen, source("local.2"), set, &[], None);
    assert!(codes(&looped[0].candidates[0].unresolved).contains(&"MTTH_RECURSION"));
    // The unresolved operand is skipped, so the loop body keeps its start value of 1 (as in the TypeScript).
    assert_eq!(raw_values(&looped[0]), vec![Some(1.0)]);
}

#[test]
fn candidate_overrides_decide_eligibility_but_not_the_modifiers() {
    let source = "country_event = { id = override.1
 option = { name = override.1.a ai_chance = { base = 1 modifier = { factor = 10 always = yes } } }
 option = { name = override.1.b ai_chance = { base = 1 } }
}";
    let forced_out =
        analyse(AdapterId::EventOptionAiChance, inline(source), json!([{ "id": "s", "state": {}, "candidateOverrides": { "override.1.a": false } }]));
    assert_eq!(forced_out[0].candidates[0].eligibility, TriState::False);
    assert_eq!(raw_values(&forced_out[0]), vec![Some(0.0), Some(1.0)]);
    assert_eq!(probabilities(&forced_out[0]), vec![Some(0.0), Some(1.0)]);
    assert_eq!(forced_out[0].summary.impossible_outcomes, vec!["override.1.a"]);
    // Forced in, the modifier of the same candidate still evaluates its own condition.
    let forced_in =
        analyse(AdapterId::EventOptionAiChance, inline(source), json!([{ "id": "s", "state": {}, "candidateOverrides": { "override.1.a": true } }]));
    assert_eq!(forced_in[0].candidates[0].eligibility, TriState::True);
    assert_eq!(raw_values(&forced_in[0]), vec![Some(10.0), Some(1.0)]);
}

#[test]
fn alternatives_expand_into_bounded_intervals_and_ranges_use_source_thresholds() {
    let source = "country_event = { id = bounded.1
 option = { name = bounded.1.a ai_chance = { base = 1 modifier = { factor = 5 check_variable = { var = pressure value = 5 compare = greater_than } } } }
 option = { name = bounded.1.b ai_chance = { base = 1 } }
}";
    let alternatives = analyse(
        AdapterId::EventOptionAiChance,
        inline(source),
        json!([{ "id": "s", "state": {}, "uncertainInputs": [{ "path": "variable.pressure", "alternatives": [1, 10] }] }]),
    );
    let first = &alternatives[0].candidates[0];
    assert_eq!(alternatives[0].support_level, SupportLevel::Bounded);
    assert_eq!(first.support_level, SupportLevel::Bounded);
    assert_eq!(first.raw_interval, Some(MinMax { min: 1.0, max: 5.0 }));
    assert_eq!(first.conditional_probability_interval, Some(LowHigh { low: 0.5, high: 5.0 / 6.0 }));
    assert_eq!(first.eligibility, TriState::True);
    // The second option is one value in both branches, its probability an interval.
    assert!(alternatives[0].candidates[1].raw_value.is_some());
    assert_eq!(alternatives[0].candidates[1].conditional_probability_interval, Some(LowHigh { low: 1.0 / 6.0, high: 0.5 }));

    // A single alternative is exact, not bounded.
    let single = analyse(
        AdapterId::EventOptionAiChance,
        inline(source),
        json!([{ "id": "s", "state": {}, "uncertainInputs": [{ "path": "variable.pressure", "alternatives": [10] }] }]),
    );
    assert_eq!(single[0].support_level, SupportLevel::Exact);
    assert_eq!(probabilities(&single[0]), vec![Some(5.0 / 6.0), Some(1.0 / 6.0)]);

    // A range is bounded even when it contains one point, and unresolved distributions or inputs say so.
    let unresolved_inputs = analyse(
        AdapterId::EventOptionAiChance,
        inline(source),
        json!([{ "id": "s", "state": { "variable.pressure": 10 }, "uncertainInputs": [
            { "path": "variable.a", "distribution": { "kind": "uniform", "min": 0, "max": 1 } },
            { "path": "variable.b", "unresolved": true },
            { "path": "variable.c" }
        ] }]),
    );
    assert_eq!(codes(&unresolved_inputs[0].unresolved).iter().filter(|code| **code == "DISTRIBUTION_REQUIRES_SIMULATION").count(), 3); // once at the scenario, once more in each of the two candidates
    assert!(codes(&unresolved_inputs[0].unresolved).contains(&"SCENARIO_INPUT_UNRESOLVED"));
}

#[test]
fn the_branch_limit_stops_the_expansion_and_says_so() {
    let alternatives: Vec<i32> = (0..65).collect();
    let set = json!([{ "id": "s", "state": {}, "uncertainInputs": [
        { "path": "variable.a", "alternatives": alternatives },
        { "path": "variable.b", "alternatives": alternatives },
        { "path": "variable.c", "alternatives": [0, 1] }
    ] }]);
    // 65 x 65 = 4225 branches exceeds the limit of 4096 at the second input.
    let result = analyse(AdapterId::DirectRandom, inline("random = { chance = 10 }"), set);
    let limit = result[0].unresolved.iter().find(|item| item.code == "SCENARIO_BRANCH_LIMIT").expect("limit");
    assert_eq!(limit.path.as_deref(), Some("variable.b"));
    assert_eq!(limit.details.as_ref().unwrap()["currentBranches"], json!(65));
    assert_eq!(limit.details.as_ref().unwrap()["alternatives"], json!(65));
    assert!(limit.message.contains("4096"));
    assert_eq!(result[0].support_level, SupportLevel::Bounded);

    let within = json!([{ "id": "s", "state": {}, "uncertainInputs": [
        { "path": "variable.a", "alternatives": (0..64).collect::<Vec<i32>>() },
        { "path": "variable.b", "alternatives": (0..64).collect::<Vec<i32>>() }
    ] }]);
    let ok = analyse(AdapterId::DirectRandom, inline("random = { chance = 10 }"), within);
    assert!(!codes(&ok[0].unresolved).contains(&"SCENARIO_BRANCH_LIMIT"));
}

#[test]
fn independent_chance_is_clamped_to_zero_and_one() {
    for (chance, expected) in [("250", 1.0), ("-5", 0.0), ("0", 0.0), ("100", 1.0), ("12.5", 0.125)] {
        let result = analyse(AdapterId::DirectRandom, inline(&format!("random = {{ chance = {chance} }}")), baseline(json!({})));
        assert_eq!(probabilities(&result[0]), vec![Some(expected)], "chance {chance}");
    }
}

#[test]
fn an_event_option_pool_with_no_positive_weight_picks_the_first_option() {
    let source = "country_event = { id = zero.1
 option = { name = zero.1.a ai_chance = { base = 0 } }
 option = { name = zero.1.b ai_chance = { base = 0 } }
}";
    let result = analyse(AdapterId::EventOptionAiChance, inline(source), baseline(json!({})));
    assert_eq!(probabilities(&result[0]), vec![Some(1.0), Some(0.0)]);
    // Another categorical surface has no such fallback.
    let random = analyse(AdapterId::RandomList, inline("random_list = { 0 = { add_stability = 1 } 0 = { add_stability = 2 } }"), baseline(json!({})));
    assert_eq!(probabilities(&random[0]), vec![None, None]);
}

#[test]
fn ranks_by_raw_value_with_id_ties_and_skips_ineligible_candidates() {
    let source = "death_decisions = {
  beta = { ai_will_do = { base = 5 } }
  alpha = { ai_will_do = { base = 5 } }
  gamma = { ai_will_do = { base = 9 } }
  delta = { available = { has_war = yes } ai_will_do = { base = 20 } }
  epsilon = { ai_will_do = { base = 1 } }
  zeta = { ai_will_do = { base = 0.5 } }
}";
    let result = analyse(AdapterId::DecisionAiWillDo, inline(source), baseline(json!({ "has_war": false })));
    let analysis = &result[0];
    let rank = |id: &str| analysis.candidates.iter().find(|candidate| candidate.id == id).unwrap().rank;
    assert_eq!(rank("gamma"), Some(Some(1.0)));
    assert_eq!(rank("alpha"), Some(Some(2.0)));
    assert_eq!(rank("beta"), Some(Some(3.0)));
    assert_eq!(rank("epsilon"), Some(Some(4.0)));
    assert_eq!(rank("zeta"), Some(Some(5.0)));
    assert_eq!(rank("delta"), Some(None));
    assert_eq!(analysis.support_level, SupportLevel::ScoreOnly);
    assert!(analysis.candidates.iter().all(|candidate| candidate.support_level == SupportLevel::ScoreOnly));
    assert_eq!(analysis.summary.top_outcomes, vec!["gamma", "alpha", "beta"]);
    assert_eq!(analysis.summary.bottom_eligible_outcomes, vec!["zeta", "epsilon", "beta"]);
    assert_eq!(analysis.summary.impossible_outcomes, vec!["delta"]);
    assert!(analysis.summary.unresolved_outcomes.is_empty());
    let reversal = analysis.summary.closest_rank_reversal.as_ref().expect("reversal");
    assert_eq!(reversal.candidates, ("gamma".to_string(), "alpha".to_string()));
    assert_eq!((reversal.gap, reversal.metric.as_str()), (4.0, "raw_value"));
    assert_eq!(analysis.summary.dominant_factors, vec!["base 9"]);
    assert!(analysis.pool_total.is_none());
}

#[test]
fn the_summary_names_the_probability_gap_and_the_last_five_applied_factors() {
    let source = "country_event = { id = sum.1
 option = { name = sum.1.a ai_chance = { base = 1 add = 1 add = 1 add = 1 add = 1 add = 1 modifier = { factor = 2 always = yes } } }
 option = { name = sum.1.b ai_chance = { base = 3 } }
 option = { name = sum.1.c ai_chance = { base = 3 } }
}";
    let result = analyse(AdapterId::EventOptionAiChance, inline(source), baseline(json!({})));
    let analysis = &result[0];
    assert_eq!(raw_values(analysis), vec![Some(12.0), Some(3.0), Some(3.0)]);
    assert_eq!(analysis.summary.top_outcomes, vec!["sum.1.a", "sum.1.b", "sum.1.c"]);
    let reversal = analysis.summary.closest_rank_reversal.as_ref().unwrap();
    assert_eq!(reversal.metric, "probability");
    assert!((reversal.gap - (12.0 / 18.0 - 3.0 / 18.0)).abs() < 1e-12);
    assert_eq!(analysis.summary.dominant_factors, vec!["add 1", "add 1", "add 1", "add 1", "factor 2"]);
}

#[test]
fn technology_selection_needs_declared_external_factors_and_applies_the_research_weight_factor() {
    let tech_files = || {
        vec![scanned(
            "common/technologies/test.txt",
            "technologies = {
 tech.1 = { ai_will_do = { base = 10 } }
 tech.2 = { ai_will_do = { base = 10 } }
}",
        )]
    };
    let source = SourceInput { path: Some("common/technologies/test.txt".to_string()), ..SourceInput::default() };
    let pool = ["tech.1", "tech.2"];
    let undeclared = analyse_files(tech_files(), AdapterId::TechnologyAiWillDo, source.clone(), baseline(json!({})), &pool, None);
    assert_eq!(undeclared[0].support_level, SupportLevel::External);
    assert!(codes(&undeclared[0].candidates[0].unresolved).contains(&"TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED"));
    let declared = analyse_files(
        tech_files(),
        AdapterId::TechnologyAiWillDo,
        source.clone(),
        baseline(json!({ "technology.external_factors_complete": true, "research_weight_factor.tech.2": 100, "research_weight_factor.all": "-50" })),
        &pool,
        None,
    );
    // tech.1 takes the `all` factor (x0.5), tech.2 its own (x2): 5 and 20, a uniform score race.
    assert_eq!(raw_values(&declared[0]), vec![Some(5.0), Some(20.0)]);
    let race = probabilities(&declared[0]);
    assert!((race[0].unwrap() - 0.125).abs() < 1e-12 && (race[1].unwrap() - 0.875).abs() < 1e-12, "{race:?}");
    let trace = &declared[0].candidates[0].trace;
    assert!(
        trace
            .iter()
            .any(|step| step.operation == TraceOperation::ExternalFactor && step.note.as_deref().is_some_and(|note| note.contains("research_weight_factor")))
    );
    // A factor below -100 percent never makes the score negative.
    let floor = analyse_files(
        tech_files(),
        AdapterId::TechnologyAiWillDo,
        source.clone(),
        baseline(json!({ "technology.external_factors_complete": true, "research_weight_factor.all": -300 })),
        &pool,
        None,
    );
    assert_eq!(raw_values(&floor[0]), vec![Some(0.0), Some(0.0)]);
}

#[test]
fn focus_factors_and_prerequisites_multiply_the_declared_score() {
    let set = baseline(json!({ "focus.external_factors_complete": true, "focus_factor.first": 4, "focus_prerequisite_completed.first": true }));
    let result = analyse_files(Vec::new(), AdapterId::NationalFocusAiWillDo, inline(FOCUS_SOURCE), set, &["first", "second"], None);
    assert_eq!(raw_values(&result[0]), vec![Some(6.0), Some(2.0)]);
    let steps: Vec<&str> =
        result[0].candidates[0].trace.iter().filter(|step| step.operation == TraceOperation::ExternalFactor).map(|step| step.expression.as_str()).collect();
    assert_eq!(steps, vec!["focus_factor.first", "focus_prerequisite_completed.first"]);
    // The `ai_strategy` spelling is read when the plain one is absent, and `null` counts as absent.
    let alias = analyse_files(
        Vec::new(),
        AdapterId::NationalFocusAiWillDo,
        inline(FOCUS_SOURCE),
        baseline(json!({ "focus.external_factors_complete": true, "focus_factor.second": null, "ai_strategy.focus_factor.second": 3 })),
        &["first", "second"],
        None,
    );
    assert_eq!(raw_values(&alias[0]), vec![Some(1.0), Some(6.0)]);
}

#[test]
fn bounded_range_values_add_every_numeric_constant_inside_the_range() {
    let store = TextStore::new(Vec::new());
    let corpus = Corpus::new(&store);
    let source = inline(
        "country_event = { id = range.1 option = { name = range.1.a trigger = { check_variable = { var = x value = 7 compare = greater_than } } ai_chance = { base = 2 modifier = { factor = 3 check_variable = { var = x value = 50 compare = less_than } } } } }",
    );
    let inline_source = InlineSource::from_input(&source).unwrap();
    let document = inline_source.document();
    let surface = discover_weighted_surface(&corpus, "rev", AdapterId::EventOptionAiChance, &source, Some(&document), &[]).unwrap();
    let values = bounded_range_values(&surface, 0.0, 10.0);
    let near = |threshold: f64| [threshold, threshold - (threshold.abs() * 1e-9).max(1e-9), threshold + (threshold.abs() * 1e-9).max(1e-9)];
    // 0 and 10 are the ends, 2 (base), 7 (the trigger), 3 (factor): each with its neighbours inside the range.
    let mut expected = vec![0.0, 10.0];
    for threshold in [2.0, 3.0, 7.0] {
        expected.extend(near(threshold));
    }
    expected.sort_by(|left, right| left.partial_cmp(right).unwrap());
    assert_eq!(values.len(), expected.len());
    for (value, expected) in values.iter().zip(&expected) {
        assert!((value - expected).abs() < 1e-15, "{value} vs {expected}");
    }
    assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
    // A constant on the boundary gets no neighbour outside the range.
    let edge = bounded_range_values(&surface, 2.0, 7.0);
    assert_eq!(edge.first(), Some(&2.0));
    assert!(edge.iter().all(|value| (2.0..=7.0).contains(value)));
    assert_eq!(edge.last(), Some(&7.0));
    // Only `check_variable` values are breakpoints of a condition.
    let breakpoints = condition_breakpoint_values(&surface, 0.0, 100.0);
    assert_eq!(breakpoints.iter().filter(|value| (**value - 7.0).abs() < 1e-6).count(), 3);
    assert_eq!(breakpoints.iter().filter(|value| (**value - 50.0).abs() < 1e-6).count(), 3);
    assert!(breakpoints.iter().all(|value| (*value - 3.0).abs() > 1e-3 && (*value - 2.0).abs() > 1e-3));
    assert!(condition_breakpoint_values(&surface, 8.0, 40.0).is_empty());
}

#[test]
fn a_stable_js_sort_keeps_equal_elements_in_order_and_survives_an_inconsistent_comparator() {
    let mut pairs = vec![(2, 'a'), (1, 'b'), (2, 'c'), (1, 'd'), (3, 'e')];
    js_sort_by(&mut pairs, |left, right| left.0.cmp(&right.0));
    assert_eq!(pairs.iter().map(|pair| pair.1).collect::<String>(), "bdace");
    let mut nonsense: Vec<u32> = (0..100).collect();
    js_sort_by(&mut nonsense, |left, right| if (left + right) % 2 == 0 { Ordering::Less } else { Ordering::Greater });
    assert_eq!(nonsense.len(), 100);
    let mut empty: Vec<u32> = Vec::new();
    js_sort_by(&mut empty, |left, right| left.cmp(right));
    assert!(empty.is_empty());
}

#[test]
fn evaluates_exact_candidates_with_their_value_probability_and_provenance() {
    let store = TextStore::new(Vec::new());
    let corpus = Corpus::new(&store);
    let source = inline(
        "country_event = { id = exact.1 option = { name = exact.1.a ai_chance = { base = 1 } } option = { name = exact.1.b ai_chance = { base = 3 } } }",
    );
    let inline_source = InlineSource::from_input(&source).unwrap();
    let document = inline_source.document();
    let surface = discover_weighted_surface(&corpus, "rev", AdapterId::EventOptionAiChance, &source, Some(&document), &[]).unwrap();
    let definitions = Definitions::build(&corpus);
    let scenario = &scenarios(baseline(json!({})))[0];
    let evaluated = evaluate_exact_candidates(&surface, scenario, &definitions);
    assert_eq!(evaluated.iter().map(|candidate| candidate.id.as_str()).collect::<Vec<_>>(), vec!["exact.1.a", "exact.1.b"]);
    assert_eq!(evaluated[1].value, Some(Rational::from_int(3)));
    assert_eq!(evaluated[1].probability, Rational::new(3.into(), 4.into()));
    assert_eq!(evaluated[0].trace[0].expression, "implicit true");
    assert_eq!(evaluated[0].trace[0].applied, TriState::True);
    assert!(
        evaluated[0].unresolved.is_empty()
            && evaluated[0].eligibility_unresolved.is_empty()
            && evaluated[0].value_unresolved.is_empty()
            && evaluated[0].external_unresolved.is_empty()
    );
    assert!(evaluated[0].provenance.iter().all(|provenance| provenance.path == "proposed:inline-probability-source.txt"));
    assert!(evaluated[0].path_probability.is_none());
}

#[test]
fn serialises_an_analysis_with_the_typescript_field_names() {
    let result = analyse(AdapterId::DirectRandom, inline("random = { chance = 25 }"), baseline(json!({})));
    let wire = serde_json::to_value(&result[0]).unwrap();
    assert_eq!(wire["id"], "baseline");
    assert_eq!(wire["poolComplete"], true);
    assert_eq!(wire["supportLevel"], "exact");
    let candidate = &wire["candidates"][0];
    assert_eq!(candidate["conditionalProbability"], json!(0.25));
    assert_eq!(candidate["exactConditionalProbability"]["numerator"], "1");
    assert_eq!(candidate["exactConditionalProbability"]["denominator"], "4");
    assert_eq!(candidate["rawValue"]["decimal"], "25");
    assert_eq!(candidate["rank"].as_f64(), Some(1.0));
    assert!(candidate.get("rawInterval").is_none() && candidate.get("pathProbability").is_none());
    assert!(wire.get("scopePools").is_none() && wire.get("horizonDays").is_none() && wire.get("poolTotal").is_none());
}

#[test]
fn an_unconditional_modifier_has_the_always_condition_and_infinite_text_is_not_a_number() {
    let source = "country_event = { id = literal.1
 option = { name = literal.1.a ai_chance = { base = 2 modifier = { factor = 3 } } }
 option = { name = literal.1.b ai_chance = { base = -Infinity } }
 option = { name = literal.1.c ai_chance = { base = NaN } }
 option = { name = literal.1.d ai_chance = { base = infinite_pool } }
}";
    let result = analyse(AdapterId::EventOptionAiChance, inline(source), baseline(json!({})));
    let candidates = &result[0].candidates;
    assert_eq!(candidates[0].trace.iter().find(|step| step.operation == TraceOperation::Factor).unwrap().condition_expression.as_deref(), Some("always"));
    assert_eq!(candidates[0].raw_value.clone().flatten().map(|value| value.0.to_number()), Some(6.0));
    for (index, expected) in [(1, "VALUE_NON_FINITE"), (2, "VALUE_NON_FINITE"), (3, "VALUE_UNRESOLVED")] {
        assert!(codes(&candidates[index].unresolved).contains(&expected), "{index}: {:?}", candidates[index].unresolved);
    }
    // The modifier with a real condition keeps its triples as compact JSON.
    let conditional = analyse(
        AdapterId::EventOptionAiChance,
        inline(
            "country_event = { id = literal.2 option = { name = literal.2.a ai_chance = { base = 1 modifier = { factor = 2 has_war = yes NOT = { num_divisions > 5 } } } } }",
        ),
        baseline(json!({ "has_war": true })),
    );
    let step = conditional[0].candidates[0].trace.iter().find(|step| step.operation == TraceOperation::Factor).unwrap();
    assert_eq!(step.condition_expression.as_deref(), Some(r#"[["has_war","=","yes"],["NOT","=",[["num_divisions",">","5"]]]]"#));
}

// ---------------------------------------------------------------------------------------------
// Scripted triggers inside a scope change, and temporary variables of one evaluation.

fn option_with_modifiers(modifiers: &str) -> SourceInput {
    inline(&format!("country_event = {{ id = t.1 option = {{ name = t.1.a ai_chance = {{ base = 10 {modifiers} }} }} }}"))
}

#[test]
fn a_scripted_trigger_inside_a_scope_change_reads_the_facts_of_that_scope() {
    let triggers = scanned("common/scripted_triggers/example.txt", "example_is_major_realm = { OR = { original_tag = AAA original_tag = BBB } }");
    let source = || option_with_modifiers("modifier = { factor = 0 FROM = { OWNER = { example_is_major_realm = yes } } }");
    let owned_by = |tag: &str| {
        json!([{ "id": tag, "state": {}, "scopes": {
            "FROM": { "id": "target", "state": {} },
            "FROM.OWNER": { "id": tag, "actor": tag, "state": {} },
        } }])
    };
    for (tag, weight) in [("AAA", 0.0), ("CCC", 10.0)] {
        let analyses = analyse_files(vec![triggers.clone()], AdapterId::EventOptionAiChance, source(), owned_by(tag), &[], None);
        assert_eq!(raw_values(&analyses[0]), vec![Some(weight)], "{tag}");
    }
    let without_owner = json!([{ "id": "none", "state": {}, "scopes": { "FROM": { "id": "target", "state": {} } } }]);
    let analyses = analyse_files(vec![triggers], AdapterId::EventOptionAiChance, source(), without_owner, &[], None);
    assert!(analyses[0].unresolved.iter().any(|item| item.message.contains("OWNER")), "{:?}", analyses[0].unresolved);
}

#[test]
fn a_temporary_variable_lives_for_one_evaluation() {
    let compared =
        "modifier = { factor = 2 FROM = { set_temp_variable = { example_theirs = num_divisions } } check_variable = { num_divisions > example_theirs } }";
    let divisions = |mine: u32, theirs: u32| {
        json!([{ "id": "d", "state": { "variable.num_divisions": mine }, "scopes": {
            "FROM": { "id": "other", "state": { "variable.num_divisions": theirs } },
        } }])
    };
    for (mine, theirs, weight) in [(30, 20, 20.0), (10, 20, 10.0)] {
        let analyses = analyse(AdapterId::EventOptionAiChance, option_with_modifiers(compared), divisions(mine, theirs));
        assert_eq!(raw_values(&analyses[0]), vec![Some(weight)], "{mine} against {theirs}");
    }
    let names_the_variable = |modifiers: &str| {
        let analyses = analyse(AdapterId::EventOptionAiChance, option_with_modifiers(modifiers), divisions(30, 20));
        assert!(analyses[0].unresolved.iter().any(|item| item.message.contains("example_theirs")), "{:?}", analyses[0].unresolved);
    };
    // Read before the assignment, assigned from an undeclared fact, and set by an earlier modifier.
    names_the_variable("modifier = { factor = 2 check_variable = { num_divisions > example_theirs } set_temp_variable = { example_theirs = 1 } }");
    names_the_variable("modifier = { factor = 2 set_temp_variable = { example_theirs = undeclared } check_variable = { num_divisions > example_theirs } }");
    names_the_variable(
        "modifier = { factor = 1 set_temp_variable = { example_theirs = 1 } } modifier = { factor = 2 check_variable = { num_divisions > example_theirs } }",
    );
}

#[test]
fn a_collection_size_is_read_from_the_declared_size_or_members() {
    let modifier = "modifier = { factor = 0.5 collection_size = { input = collection:example_neighbours value > 3 } }";
    let declared = |state: Value| analyse(AdapterId::EventOptionAiChance, option_with_modifiers(modifier), baseline(state));
    assert_eq!(raw_values(&declared(json!({ "collection_size.example_neighbours": 2 }))[0]), vec![Some(10.0)]);
    assert_eq!(raw_values(&declared(json!({ "collection_size.example_neighbours": 5 }))[0]), vec![Some(5.0)]);
    assert_eq!(raw_values(&declared(json!({ "collection.example_neighbours": ["a", "b", "c", "d", "e"] }))[0]), vec![Some(5.0)]);
    let missing = declared(json!({}));
    assert!(missing[0].unresolved.iter().any(|item| item.message.contains("example_neighbours")), "{:?}", missing[0].unresolved);
}

#[test]
fn a_counted_iterator_counts_the_declared_members() {
    let modifier = "modifier = { factor = 2 any_neighbor_country = { count > 1 has_war = yes } }";
    let scenario = |wars: [bool; 3]| {
        json!([{ "id": "n", "state": { "collection.neighbor_country": ["AAA", "BBB", "CCC"] }, "scopes": {
            "AAA": { "id": "AAA", "state": { "has_war": wars[0] } },
            "BBB": { "id": "BBB", "state": { "has_war": wars[1] } },
            "CCC": { "id": "CCC", "state": { "has_war": wars[2] } },
        } }])
    };
    for (wars, weight) in [([true, true, false], 20.0), ([true, false, false], 10.0)] {
        let analyses = analyse(AdapterId::EventOptionAiChance, option_with_modifiers(modifier), scenario(wars));
        assert_eq!(raw_values(&analyses[0]), vec![Some(weight)], "{wars:?}");
    }
    let missing = analyse(AdapterId::EventOptionAiChance, option_with_modifiers(modifier), baseline(json!({})));
    assert!(missing[0].unresolved.iter().any(|item| item.message.contains("neighbor_country")), "{:?}", missing[0].unresolved);
}
