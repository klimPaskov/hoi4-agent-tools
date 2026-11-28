//! Before-and-after comparison of two probability analyses.
//!
//! Ported from `src/hoi4_agent_tools/probability/compare.ts` (`compareProbabilityResults` and the
//! private `raw`, `traceSignature`, `attribution`, `changedAstPaths`, `metricValue`,
//! `insideBand`), commit `a21e67d8`.
//!
//! The TypeScript reads only a few fields of `ProbabilityAnalysisResult`, so the Rust side takes
//! a [`ComparisonSide`] with exactly those: the analysis id, the scenario hash, the adapter id
//! and version, and the scenario analyses. The acceptance band is [`AcceptanceBand`]
//! (`ProbabilityAcceptanceBand`).

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{CandidateAnalysis, ChangedAstPath, ComparisonSummary, EligibilityChange, ProbabilityMetric, Regression, ScenarioAnalysis, ScenarioChange};

/// `ProbabilityAcceptanceBand`: a named range one metric of one candidate should stay inside.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptanceBand {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_id: Option<String>,
    pub candidate_id: String,
    pub metric: ProbabilityMetric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

/// What a comparison reads of one `ProbabilityAnalysisResult`.
#[derive(Clone, Copy, Debug)]
pub struct ComparisonSide<'a> {
    pub analysis_id: &'a str,
    pub scenario_hash: &'a str,
    pub adapter_id: &'a str,
    pub adapter_version: &'a str,
    pub scenarios: &'a [ScenarioAnalysis],
}

/// The wire text of a serialisable enum (`"external_factor"`, `"true"`).
fn wire_text<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        _ => String::new(),
    }
}

/// `raw`: the number of a candidate's exact raw value.
fn raw(candidate: Option<&CandidateAnalysis>) -> Option<f64> {
    candidate?.raw_value.as_ref()?.as_ref().map(|value| value.0.to_number())
}

fn conditional_probability(candidate: Option<&CandidateAnalysis>) -> Option<f64> {
    candidate?.conditional_probability.flatten()
}

fn rank(candidate: Option<&CandidateAnalysis>) -> Option<f64> {
    candidate?.rank.flatten()
}

/// `step.after?.decimal`: the decimal text of a trace step's resulting value.
fn after_decimal(step: &crate::model::ValueTraceStep) -> Option<&str> {
    step.after.as_ref()?.get("decimal")?.as_str()
}

/// `traceSignature`: one text per trace step, once each, in first-seen order.
fn trace_signature(candidate: Option<&CandidateAnalysis>) -> IndexSet<String> {
    candidate
        .map(|candidate| candidate.trace.iter())
        .into_iter()
        .flatten()
        .map(|step| format!("{}:{}:{}:{}", wire_text(&step.operation), step.expression, wire_text(&step.applied), after_decimal(step).unwrap_or("")))
        .collect()
}

/// `attribution`: what changed in the trace of one candidate.
fn attribution(before: Option<&CandidateAnalysis>, after: Option<&CandidateAnalysis>) -> Vec<String> {
    let Some(before_candidate) = before else { return vec!["candidate added".to_string()] };
    let Some(after_candidate) = after else { return vec!["candidate removed".to_string()] };
    let before_trace = trace_signature(before);
    let after_trace = trace_signature(after);
    let mut changes: Vec<String> = after_trace.iter().filter(|item| !before_trace.contains(*item)).map(|item| format!("added {item}")).collect();
    changes.extend(before_trace.iter().filter(|item| !after_trace.contains(*item)).map(|item| format!("removed {item}")));
    if before_candidate.eligibility != after_candidate.eligibility {
        changes.insert(0, format!("eligibility {} -> {}", wire_text(&before_candidate.eligibility), wire_text(&after_candidate.eligibility)));
    }
    if changes.is_empty() { vec!["source or scenario metadata changed".to_string()] } else { changes }
}

type TermKey = (String, String, String, Option<String>, String, Vec<String>);

