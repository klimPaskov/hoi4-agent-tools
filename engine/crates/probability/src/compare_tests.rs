//! Tests of `compare.rs`, ported from the comparison cases of `tests/unit/probability.test.ts`
//! ("attributes an acceptance-band regression during before-and-after comparison") and
//! `tests/acceptance/probability-acceptance.test.ts` (identity comparison without regressions,
//! attribution of a changed source term). The analyses are built by hand: the source scan that
//! produced them in the TypeScript tests belongs to `source_analysis.rs`.

use serde_json::json;

use super::*;
use crate::model::{Provenance, RationalJson, ScenarioSummary, SupportLevel, TraceOperation, TriState, Unresolved, ValueTraceStep};
use crate::rational::Rational;

fn rational(value: f64) -> RationalJson {
    RationalJson(Rational::from_f64(value).expect("a finite number"))
}

fn step(expression: &str, value: f64, path: &str) -> ValueTraceStep {
    ValueTraceStep {
        operation: TraceOperation::Base,
        expression: expression.to_string(),
        applied: TriState::True,
        value: Some(rational(value).0.to_json()),
        before: None,
        after: Some(rational(value).0.to_json()),
        provenance: Some(Provenance {
            path: path.to_string(),
            root_kind: "mod".to_string(),
            load_order: 1,
            source_hash: "hash".to_string(),
            location: None,
            ast_path: Some(vec!["country_event".to_string(), "option".to_string(), "ai_chance".to_string(), "base".to_string()]),
            symbol: None,
            helper_chain: None,
        }),
        condition_expression: None,
        note: None,
    }
}

fn candidate(id: &str, raw: f64, probability: f64, rank: f64) -> CandidateAnalysis {
    CandidateAnalysis {
        id: id.to_string(),
        eligibility: TriState::True,
        support_level: SupportLevel::Exact,
        raw_value: Some(Some(rational(raw))),
        raw_interval: None,
        conditional_probability: Some(Some(probability)),
        exact_conditional_probability: None,
        path_probability: None,
        exact_path_probability: None,
        path_probability_interval: None,
        conditional_probability_interval: None,
        confidence_interval: None,
        sampled_frequency: None,
        effective_mtth_days: None,
        timing_model: None,
        timing_quantiles_days: None,
        timing_quantile_intervals: None,
        timing_sample_count: None,
        timing_evaluations: None,
        timing_reservoir_capacity: None,
        timing_method: None,
        timing_confidence_method: None,
        cumulative_chance: None,
        cumulative_chance_interval: None,
        rank: Some(Some(rank)),
        trace: vec![step("base", raw, "events/patch.txt")],
        provenance: Vec::new(),
        unresolved: Vec::new(),
    }
}

fn scenario(id: &str, candidates: Vec<CandidateAnalysis>) -> ScenarioAnalysis {
    ScenarioAnalysis {
        id: id.to_string(),
        label: None,
        prevalence: None,
        pool_complete: true,
        support_level: SupportLevel::Exact,
        candidates,
        pool_total: None,
        horizon_days: None,
        survival_chance: None,
        survival_chance_interval: None,
        timing_intervals: None,
        scope_pools: None,
        summary: ScenarioSummary {
            top_outcomes: Vec::new(),
            bottom_eligible_outcomes: Vec::new(),
            impossible_outcomes: Vec::new(),
            unresolved_outcomes: Vec::new(),
            dominant_factors: Vec::new(),
            closest_rank_reversal: None,
        },
        unresolved: Vec::new(),
    }
}

fn issue() -> Unresolved {
    Unresolved { code: "TRIGGER_UNRESOLVED".to_string(), message: "m".to_string(), path: None, candidate_id: None, provenance: None, details: None }
}

fn side<'a>(id: &'a str, scenarios: &'a [ScenarioAnalysis]) -> ComparisonSide<'a> {
    ComparisonSide { analysis_id: id, scenario_hash: "scenarios", adapter_id: "event_option_ai_chance", adapter_version: "hoi4-1.19.5.0.v1", scenarios }
}

fn compare(before: &[ScenarioAnalysis], after: &[ScenarioAnalysis], bands: &[AcceptanceBand]) -> ComparisonSummary {
    compare_probability_results(&side("before", before), &side("after", after), bands)
}

fn band(metric: ProbabilityMetric, min: Option<f64>, max: Option<f64>, scenario_id: Option<&str>) -> AcceptanceBand {
    AcceptanceBand {
        id: "first-share".to_string(),
        label: None,
        scenario_id: scenario_id.map(str::to_string),
        candidate_id: "patch.a".to_string(),
        metric,
        min,
        max,
    }
}

