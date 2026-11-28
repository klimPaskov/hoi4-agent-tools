//! Exact candidate evaluation, scenario expansion, selection rules, ranking, summaries and the
//! scheduled MTTH timing model.
//!
//! Ported from `src/hoi4_agent_tools/probability/evaluation.ts` (`evaluateExactCandidates`,
//! `externalFactor`, `boundedRangeValues`, `conditionBreakpointValues`, `scenarioBranches`,
//! `supportLevel`, `rankCandidates`, `scenarioSummary`, `scheduledMtthChance`,
//! `evaluateSurfaceScenarios`), commit `a21e67d8`.
//!
//! Public API used by the sweep, simulation, sequence and comparison modules:
//! - [`evaluate_exact_candidates`] and [`ExactCandidateEvaluation`];
//! - [`bounded_range_values`] and [`condition_breakpoint_values`];
//! - [`evaluate_surface_scenarios`] (and [`evaluate_surface_scenario`] for one scenario);
//! - [`js_sort_by`], a stable sort that tolerates an inconsistent comparator as
//!   `Array.prototype.sort` does.
//!
//! KNOWN DEFECT (kept for parity): the scenario pool total sums the raw values read back from
//! their 18-place decimal text (`Rational.parse(rawValue.decimal)`), so a value such as 1/3 is
//! truncated before the sum. The `2 ** -hazard` and `Math.log2` of the timing model use the
//! platform `pow` and `log2`, which can differ from V8's in the last bit.

use std::cmp::Ordering;
use std::collections::HashSet;

use hoi4_core::canonical::compare_code_units;
use hoi4_engine::symbol_index::reader::{Block, Value as AstValue};
use serde_json::Value;

use crate::adapters::AdapterDescriptor;
use crate::condition::js_to_number;
use crate::definitions::Definitions;
use crate::model::{
    AdapterId, CandidateAnalysis, LowHigh, MinMax, Provenance, RankReversalGap, RationalJson, Scenario, ScenarioAnalysis, ScenarioScalar, ScenarioSummary,
    ScenarioValue, SelectionRule, SupportLevel, TimingInterval, TimingQuantiles, TraceOperation, TriState, Unresolved, ValueTraceStep, WeightedCandidate,
    WeightedSurface,
};
use crate::rational::{Rational, sum_rationals, uniform_race_probabilities};
use crate::scenario_state::{scenario_from_probability, with_scenario_path_value};
use crate::scope_pools::evaluate_scope_pools;
use crate::value_eval::{ValueSubject, evaluate_candidate_value, evaluate_condition, unresolved};

/// The exact evaluation of one candidate in one scenario (`ExactCandidateEvaluation`).
#[derive(Clone, Debug)]
pub struct ExactCandidateEvaluation {
    pub id: String,
    pub eligibility: TriState,
    pub value: Option<Rational>,
    pub probability: Option<Rational>,
    pub path_probability: Option<Rational>,
    pub trace: Vec<ValueTraceStep>,
    pub unresolved: Vec<Unresolved>,
    pub eligibility_unresolved: Vec<Unresolved>,
    pub value_unresolved: Vec<Unresolved>,
    pub external_unresolved: Vec<Unresolved>,
    pub provenance: Vec<Provenance>,
}

const BRANCH_LIMIT: usize = 4_096;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A stable merge sort that never panics: `Array.prototype.sort` accepts any comparator, while
/// `slice::sort_by` may panic when the order is not total (a `NaN` difference, for example).
pub fn js_sort_by<T: Clone>(items: &mut Vec<T>, mut compare: impl FnMut(&T, &T) -> Ordering) {
    let length = items.len();
    if length < 2 {
        return;
    }
    let mut source: Vec<T> = items.clone();
    let mut width = 1usize;
    while width < length {
        let mut merged: Vec<T> = Vec::with_capacity(length);
        let mut start = 0usize;
        while start < length {
            let middle = (start + width).min(length);
            let end = (start + 2 * width).min(length);
            let (mut left, mut right) = (start, middle);
            while left < middle && right < end {
                if compare(&source[right], &source[left]) == Ordering::Less {
                    merged.push(source[right].clone());
                    right += 1;
                } else {
                    merged.push(source[left].clone());
                    left += 1;
                }
            }
            merged.extend_from_slice(&source[left..middle]);
            merged.extend_from_slice(&source[right..end]);
            start = end;
        }
        source = merged;
        width *= 2;
    }
    *items = source;
}

/// A declared value that is present and not `null`; the TypeScript `a ?? b` skips both.
fn present<'s>(scenario: &'s Scenario, key: &str) -> Option<&'s ScenarioValue> {
    scenario.state.get(key).filter(|value| !matches!(value, ScenarioValue::Scalar(ScenarioScalar::Null)))
}

/// `numericState`: a number or numeric text as an exact value.
fn numeric_state(value: Option<&ScenarioValue>) -> Option<Rational> {
    crate::value_eval::numeric_scenario_value(value)
}