/// The trace steps that carry an AST path, keyed by everything that identifies the step.
fn ast_terms(candidate: Option<&CandidateAnalysis>) -> IndexMap<TermKey, (String, Vec<String>)> {
    let mut terms = IndexMap::new();
    for step in candidate.map(|candidate| candidate.trace.iter()).into_iter().flatten() {
        let Some(provenance) = step.provenance.as_ref() else { continue };
        let Some(ast_path) = provenance.ast_path.as_ref() else { continue };
        let key = (
            wire_text(&step.operation),
            step.expression.clone(),
            wire_text(&step.applied),
            after_decimal(step).map(str::to_string),
            provenance.path.clone(),
            ast_path.clone(),
        );
        terms.insert(key, (provenance.path.clone(), ast_path.clone()));
    }
    terms
}

/// `changedAstPaths`: terms only the new analysis has, then terms only the old one had.
fn changed_ast_paths(before: Option<&CandidateAnalysis>, after: Option<&CandidateAnalysis>) -> Vec<ChangedAstPath> {
    let previous = ast_terms(before);
    let current = ast_terms(after);
    let mut changes: Vec<ChangedAstPath> = current
        .iter()
        .filter(|(key, _)| !previous.contains_key(*key))
        .map(|(_, (path, ast_path))| ChangedAstPath { change: "added".to_string(), path: path.clone(), ast_path: ast_path.clone() })
        .collect();
    changes.extend(previous.iter().filter(|(key, _)| !current.contains_key(*key)).map(|(_, (path, ast_path))| ChangedAstPath {
        change: "removed".to_string(),
        path: path.clone(),
        ast_path: ast_path.clone(),
    }));
    changes
}

fn metric_value(candidate: Option<&CandidateAnalysis>, metric: ProbabilityMetric) -> Option<f64> {
    let candidate = candidate?;
    match metric {
        ProbabilityMetric::RawValue => raw(Some(candidate)),
        ProbabilityMetric::ConditionalProbability => conditional_probability(Some(candidate)),
        ProbabilityMetric::CumulativeChance => candidate.cumulative_chance,
        ProbabilityMetric::EffectiveMtthDays => candidate.effective_mtth_days,
    }
}

fn inside_band(value: Option<f64>, band: &AcceptanceBand) -> bool {
    value.is_some_and(|value| band.min.is_none_or(|min| value >= min) && band.max.is_none_or(|max| value <= max))
}

/// `after - before` when both exist.
fn delta(before: Option<f64>, after: Option<f64>) -> Option<f64> {
    Some(after? - before?)
}

/// `a !== b` of two optional numbers (`NaN` differs from itself).
fn differs(a: Option<f64>, b: Option<f64>) -> bool {
    a != b
}

/// The ids of both lists, each once, in first-seen order.
fn union_ids<'a>(first: impl Iterator<Item = &'a str>, second: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    first.chain(second).collect::<IndexSet<&str>>().into_iter().collect()
}