/// `patch.a` at base 1 against `patch.b` at base 2, then `patch.a` at base 4.
fn patch_before() -> Vec<ScenarioAnalysis> {
    vec![scenario("baseline", vec![candidate("patch.a", 1.0, 1.0 / 3.0, 2.0), candidate("patch.b", 2.0, 2.0 / 3.0, 1.0)])]
}

fn patch_after() -> Vec<ScenarioAnalysis> {
    vec![scenario("baseline", vec![candidate("patch.a", 4.0, 2.0 / 3.0, 1.0), candidate("patch.b", 2.0, 1.0 / 3.0, 2.0)])]
}

#[test]
fn identical_analyses_have_no_changes_and_no_regressions() {
    let analyses = patch_before();
    let summary = compare(&analyses, &analyses, &[band(ProbabilityMetric::ConditionalProbability, Some(0.2), Some(0.5), None)]);
    assert_eq!((summary.scenario_changes.len(), summary.regressions.len()), (0, 0));
    assert_eq!((summary.before_analysis_id.as_str(), summary.after_analysis_id.as_str()), ("before", "after"));
    assert!(!summary.assumptions_changed && !summary.adapter_changed);
}

#[test]
fn attributes_a_changed_source_term_with_its_deltas_and_ast_paths() {
    let summary = compare(&patch_before(), &patch_after(), &[]);
    let change = summary.scenario_changes.iter().find(|change| change.candidate_id == "patch.a").expect("patch.a changed");
    assert_eq!(change.raw_delta, Some(3.0));
    assert_eq!(change.rank_delta, Some(-1.0));
    assert!((change.probability_delta.unwrap() - 1.0 / 3.0).abs() < 1e-12);
    assert_eq!(change.attribution, vec!["added base:base:true:4".to_string(), "removed base:base:true:1".to_string()]);
    assert_eq!(change.unresolved_delta, 0.0);
    assert_eq!(change.eligibility_change, None);
    let kinds: Vec<(&str, &str)> = change.changed_ast_paths.iter().map(|path| (path.change.as_str(), path.path.as_str())).collect();
    assert_eq!(kinds, vec![("added", "events/patch.txt"), ("removed", "events/patch.txt")]);
    assert_eq!(change.changed_ast_paths[0].ast_path, vec!["country_event", "option", "ai_chance", "base"]);
    // patch.b only moved in share and rank: it is listed without a raw delta.
    let other = summary.scenario_changes.iter().find(|change| change.candidate_id == "patch.b").expect("patch.b changed");
    assert_eq!((other.raw_delta, other.rank_delta, other.attribution.clone()), (Some(0.0), Some(1.0), vec!["source or scenario metadata changed".to_string()]));
    assert!(other.changed_ast_paths.is_empty());
    assert!(summary.regressions.is_empty());
}

#[test]
fn reports_an_acceptance_band_regression_only_when_a_candidate_leaves_its_band() {
    let before = vec![scenario("baseline", vec![candidate("patch.a", 1.0, 0.5, 1.0), candidate("patch.b", 1.0, 0.5, 2.0)])];
    let after = vec![scenario("baseline", vec![candidate("patch.a", 0.1, 0.1 / 1.1, 2.0), candidate("patch.b", 1.0, 1.0 / 1.1, 1.0)])];
    let inside = band(ProbabilityMetric::ConditionalProbability, Some(0.4), Some(0.6), None);
    let summary = compare(&before, &after, std::slice::from_ref(&inside));
    assert_eq!(
        summary.regressions,
        vec![Regression {
            code: "ACCEPTANCE_BAND_REGRESSION".to_string(),
            message: "Patch moves patch.a outside acceptance band first-share".to_string(),
            scenario_id: Some("baseline".to_string()),
            candidate_id: Some("patch.a".to_string()),
        }]
    );
    // A band on another scenario, another candidate or another metric does not apply.
    assert!(compare(&before, &after, &[band(ProbabilityMetric::ConditionalProbability, Some(0.4), Some(0.6), Some("other"))]).regressions.is_empty());
    assert!(compare(&before, &after, &[AcceptanceBand { candidate_id: "patch.z".to_string(), ..inside.clone() }]).regressions.is_empty());
    assert!(compare(&before, &after, &[band(ProbabilityMetric::CumulativeChance, Some(0.4), Some(0.6), None)]).regressions.is_empty());
    // A band the candidate was not inside before cannot regress; a band on the named scenario does.
    assert!(compare(&before, &after, &[band(ProbabilityMetric::ConditionalProbability, Some(0.7), None, None)]).regressions.is_empty());
    assert_eq!(compare(&before, &after, &[band(ProbabilityMetric::ConditionalProbability, Some(0.4), None, Some("baseline"))]).regressions.len(), 1);
    // A band measured on the raw value reads the exact value.
    assert_eq!(compare(&before, &after, &[band(ProbabilityMetric::RawValue, None, Some(2.0), None)]).regressions.len(), 0);
    assert_eq!(compare(&before, &after, &[band(ProbabilityMetric::RawValue, Some(0.5), None, None)]).regressions.len(), 1);
}