fn external_step(expression: String, value: &Rational, before: &Rational, after: &Rational, note: &str) -> ValueTraceStep {
    ValueTraceStep {
        operation: TraceOperation::ExternalFactor,
        expression,
        applied: TriState::True,
        value: Some(value.to_json()),
        before: Some(before.to_json()),
        after: Some(after.to_json()),
        provenance: None,
        condition_expression: None,
        note: Some(note.to_string()),
    }
}

struct ExternalFactor {
    factor: Rational,
    trace: Vec<ValueTraceStep>,
    unresolved: Vec<Unresolved>,
}

fn undeclared(code: &str, message: &str, path: &str, candidate: &WeightedCandidate<'_>) -> Unresolved {
    let mut item = unresolved(code, message.to_string());
    item.path = Some(path.to_string());
    item.candidate_id = Some(candidate.id.clone());
    item.provenance = candidate.provenance.first().cloned();
    item
}

/// `externalFactor`: the declared focus and research factors the source cannot express.
fn external_factor(adapter: &AdapterDescriptor, candidate: &WeightedCandidate<'_>, scenario: &Scenario) -> ExternalFactor {
    let mut factor = Rational::one();
    let mut trace = Vec::new();
    let mut unresolved_items = Vec::new();
    if adapter.id == AdapterId::NationalFocusAiWillDo {
        let direct =
            present(scenario, &format!("focus_factor.{}", candidate.id)).or_else(|| present(scenario, &format!("ai_strategy.focus_factor.{}", candidate.id)));
        if let Some(source_factor) = numeric_state(direct) {
            let before = factor.clone();
            factor = factor.multiply(&source_factor);
            trace.push(external_step(
                format!("focus_factor.{}", candidate.id),
                &source_factor,
                &before,
                &factor,
                "Declared aggregate AI strategy focus factor",
            ));
        }
        let key = format!("focus_prerequisite_completed.{}", candidate.id);
        if matches!(scenario.state.get(&key), Some(ScenarioValue::Scalar(ScenarioScalar::Bool(true)))) {
            let prerequisite = Rational::new(3.into(), 2.into()).unwrap_or_else(Rational::one);
            let before = factor.clone();
            factor = factor.multiply(&prerequisite);
            trace.push(external_step(key, &prerequisite, &before, &factor, "Verified recently-completed prerequisite multiplier"));
        }
        if !matches!(scenario.state.get("focus.external_factors_complete"), Some(ScenarioValue::Scalar(ScenarioScalar::Bool(true)))) {
            unresolved_items.push(undeclared(
                "FOCUS_EXTERNAL_FACTORS_UNDECLARED",
                "Exact focus selection requires the scenario to declare that strategy-plan and prerequisite factors are complete",
                "focus.external_factors_complete",
                candidate,
            ));
        }
    }
    if adapter.id == AdapterId::TechnologyAiWillDo || adapter.id == AdapterId::DoctrineAiWillDo {
        let direct = present(scenario, &format!("research_weight_factor.{}", candidate.id)).or_else(|| present(scenario, "research_weight_factor.all"));
        if let Some(percentage) = numeric_state(direct) {
            let multiplier = Rational::one().add(&percentage.divide(&Rational::from_int(100)).unwrap_or_else(Rational::zero));
            let before = factor.clone();
            factor = factor.multiply(&multiplier.max(&Rational::zero()));
            trace.push(external_step(
                format!("research_weight_factor.{}", candidate.id),
                &multiplier,
                &before,
                &factor,
                "Declared research_weight_factor percentage converted to a score multiplier",
            ));
        }
        if !matches!(scenario.state.get("technology.external_factors_complete"), Some(ScenarioValue::Scalar(ScenarioScalar::Bool(true)))) {
            unresolved_items.push(undeclared(
                "TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED",
                "Exact technology selection requires all research cost, bonus, date, strategy, and candidate factors to be declared complete",
                "technology.external_factors_complete",
                candidate,
            ));
        }
    }
    ExternalFactor { factor, trace, unresolved: unresolved_items }
}

/// `evaluateExactCandidates`: the eligibility, exact value and (when the selection rule has one)
/// exact probability of every candidate of the surface in one scenario.
pub fn evaluate_exact_candidates(surface: &WeightedSurface<'_>, scenario: &Scenario, definitions: &Definitions<'_>) -> Vec<ExactCandidateEvaluation> {
    evaluate_candidates(&surface.adapter, surface.pool_complete, &surface.candidates, scenario, definitions)
}