/// `compareProbabilityResults`.
pub fn compare_probability_results(before: &ComparisonSide<'_>, after: &ComparisonSide<'_>, acceptance_bands: &[AcceptanceBand]) -> ComparisonSummary {
    let mut scenario_changes = Vec::new();
    let mut regressions = Vec::new();
    let scenario_ids = union_ids(before.scenarios.iter().map(|scenario| scenario.id.as_str()), after.scenarios.iter().map(|scenario| scenario.id.as_str()));
    for scenario_id in scenario_ids {
        let before_scenario = before.scenarios.iter().find(|scenario| scenario.id == scenario_id);
        let after_scenario = after.scenarios.iter().find(|scenario| scenario.id == scenario_id);
        let candidate_ids = union_ids(
            before_scenario.into_iter().flat_map(|scenario| scenario.candidates.iter().map(|candidate| candidate.id.as_str())),
            after_scenario.into_iter().flat_map(|scenario| scenario.candidates.iter().map(|candidate| candidate.id.as_str())),
        );
        for candidate_id in candidate_ids {
            let previous = before_scenario.and_then(|scenario| scenario.candidates.iter().find(|candidate| candidate.id == candidate_id));
            let current = after_scenario.and_then(|scenario| scenario.candidates.iter().find(|candidate| candidate.id == candidate_id));
            let (raw_before, raw_after) = (raw(previous), raw(current));
            let (probability_before, probability_after) = (conditional_probability(previous), conditional_probability(current));
            let (rank_before, rank_after) = (rank(previous), rank(current));
            let timing_before = previous.and_then(|candidate| candidate.effective_mtth_days);
            let timing_after = current.and_then(|candidate| candidate.effective_mtth_days);
            let cumulative_before = previous.and_then(|candidate| candidate.cumulative_chance);
            let cumulative_after = current.and_then(|candidate| candidate.cumulative_chance);
            let changed = match (previous, current) {
                (Some(previous), Some(current)) => {
                    differs(raw_before, raw_after)
                        || differs(probability_before, probability_after)
                        || differs(rank_before, rank_after)
                        || previous.eligibility != current.eligibility
                        || differs(timing_before, timing_after)
                        || differs(cumulative_before, cumulative_after)
                        || previous.unresolved.len() != current.unresolved.len()
                }
                _ => true,
            };
            if !changed {
                continue;
            }
            let eligibility_change = match (previous, current) {
                (Some(previous), Some(current)) if previous.eligibility != current.eligibility => {
                    Some(EligibilityChange { before: previous.eligibility, after: current.eligibility })
                }
                _ => None,
            };
            let unresolved_before = previous.map_or(0, |candidate| candidate.unresolved.len());
            let unresolved_after = current.map_or(0, |candidate| candidate.unresolved.len());
            scenario_changes.push(ScenarioChange {
                scenario_id: scenario_id.to_string(),
                candidate_id: candidate_id.to_string(),
                raw_delta: delta(raw_before, raw_after),
                probability_delta: delta(probability_before, probability_after),
                timing_delta_days: delta(timing_before, timing_after),
                cumulative_chance_delta: delta(cumulative_before, cumulative_after),
                rank_delta: delta(rank_before, rank_after),
                eligibility_change,
                unresolved_delta: unresolved_after as f64 - unresolved_before as f64,
                attribution: attribution(previous, current),
                changed_ast_paths: changed_ast_paths(previous, current),
            });
            if unresolved_before < unresolved_after {
                regressions.push(Regression {
                    code: "UNRESOLVED_ANALYSIS_INTRODUCED".to_string(),
                    message: format!("Patch introduced unresolved analysis for {candidate_id}"),
                    scenario_id: Some(scenario_id.to_string()),
                    candidate_id: Some(candidate_id.to_string()),
                });
            }
            if probability_before.is_some_and(|value| value > 0.0) && probability_after == Some(0.0) {
                regressions.push(Regression {
                    code: "CANDIDATE_STARVED".to_string(),
                    message: format!("Patch reduces {candidate_id} from a selectable outcome to zero probability"),
                    scenario_id: Some(scenario_id.to_string()),
                    candidate_id: Some(candidate_id.to_string()),
                });
            }
            for band in acceptance_bands {
                if band.candidate_id != candidate_id || band.scenario_id.as_deref().is_some_and(|id| id != scenario_id) {
                    continue;
                }
                let previous_metric = metric_value(previous, band.metric);
                let current_metric = metric_value(current, band.metric);
                if inside_band(previous_metric, band) && !inside_band(current_metric, band) {
                    regressions.push(Regression {
                        code: "ACCEPTANCE_BAND_REGRESSION".to_string(),
                        message: format!("Patch moves {candidate_id} outside acceptance band {}", band.id),
                        scenario_id: Some(scenario_id.to_string()),
                        candidate_id: Some(candidate_id.to_string()),
                    });
                }
            }
        }
    }
    ComparisonSummary {
        before_analysis_id: before.analysis_id.to_string(),
        after_analysis_id: after.analysis_id.to_string(),
        assumptions_changed: before.scenario_hash != after.scenario_hash,
        adapter_changed: before.adapter_id != after.adapter_id || before.adapter_version != after.adapter_version,
        scenario_changes,
        regressions,
    }
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