#[test]
fn a_candidate_that_drops_to_zero_probability_is_starved() {
    let before = vec![scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])];
    let after = vec![scenario("s", vec![candidate("patch.a", 0.0, 0.0, 1.0)])];
    let summary = compare(&before, &after, &[]);
    assert_eq!(summary.regressions.len(), 1);
    assert_eq!(
        (summary.regressions[0].code.as_str(), summary.regressions[0].message.as_str()),
        ("CANDIDATE_STARVED", "Patch reduces patch.a from a selectable outcome to zero probability")
    );
    // Zero before and zero after is not a starvation.
    assert!(compare(&after, &after, &[]).regressions.is_empty());
    assert!(compare(&after, &before, &[]).regressions.is_empty());
}

#[test]
fn newly_unresolved_analysis_is_a_regression_and_a_resolved_one_is_not() {
    let clean = vec![scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])];
    let mut unresolved_candidate = candidate("patch.a", 1.0, 0.5, 1.0);
    unresolved_candidate.unresolved = vec![issue(), issue()];
    let unresolved = vec![scenario("s", vec![unresolved_candidate])];
    let summary = compare(&clean, &unresolved, &[]);
    assert_eq!(summary.scenario_changes[0].unresolved_delta, 2.0);
    assert_eq!(summary.scenario_changes[0].attribution, vec!["source or scenario metadata changed".to_string()]);
    assert_eq!(
        (summary.regressions[0].code.as_str(), summary.regressions[0].message.as_str()),
        ("UNRESOLVED_ANALYSIS_INTRODUCED", "Patch introduced unresolved analysis for patch.a")
    );
    let reverse = compare(&unresolved, &clean, &[]);
    assert_eq!(reverse.scenario_changes[0].unresolved_delta, -2.0);
    assert!(reverse.regressions.is_empty());
}

#[test]
fn an_added_or_removed_candidate_or_scenario_is_a_change() {
    let one = vec![scenario("s", vec![candidate("patch.a", 1.0, 1.0, 1.0)])];
    let two = vec![
        scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0), candidate("patch.b", 1.0, 0.5, 2.0)]),
        scenario("extra", vec![candidate("patch.c", 1.0, 1.0, 1.0)]),
    ];
    let added = compare(&one, &two, &[]);
    let ids: Vec<(&str, &str)> = added.scenario_changes.iter().map(|change| (change.scenario_id.as_str(), change.candidate_id.as_str())).collect();
    assert_eq!(ids, vec![("s", "patch.a"), ("s", "patch.b"), ("extra", "patch.c")]);
    assert_eq!(added.scenario_changes[1].attribution, vec!["candidate added".to_string()]);
    assert_eq!((added.scenario_changes[1].raw_delta, added.scenario_changes[1].probability_delta, added.scenario_changes[1].rank_delta), (None, None, None));
    assert_eq!(added.scenario_changes[1].unresolved_delta, 0.0);
    assert!(added.scenario_changes[1].changed_ast_paths.iter().all(|path| path.change == "added"));
    let removed = compare(&two, &one, &[]);
    assert_eq!(removed.scenario_changes[1].attribution, vec!["candidate removed".to_string()]);
    assert!(removed.scenario_changes[1].changed_ast_paths.iter().all(|path| path.change == "removed"));
    assert_eq!(removed.scenario_changes.len(), 3);
}