fn evaluate_candidates(
    adapter: &AdapterDescriptor,
    pool_complete: bool,
    source_candidates: &[WeightedCandidate<'_>],
    scenario: &Scenario,
    definitions: &Definitions<'_>,
) -> Vec<ExactCandidateEvaluation> {
    let declared_conditions = scenario_from_probability(scenario);
    let mut candidates: Vec<ExactCandidateEvaluation> = source_candidates
        .iter()
        .map(|candidate| {
            let subject = ValueSubject::of(candidate);
            let eligibility = evaluate_condition(candidate.eligibility_block, &declared_conditions, &subject, definitions, None);
            let value = evaluate_candidate_value(candidate, scenario, definitions);
            let external = external_factor(adapter, candidate, scenario);
            let exact_value = if eligibility.state == TriState::False {
                Some(Rational::zero())
            } else {
                value.value.as_ref().map(|value| value.multiply(&external.factor).max(&Rational::zero()))
            };
            let mut trace: Vec<ValueTraceStep> = if candidate.eligibility_block.is_none() {
                vec![ValueTraceStep {
                    operation: TraceOperation::Eligibility,
                    expression: "implicit true".to_string(),
                    applied: eligibility.state,
                    value: None,
                    before: None,
                    after: None,
                    provenance: candidate.provenance.first().cloned(),
                    condition_expression: None,
                    note: None,
                }]
            } else {
                eligibility.trace.clone()
            };
            trace.extend(value.trace.iter().cloned());
            trace.extend(external.trace.iter().cloned());
            let mut all_unresolved = eligibility.unresolved.clone();
            all_unresolved.extend(value.unresolved.iter().cloned());
            all_unresolved.extend(external.unresolved.iter().cloned());
            let mut provenance = candidate.provenance.clone();
            provenance.extend(eligibility.helper_provenance.iter().cloned());
            provenance.extend(value.referenced_provenance.iter().cloned());
            ExactCandidateEvaluation {
                id: candidate.id.clone(),
                eligibility: eligibility.state,
                value: exact_value,
                probability: None,
                path_probability: None,
                trace,
                unresolved: all_unresolved,
                eligibility_unresolved: eligibility.unresolved,
                value_unresolved: value.unresolved,
                external_unresolved: external.unresolved,
                provenance,
            }
        })
        .collect();

    let rule = adapter.selection_rule;
    if rule == SelectionRule::ProportionalCategorical && pool_complete {
        let pool_resolved = candidates.iter().all(|candidate| candidate.eligibility != TriState::Unresolved && candidate.value.is_some());
        let eligible: Vec<Rational> =
            candidates.iter().filter(|candidate| candidate.eligibility == TriState::True).filter_map(|candidate| candidate.value.clone()).collect();
        let total = sum_rationals(&eligible);
        if pool_resolved && !total.is_zero() {
            for candidate in &mut candidates {
                candidate.probability = Some(match (&candidate.eligibility, &candidate.value) {
                    (TriState::True, Some(value)) => value.divide(&total).unwrap_or_else(Rational::zero),
                    _ => Rational::zero(),
                });
            }
        } else if pool_resolved && adapter.id == AdapterId::EventOptionAiChance && !candidates.is_empty() {
            for (index, candidate) in candidates.iter_mut().enumerate() {
                candidate.probability = Some(if index == 0 { Rational::one() } else { Rational::zero() });
            }
        }
    }
    if rule == SelectionRule::UniformScoreRace && pool_complete {
        let external_complete = candidates.iter().all(|candidate| {
            candidate.unresolved.iter().all(|item| item.code != "FOCUS_EXTERNAL_FACTORS_UNDECLARED" && item.code != "TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED")
        });
        if external_complete && candidates.iter().all(|candidate| candidate.eligibility != TriState::Unresolved && candidate.value.is_some()) {
            let values: Vec<Rational> = candidates.iter().filter_map(|candidate| candidate.value.clone()).collect();
            for (candidate, probability) in candidates.iter_mut().zip(uniform_race_probabilities(&values)) {
                candidate.probability = Some(probability);
            }
        }
    }
    if rule == SelectionRule::IndependentChance {
        for candidate in &mut candidates {
            if let Some(value) = &candidate.value {
                candidate.probability =
                    Some(value.divide(&Rational::from_int(100)).unwrap_or_else(Rational::zero).max(&Rational::zero()).min(&Rational::one()));
            }
        }
    }
    if adapter.id == AdapterId::RandomList {
        for (candidate, source) in candidates.iter_mut().zip(source_candidates) {
            let Some(probability) = candidate.probability.clone() else { continue };
            let mut path_probability = probability;
            let mut path_resolved = true;
            let parents = source.parent_random_pools.as_deref().unwrap_or(&[]);
            for parent in parents {
                let parent_evaluated = evaluate_candidates(adapter, true, &parent.candidates, scenario, definitions);
                let selected = parent_evaluated.get(parent.selected_entry_index);
                match selected {
                    Some(selected) if selected.probability.is_some() && selected.unresolved.is_empty() => {
                        if let Some(selected_probability) = &selected.probability {
                            path_probability = path_probability.multiply(selected_probability);
                        }
                        candidate.provenance.extend(selected.provenance.iter().cloned());
                    }
                    _ => {
                        path_resolved = false;
                        let mut item =
                            unresolved("NESTED_RANDOM_PATH_UNRESOLVED", format!("Parent random-list path {} cannot be evaluated exactly", parent.id));
                        item.candidate_id = Some(candidate.id.clone());
                        item.provenance = selected.and_then(|selected| selected.provenance.first().cloned());
                        let mut details = crate::model::Map::new();
                        details.insert("parentRandomListId".to_string(), Value::from(parent.id.as_str()));
                        item.details = Some(details);
                        candidate.unresolved.push(item);
                        break;
                    }
                }
            }
            if path_resolved {
                candidate.path_probability = Some(path_probability);
            }
        }
    }
    candidates
}

fn scalar_thresholds(block: Option<&Block<'_>>) -> Vec<f64> {
    let mut values = Vec::new();
    let Some(block) = block else { return values };
    for assignment in block.assignments() {
        match &assignment.value {
            AstValue::Scalar(scalar) => {
                let value = js_to_number(&scalar.value);
                if value.is_finite() {
                    values.push(value);
                }
            }
            AstValue::Block(inner) => values.extend(scalar_thresholds(Some(inner))),
        }
    }
    values
}

/// A `Set` of numbers sorted ascending (`[...set].sort((a, b) => a - b)`).
fn sorted_set(values: Vec<f64>) -> Vec<f64> {
    let mut unique: Vec<f64> = Vec::new();
    for value in values {
        if !unique.contains(&value) {
            unique.push(value);
        }
    }
    js_sort_by(&mut unique, |left, right| (left - right).partial_cmp(&0.0).unwrap_or(Ordering::Equal));
    unique
}

fn with_epsilons(values: &mut Vec<f64>, threshold: f64, min: f64, max: f64) {
    values.push(threshold);
    let epsilon = (threshold.abs() * 1e-9).max(1e-9);
    if threshold - epsilon >= min {
        values.push(threshold - epsilon);
    }
    if threshold + epsilon <= max {
        values.push(threshold + epsilon);
    }
}

/// `boundedRangeValues`: the range ends plus every numeric constant of the surface inside the
/// range, each with a neighbour on either side.
pub fn bounded_range_values(surface: &WeightedSurface<'_>, min: f64, max: f64) -> Vec<f64> {
    let mut values = vec![min, max];
    for candidate in &surface.candidates {
        for threshold in scalar_thresholds(candidate.weight_block).into_iter().chain(scalar_thresholds(candidate.eligibility_block)) {
            if threshold < min || threshold > max {
                continue;
            }
            with_epsilons(&mut values, threshold, min, max);
        }
    }
    sorted_set(values)
}

fn trigger_thresholds(block: Option<&Block<'_>>) -> Vec<f64> {
    let mut values = Vec::new();
    let Some(block) = block else { return values };
    for assignment in block.assignments() {
        if let AstValue::Block(inner) = &assignment.value {
            if assignment.key.value == "check_variable"
                && let Some(AstValue::Scalar(scalar)) = inner.assignments().find(|item| item.key.value == "value").map(|item| &item.value)
            {
                let value = js_to_number(&scalar.value);
                if value.is_finite() {
                    values.push(value);
                }
            }
            values.extend(trigger_thresholds(Some(inner)));
        }
    }
    values
}

/// `conditionBreakpointValues`: the `check_variable` thresholds of the surface inside the range,
/// each with a neighbour on either side.
pub fn condition_breakpoint_values(surface: &WeightedSurface<'_>, min: f64, max: f64) -> Vec<f64> {
    let mut values = Vec::new();
    for candidate in &surface.candidates {
        for threshold in trigger_thresholds(candidate.weight_block).into_iter().chain(trigger_thresholds(candidate.eligibility_block)) {
            if threshold < min || threshold > max {
                continue;
            }
            with_epsilons(&mut values, threshold, min, max);
        }
    }
    sorted_set(values)
}

struct Branches {
    branches: Vec<Scenario>,
    bounded: bool,
    unresolved: Vec<Unresolved>,
}

/// `scenarioBranches`: one scenario per combination of the declared alternatives and bounded
/// range points.
fn scenario_branches(surface: &WeightedSurface<'_>, scenario: &Scenario) -> Branches {
    let mut branches: Vec<Scenario> = vec![scenario.clone()];
    let mut bounded = false;
    let mut unresolved_items = Vec::new();
    for input in scenario.uncertain_inputs.iter().flatten() {
        let values: Vec<ScenarioScalar> = if let Some(alternatives) = &input.alternatives {
            alternatives.clone()
        } else if let Some(range) = &input.range {
            bounded = true;
            bounded_range_values(surface, range.min, range.max).into_iter().map(ScenarioScalar::Number).collect()
        } else if input.distribution.is_some() {
            let mut item = unresolved("DISTRIBUTION_REQUIRES_SIMULATION", format!("Distribution for {} requires seeded simulation", input.path));
            item.path = Some(input.path.clone());
            unresolved_items.push(item);
            continue;
        } else if input.unresolved == Some(true) {
            let mut item = unresolved("SCENARIO_INPUT_UNRESOLVED", format!("Scenario explicitly leaves {} unresolved", input.path));
            item.path = Some(input.path.clone());
            unresolved_items.push(item);
            continue;
        } else {
            Vec::new()
        };
        if values.is_empty() {
            continue;
        }
        if branches.len() * values.len() > BRANCH_LIMIT {
            let mut item = unresolved("SCENARIO_BRANCH_LIMIT", format!("Exact alternative expansion exceeds {BRANCH_LIMIT} branches"));
            item.path = Some(input.path.clone());
            let mut details = crate::model::Map::new();
            details.insert("currentBranches".to_string(), Value::from(branches.len()));
            details.insert("alternatives".to_string(), Value::from(values.len()));
            item.details = Some(details);
            unresolved_items.push(item);
            break;
        }
        let mut expanded = Vec::with_capacity(branches.len() * values.len());
        for branch in &branches {
            for value in &values {
                expanded.push(with_scenario_path_value(branch, &input.path, &ScenarioValue::Scalar(value.clone())));
            }
        }
        branches = expanded;
        if values.len() > 1 {
            bounded = true;
        }
    }
    Branches { branches, bounded, unresolved: unresolved_items }
}

/// `supportLevel`.
fn support_level(adapter: &AdapterDescriptor, bounded: bool, unresolved_items: &[Unresolved], has_exact_probability: bool) -> SupportLevel {
    if adapter.selection_rule == SelectionRule::ScoreOnly {
        return SupportLevel::ScoreOnly;
    }
    if bounded {
        return SupportLevel::Bounded;
    }
    let external = |item: &Unresolved| item.code == "FOCUS_EXTERNAL_FACTORS_UNDECLARED" || item.code == "TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED";
    if !unresolved_items.is_empty() && unresolved_items.iter().all(external) && !has_exact_probability {
        return SupportLevel::External;
    }
    if !unresolved_items.is_empty() && !has_exact_probability {
        return SupportLevel::Unsupported;
    }
    SupportLevel::Exact
}

/// The raw value of a candidate as a number, when it has an exact one.
fn raw_number(candidate: &CandidateAnalysis) -> Option<f64> {
    match &candidate.raw_value {
        Some(Some(value)) => Some(value.0.to_number()),
        _ => None,
    }
}

/// `rankCandidates`: rank 1 is the largest raw value among the candidates that are not
/// ineligible; ties go to the smaller id.
fn rank_candidates(candidates: &mut [CandidateAnalysis]) {
    let mut ranked: Vec<usize> =
        (0..candidates.len()).filter(|&index| raw_number(&candidates[index]).is_some() && candidates[index].eligibility != TriState::False).collect();
    js_sort_by(&mut ranked, |&left, &right| {
        let difference = raw_number(&candidates[right]).unwrap_or(0.0) - raw_number(&candidates[left]).unwrap_or(0.0);
        if difference != 0.0 && !difference.is_nan() {
            return if difference < 0.0 { Ordering::Less } else { Ordering::Greater };
        }
        compare_code_units(&candidates[left].id, &candidates[right].id)
    });
    for (index, candidate_index) in ranked.into_iter().enumerate() {
        candidates[candidate_index].rank = Some(Some((index + 1) as f64));
    }
}

fn operation_name(operation: TraceOperation) -> &'static str {
    match operation {
        TraceOperation::Base => "base",
        TraceOperation::Add => "add",
        TraceOperation::Factor => "factor",
        TraceOperation::Eligibility => "eligibility",
        TraceOperation::ExternalFactor => "external_factor",
        TraceOperation::Normalization => "normalization",
    }
}