#[test]
fn an_eligibility_change_leads_the_attribution() {
    let before = vec![scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])];
    let mut gated = candidate("patch.a", 1.0, 0.5, 1.0);
    gated.eligibility = TriState::Unresolved;
    let after = vec![scenario("s", vec![gated])];
    let change = &compare(&before, &after, &[]).scenario_changes[0];
    assert_eq!(change.eligibility_change, Some(EligibilityChange { before: TriState::True, after: TriState::Unresolved }));
    assert_eq!(change.attribution, vec!["eligibility true -> unresolved".to_string()]);
    // The same trace with an eligibility change and a new term lists the eligibility first.
    let mut changed_trace = candidate("patch.a", 2.0, 0.5, 1.0);
    changed_trace.eligibility = TriState::False;
    let after = vec![scenario("s", vec![changed_trace])];
    let attribution = &compare(&before, &after, &[]).scenario_changes[0].attribution;
    assert_eq!(attribution[0], "eligibility true -> false");
    assert_eq!(attribution.len(), 3);
}

#[test]
fn timing_and_cumulative_changes_are_deltas_only_when_both_sides_have_them() {
    let mut early = candidate("patch.a", 1.0, 0.5, 1.0);
    early.effective_mtth_days = Some(30.0);
    early.cumulative_chance = Some(0.25);
    let mut late = candidate("patch.a", 1.0, 0.5, 1.0);
    late.effective_mtth_days = Some(45.0);
    late.cumulative_chance = Some(0.5);
    let summary = compare(&[scenario("s", vec![early.clone()])], &[scenario("s", vec![late.clone()])], &[]);
    assert_eq!((summary.scenario_changes[0].timing_delta_days, summary.scenario_changes[0].cumulative_chance_delta), (Some(15.0), Some(0.25)));
    let missing = compare(&[scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])], &[scenario("s", vec![late])], &[]);
    assert_eq!((missing.scenario_changes[0].timing_delta_days, missing.scenario_changes[0].cumulative_chance_delta), (None, None));
    // A band over a timing metric reads the effective MTTH.
    let timing = AcceptanceBand {
        metric: ProbabilityMetric::EffectiveMtthDays,
        min: Some(20.0),
        max: Some(40.0),
        ..band(ProbabilityMetric::RawValue, None, None, None)
    };
    assert_eq!(compare(&[scenario("s", vec![early])], &[scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])], &[timing]).regressions.len(), 1);
}

#[test]
fn a_null_raw_value_and_a_null_probability_read_as_absent() {
    let mut nulled = candidate("patch.a", 1.0, 0.5, 1.0);
    nulled.raw_value = Some(None);
    nulled.conditional_probability = Some(None);
    nulled.rank = Some(None);
    let summary = compare(&[scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])], &[scenario("s", vec![nulled])], &[]);
    let change = &summary.scenario_changes[0];
    assert_eq!((change.raw_delta, change.probability_delta, change.rank_delta), (None, None, None));
    assert!(summary.regressions.is_empty());
}

#[test]
fn metadata_changes_set_the_assumption_and_adapter_flags() {
    let analyses = patch_before();
    let mut after = side("after", &analyses);
    after.scenario_hash = "other";
    assert!(compare_probability_results(&side("before", &analyses), &after, &[]).assumptions_changed);
    for (adapter_id, version) in [("decision_ai_will_do", "hoi4-1.19.5.0.v1"), ("event_option_ai_chance", "hoi4-1.20.0.0.v1")] {
        let mut after = side("after", &analyses);
        after.adapter_id = adapter_id;
        after.adapter_version = version;
        let summary = compare_probability_results(&side("before", &analyses), &after, &[]);
        assert!(summary.adapter_changed && !summary.assumptions_changed, "{adapter_id} {version}");
    }
}

#[test]
fn the_summary_serialises_with_the_typescript_field_names_and_omits_absent_deltas() {
    let before = vec![scenario("s", vec![candidate("patch.a", 1.0, 0.5, 1.0)])];
    let after = vec![scenario("s", vec![candidate("patch.a", 3.0, 0.5, 1.0)])];
    let value = serde_json::to_value(compare(&before, &after, &[])).unwrap();
    assert_eq!(value["beforeAnalysisId"], json!("before"));
    assert_eq!(value["assumptionsChanged"], json!(false));
    let change = &value["scenarioChanges"][0];
    assert_eq!(change["rawDelta"], json!(2.0));
    assert_eq!(change["probabilityDelta"], json!(0.0));
    for absent in ["timingDeltaDays", "cumulativeChanceDelta", "eligibilityChange"] {
        assert!(change.get(absent).is_none(), "{absent}");
    }
    assert_eq!(change["changedAstPaths"][0]["astPath"], json!(["country_event", "option", "ai_chance", "base"]));
}