fn rank_or_max(candidate: &CandidateAnalysis) -> f64 {
    match candidate.rank {
        Some(Some(rank)) => rank,
        _ => MAX_SAFE_INTEGER,
    }
}

/// `scenarioSummary`.
fn scenario_summary(candidates: &[CandidateAnalysis]) -> ScenarioSummary {
    let mut eligible: Vec<&CandidateAnalysis> = candidates.iter().filter(|candidate| candidate.eligibility == TriState::True).collect();
    js_sort_by(&mut eligible, |left, right| {
        let difference = rank_or_max(left) - rank_or_max(right);
        if difference != 0.0 && !difference.is_nan() {
            return if difference < 0.0 { Ordering::Less } else { Ordering::Greater };
        }
        compare_code_units(&left.id, &right.id)
    });
    // (value, is_probability)
    let metric = |candidate: &CandidateAnalysis| -> (f64, bool) {
        if let Some(Some(probability)) = candidate.conditional_probability {
            return (probability, true);
        }
        match raw_number(candidate) {
            Some(value) => (value, false),
            None => (candidate.raw_interval.map(|interval| interval.max).unwrap_or(0.0), false),
        }
    };
    let mut closest_rank_reversal = None;
    if let (Some(leader), Some(runner_up)) = (eligible.first(), eligible.get(1)) {
        let (leader_value, leader_probability) = metric(leader);
        let (runner_value, runner_probability) = metric(runner_up);
        if leader_probability == runner_probability {
            closest_rank_reversal = Some(RankReversalGap {
                candidates: (leader.id.clone(), runner_up.id.clone()),
                gap: (leader_value - runner_value).abs(),
                metric: if leader_probability { "probability" } else { "raw_value" }.to_string(),
            });
        }
    }
    let dominant: Vec<String> = eligible
        .first()
        .map(|leader| {
            leader
                .trace
                .iter()
                .filter(|step| step.applied == TriState::True && step.operation != TraceOperation::Eligibility)
                .map(|step| format!("{} {}", operation_name(step.operation), step.expression))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let dominant_factors = dominant[dominant.len().saturating_sub(5)..].to_vec();
    let bottom_start = eligible.len().saturating_sub(3);
    ScenarioSummary {
        top_outcomes: eligible.iter().take(3).map(|candidate| candidate.id.clone()).collect(),
        bottom_eligible_outcomes: eligible[bottom_start..].iter().rev().map(|candidate| candidate.id.clone()).collect(),
        impossible_outcomes: candidates
            .iter()
            .filter(|candidate| candidate.eligibility == TriState::False || candidate.conditional_probability == Some(Some(0.0)))
            .map(|candidate| candidate.id.clone())
            .collect(),
        unresolved_outcomes: candidates
            .iter()
            .filter(|candidate| candidate.eligibility == TriState::Unresolved || !candidate.unresolved.is_empty())
            .map(|candidate| candidate.id.clone())
            .collect(),
        dominant_factors,
        closest_rank_reversal,
    }
}

#[derive(Default)]
struct ScheduledTiming {
    chance: Option<f64>,
    survival: Option<f64>,
    chance_interval: Option<LowHigh>,
    survival_interval: Option<LowHigh>,
    intervals: Option<Vec<TimingInterval>>,
    unresolved: Vec<Unresolved>,
}

fn timing_gap(start: f64, end: f64, eligibility: TriState) -> TimingInterval {
    TimingInterval {
        start_day: start,
        end_day: end,
        eligibility,
        effective_mtth_days: None,
        minimum_hazard_contribution: 0.0,
        maximum_hazard_contribution: 0.0,
    }
}

/// `scheduledMtthChance`: the chance that a mean-time-to-happen event fires within the horizon,
/// with the declared schedule of state changes.
fn scheduled_mtth_chance(surface: &WeightedSurface<'_>, scenario: &Scenario, definitions: &Definitions<'_>, horizon_days: f64) -> ScheduledTiming {
    if surface.adapter.id != AdapterId::EventMeanTimeToHappen || surface.candidates.len() != 1 {
        return ScheduledTiming::default();
    }
    let mut state = scenario.clone();
    state.flags = Some(scenario.flags.clone().unwrap_or_default());
    let mut schedule: Vec<&crate::model::ScheduleEntry> =
        scenario.schedule.iter().flatten().filter(|entry| entry.at_day >= 0.0 && entry.at_day <= horizon_days).collect();
    js_sort_by(&mut schedule, |left, right| {
        let difference = left.at_day - right.at_day;
        if difference != 0.0 && !difference.is_nan() {
            return if difference < 0.0 { Ordering::Less } else { Ordering::Greater };
        }
        Ordering::Equal
    });
    let mut boundaries = vec![0.0];
    boundaries.extend(schedule.iter().map(|entry| entry.at_day));
    boundaries.push(horizon_days);
    let mut minimum_hazard = 0.0f64;
    let mut maximum_hazard = 0.0f64;
    let mut previous: Option<TriState> = None;
    let mut unresolved_items: Vec<Unresolved> = Vec::new();
    let mut intervals: Vec<TimingInterval> = Vec::new();
    for index in 0..boundaries.len().saturating_sub(1) {
        let start = boundaries[index];
        let end = boundaries[index + 1];
        if index > 0
            && let Some(change) = schedule.get(index - 1)
        {
            for (key, value) in &change.set {
                state.state.insert(key.clone(), value.clone());
            }
            let mut flags: Vec<String> = Vec::new();
            let cleared = change.clear_flags.as_deref().unwrap_or(&[]);
            let mut seen: HashSet<String> = HashSet::new();
            for flag in state.flags.iter().flatten().filter(|flag| !cleared.contains(flag)).chain(change.add_flags.iter().flatten()) {
                if seen.insert(flag.clone()) {
                    flags.push(flag.clone());
                }
            }
            state.flags = Some(flags);
        }
        if end <= start {
            continue;
        }
        let evaluated = evaluate_exact_candidates(surface, &state, definitions);
        let candidate = evaluated.first();
        if candidate.is_some_and(|candidate| candidate.eligibility == TriState::False) {
            intervals.push(timing_gap(start, end, TriState::False));
            previous = Some(TriState::False);
            continue;
        }
        let positive = candidate
            .filter(|candidate| candidate.eligibility == TriState::True)
            .and_then(|candidate| candidate.value.as_ref())
            .filter(|value| value.compare(&Rational::zero()).is_gt());
        let (Some(candidate), Some(value)) = (candidate, positive) else {
            intervals.push(timing_gap(start, end, candidate.map(|candidate| candidate.eligibility).unwrap_or(TriState::Unresolved)));
            if let Some(candidate) = candidate {
                unresolved_items.extend(candidate.unresolved.iter().cloned());
            }
            previous = candidate.map(|candidate| candidate.eligibility);
            continue;
        };
        let duration = end - start;
        let mtth = value.to_number();
        let (interval_minimum, interval_maximum);
        if previous == Some(TriState::False) {
            let declared_phase = match state.state.get("mtth.poll_phase_days") {
                Some(ScenarioValue::Scalar(ScenarioScalar::Number(phase))) if *phase >= 0.0 && *phase <= 20.0 => Some(*phase),
                _ => None,
            };
            if let Some(phase) = declared_phase {
                let active_days = (duration - phase).max(0.0);
                interval_minimum = active_days / mtth;
                interval_maximum = active_days / mtth;
            } else {
                interval_minimum = (duration - 20.0).max(0.0) / mtth;
                interval_maximum = duration / mtth;
                let mut item = unresolved(
                    "MTTH_POLL_PHASE_UNDECLARED",
                    "Trigger became true after inactivity; the verified 20-day inactive polling phase is not declared, so horizon chance is bounded"
                        .to_string(),
                );
                item.candidate_id = Some(candidate.id.clone());
                item.provenance = candidate.provenance.first().cloned();
                let mut details = crate::model::Map::new();
                details.insert("transitionDay".to_string(), crate::rational::json_number(start));
                details.insert("pollWindowDays".to_string(), Value::from(20));
                item.details = Some(details);
                unresolved_items.push(item);
            }
        } else {
            interval_minimum = duration / mtth;
            interval_maximum = duration / mtth;
        }
        minimum_hazard += interval_minimum;
        maximum_hazard += interval_maximum;
        intervals.push(TimingInterval {
            start_day: start,
            end_day: end,
            eligibility: TriState::True,
            effective_mtth_days: Some(mtth),
            minimum_hazard_contribution: interval_minimum,
            maximum_hazard_contribution: interval_maximum,
        });
        previous = Some(TriState::True);
    }
    let minimum_chance = 1.0 - 2f64.powf(-minimum_hazard);
    let maximum_chance = 1.0 - 2f64.powf(-maximum_hazard);
    if minimum_hazard != maximum_hazard {
        return ScheduledTiming {
            chance_interval: Some(LowHigh { low: minimum_chance, high: maximum_chance }),
            survival_interval: Some(LowHigh { low: 1.0 - maximum_chance, high: 1.0 - minimum_chance }),
            intervals: Some(intervals),
            unresolved: unresolved_items,
            ..ScheduledTiming::default()
        };
    }
    if !unresolved_items.is_empty() {
        return ScheduledTiming { intervals: Some(intervals), unresolved: unresolved_items, ..ScheduledTiming::default() };
    }
    ScheduledTiming { chance: Some(maximum_chance), survival: Some(1.0 - maximum_chance), intervals: Some(intervals), ..ScheduledTiming::default() }
}

/// The first of the rationals the `reduce` of the TypeScript starts from, or zero.
fn extreme(values: &[Rational], pick_max: bool) -> Rational {
    let mut result = values.first().cloned().unwrap_or_else(Rational::zero);
    for value in values {
        result = if pick_max { value.max(&result) } else { value.min(&result) };
    }
    result
}

fn all_equal(values: &[Rational]) -> bool {
    values.first().is_some_and(|first| values.iter().all(|value| value.compare(first) == Ordering::Equal))
}

/// `evaluateSurfaceScenarios`: the full analysis of every scenario against the surface.
pub fn evaluate_surface_scenarios(
    surface: &WeightedSurface<'_>,
    scenarios: &[Scenario],
    definitions: &Definitions<'_>,
    horizon_days: Option<f64>,
) -> Vec<ScenarioAnalysis> {
    scenarios.iter().map(|scenario| evaluate_surface_scenario(surface, scenario, definitions, horizon_days)).collect()
}

/// One element of [`evaluate_surface_scenarios`].
pub fn evaluate_surface_scenario(
    surface: &WeightedSurface<'_>,
    scenario: &Scenario,
    definitions: &Definitions<'_>,
    horizon_days: Option<f64>,
) -> ScenarioAnalysis {
    let expanded = scenario_branches(surface, scenario);
    let branch_results: Vec<Vec<ExactCandidateEvaluation>> =
        expanded.branches.iter().map(|branch| evaluate_exact_candidates(surface, branch, definitions)).collect();
    let mut candidates: Vec<CandidateAnalysis> = surface
        .candidates
        .iter()
        .enumerate()
        .map(|(candidate_index, source_candidate)| {
            let evaluated: Vec<&ExactCandidateEvaluation> = branch_results.iter().filter_map(|branch| branch.get(candidate_index)).collect();
            let values: Vec<Rational> = evaluated.iter().filter_map(|item| item.value.clone()).collect();
            let probabilities: Vec<Rational> = evaluated.iter().filter_map(|item| item.probability.clone()).collect();
            let path_probabilities: Vec<Rational> = evaluated.iter().filter_map(|item| item.path_probability.clone()).collect();
            let mut unresolved_items = expanded.unresolved.clone();
            unresolved_items.extend(evaluated.iter().flat_map(|item| item.unresolved.iter().cloned()));
            let mut seen: HashSet<String> = HashSet::new();
            let mut provenance: Vec<Provenance> = Vec::new();
            for item in evaluated.iter().flat_map(|item| item.provenance.iter()) {
                if seen.insert(serde_json::to_string(item).unwrap_or_default()) {
                    provenance.push(item.clone());
                }
            }
            let eligibility_states: HashSet<TriState> = evaluated.iter().map(|item| item.eligibility).collect();
            let eligibility = if eligibility_states.len() == 1 {
                evaluated.first().map(|item| item.eligibility).unwrap_or(TriState::Unresolved)
            } else {
                TriState::Unresolved
            };
            let exact_raw = all_equal(&values);
            let exact_probability = probabilities.len() == branch_results.len() && all_equal(&probabilities);
            let exact_path_probability = path_probabilities.len() == branch_results.len() && all_equal(&path_probabilities);
            let support = support_level(&surface.adapter, expanded.bounded, &unresolved_items, exact_probability);
            let mut result = CandidateAnalysis {
                id: source_candidate.id.clone(),
                eligibility,
                support_level: support,
                raw_value: None,
                raw_interval: None,
                conditional_probability: None,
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
                rank: Some(None),
                trace: evaluated.first().map(|item| item.trace.clone()).unwrap_or_default(),
                provenance: if provenance.is_empty() { source_candidate.provenance.clone() } else { provenance },
                unresolved: unresolved_items,
            };
            if exact_raw {
                result.raw_value = Some(Some(RationalJson(values[0].clone())));
            } else if !values.is_empty() {
                result.raw_interval = Some(MinMax { min: extreme(&values, false).to_number(), max: extreme(&values, true).to_number() });
            }
            if exact_probability {
                result.conditional_probability = Some(Some(probabilities[0].to_number()));
                result.exact_conditional_probability = Some(RationalJson(probabilities[0].clone()));
            } else if !probabilities.is_empty() {
                result.conditional_probability_interval =
                    Some(LowHigh { low: extreme(&probabilities, false).to_number(), high: extreme(&probabilities, true).to_number() });
            } else {
                result.conditional_probability = Some(None);
            }
            if surface.adapter.id == AdapterId::RandomList {
                if exact_path_probability {
                    result.path_probability = Some(Some(path_probabilities[0].to_number()));
                    result.exact_path_probability = Some(RationalJson(path_probabilities[0].clone()));
                } else if !path_probabilities.is_empty() {
                    result.path_probability_interval =
                        Some(LowHigh { low: extreme(&path_probabilities, false).to_number(), high: extreme(&path_probabilities, true).to_number() });
                } else {
                    result.path_probability = Some(None);
                }
            }
            if surface.adapter.id == AdapterId::EventMeanTimeToHappen && exact_raw {
                let mtth = values[0].to_number();
                result.effective_mtth_days = Some(mtth);
                result.timing_model = Some("verified daily discrete checks with median parameter".to_string());
                if scenario.schedule.as_ref().is_none_or(|schedule| schedule.is_empty()) {
                    result.timing_quantiles_days =
                        Some(TimingQuantiles { p10: -mtth * 0.9f64.log2(), p50: mtth, p90: -mtth * 0.1f64.log2(), p95: -mtth * 0.05f64.log2() });
                }
            }
            result
        })
        .collect();
    rank_candidates(&mut candidates);
    let scope_pools = evaluate_scope_pools(scenario, definitions);
    let mut all_unresolved: Vec<Unresolved> = surface.unsupported.clone();
    all_unresolved.extend(expanded.unresolved.iter().cloned());
    all_unresolved.extend(candidates.iter().flat_map(|candidate| candidate.unresolved.iter().cloned()));
    all_unresolved.extend(scope_pools.iter().flat_map(|pool| pool.unresolved.iter().cloned()));
    let timing = match horizon_days {
        None => ScheduledTiming::default(),
        Some(horizon) => scheduled_mtth_chance(surface, scenario, definitions, horizon),
    };
    all_unresolved.extend(timing.unresolved.iter().cloned());
    if let (Some(chance), Some(first)) = (timing.chance, candidates.first_mut()) {
        first.cumulative_chance = Some(chance);
    }
    if let (Some(interval), Some(first)) = (timing.chance_interval, candidates.first_mut()) {
        first.cumulative_chance_interval = Some(interval);
        first.support_level = SupportLevel::Bounded;
    }
    let exact_values: Vec<Rational> = candidates
        .iter()
        .filter_map(|candidate| match &candidate.raw_value {
            Some(Some(value)) => Some(Rational::parse(&value.0.to_decimal(18)).unwrap_or_else(|| value.0.clone())),
            _ => None,
        })
        .collect();
    let any = |level: SupportLevel| candidates.iter().any(|candidate| candidate.support_level == level);
    let support_level = if any(SupportLevel::Unsupported) {
        SupportLevel::Unsupported
    } else if any(SupportLevel::External) {
        SupportLevel::External
    } else if timing.chance_interval.is_some() || any(SupportLevel::Bounded) {
        SupportLevel::Bounded
    } else if surface.adapter.selection_rule == SelectionRule::ScoreOnly {
        SupportLevel::ScoreOnly
    } else {
        SupportLevel::Exact
    };
    let pool_total = (exact_values.len() == candidates.len() && surface.adapter.selection_rule == SelectionRule::ProportionalCategorical)
        .then(|| RationalJson(sum_rationals(&exact_values)));
    let summary = scenario_summary(&candidates);
    ScenarioAnalysis {
        id: scenario.id.clone(),
        label: scenario.label.clone(),
        prevalence: scenario.prevalence,
        pool_complete: surface.pool_complete,
        support_level,
        candidates,
        pool_total,
        horizon_days,
        survival_chance: timing.survival,
        survival_chance_interval: timing.survival_interval,
        timing_intervals: timing.intervals,
        scope_pools: if scope_pools.is_empty() { None } else { Some(scope_pools) },
        summary,
        unresolved: all_unresolved,
    }
}

#[cfg(test)]
#[path = "evaluation_tests.rs"]
mod tests;
