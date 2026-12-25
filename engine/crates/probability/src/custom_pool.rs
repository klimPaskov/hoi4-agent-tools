//! The weighted surface and the scenario analyses of a declared custom weighted pool.
//!
//! Ported from `src/hoi4_agent_tools/probability/service.ts` (`customSurface` and
//! `customPoolScenarios`, lines 1016 to 1117), commit `a21e67d8`. A manifest declares weights and
//! eligibility as expressions that `evaluate_custom_pool_point` (`sequence.rs`) evaluates, so its
//! surface has candidates with no AST: `weight_block`, `eligibility_block` and `document` stay
//! `None`.
//!
//! The source hash of a manifest is `hashCanonical(manifest)` of the request's JSON. The typed
//! manifest keeps a declared `null` action value, but not other defaults the request schema may
//! add, so [`custom_surface`] takes the hash as a parameter and the caller passes the hash of
//! the raw request value. [`manifest_hash`] hashes the typed manifest.

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use serde_json::Value;

use crate::adapters::probability_adapter;
use crate::model::{
    AdapterId, CandidateAnalysis, CustomWeightedPoolManifest, Map, NumberOrText, Provenance, RationalJson, ScenarioAnalysis, ScenarioSet, ScenarioSummary,
    SupportLevel, TriState, WeightedCandidate, WeightedSurface,
};
use crate::rational::Rational;
use crate::sequence::{CustomPoolPointCandidate, SequenceError, evaluate_custom_pool_point, js_number_text};

/// `hashCanonical(manifest)` of the typed manifest.
pub fn manifest_hash(manifest: &CustomWeightedPoolManifest) -> String {
    hash_canonical(&serde_json::to_value(manifest).unwrap_or(Value::Null))
}

/// `String(weight)` of a declared weight.
fn weight_text(weight: &NumberOrText) -> String {
    match weight {
        NumberOrText::Number(number) => js_number_text(*number),
        NumberOrText::Text(text) => text.clone(),
    }
}

/// `customSurface`: the weighted surface of a declared pool. `source_hash` is the canonical hash
/// of the manifest as the request declared it.
pub fn custom_surface<'a>(manifest: &CustomWeightedPoolManifest, source_revision: &str, source_hash: &str) -> WeightedSurface<'a> {
    let candidates = manifest
        .candidates
        .iter()
        .map(|candidate| {
            let mut metadata: Map<Value> = Map::new();
            if let Some(category) = &candidate.category {
                metadata.insert("category".to_string(), Value::String(category.clone()));
            }
            metadata.insert("oneTime".to_string(), Value::Bool(candidate.one_time.unwrap_or(false)));
            WeightedCandidate {
                id: candidate.id.clone(),
                adapter_id: AdapterId::CustomWeightedPool,
                source_kind: "custom_pool_candidate".to_string(),
                default_value: weight_text(&candidate.weight),
                value_expression: Some(weight_text(&candidate.weight)),
                weight_block: None,
                eligibility_block: None,
                document: None,
                provenance: vec![Provenance {
                    path: format!("manifest:{}", manifest.id),
                    root_kind: "fixture".to_string(),
                    load_order: 0,
                    source_hash: source_hash.to_string(),
                    location: None,
                    ast_path: None,
                    symbol: Some(candidate.id.clone()),
                    helper_chain: None,
                }],
                metadata,
                parent_random_pools: None,
            }
        })
        .collect();
    WeightedSurface {
        id: manifest.id.clone(),
        adapter: probability_adapter(AdapterId::CustomWeightedPool).clone(),
        candidates,
        pool_complete: true,
        source_revision: source_revision.to_string(),
        source_hash: source_hash.to_string(),
        files_scanned: Vec::new(),
        unsupported: Vec::new(),
    }
}

/// The order of `[...candidates].sort((l, r) => r.probability - l.probability || compareCodeUnits(l.id, r.id))`.
fn ranked_order(left: &CustomPoolPointCandidate, right: &CustomPoolPointCandidate) -> std::cmp::Ordering {
    let difference = right.probability - left.probability;
    if difference != 0.0 && !difference.is_nan() {
        return if difference < 0.0 { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
    }
    compare_code_units(&left.id, &right.id)
}

/// `exactProbability` of one candidate: `None` is `undefined`.
fn exact_probability(
    manifest: &CustomWeightedPoolManifest,
    candidate: &CustomPoolPointCandidate,
    exact_weight: Option<&Rational>,
    exact_total: Option<&Rational>,
) -> Option<Rational> {
    if !candidate.eligible {
        return Some(Rational::zero());
    }
    if manifest.selection.mode == "categorical_weighted" {
        return match (exact_weight, exact_total) {
            (Some(weight), Some(total)) if !total.is_zero() => weight.divide(total),
            _ => None,
        };
    }
    let chance = exact_weight?.divide(&Rational::from_int(100))?;
    Some(chance.max(&Rational::zero()).min(&Rational::one()))
}

/// `customPoolScenarios`: one analysis per scenario of the set.
pub fn custom_pool_scenarios(
    surface: &WeightedSurface<'_>,
    manifest: &CustomWeightedPoolManifest,
    scenario_set: &ScenarioSet,
) -> Result<Vec<ScenarioAnalysis>, SequenceError> {
    let mut analyses = Vec::with_capacity(scenario_set.scenarios.len());
    for scenario in &scenario_set.scenarios {
        let point = evaluate_custom_pool_point(manifest, scenario)?;
        let mut ordered = point.candidates.clone();
        crate::evaluation::js_sort_by(&mut ordered, ranked_order);
        let exact_total = Rational::from_f64(point.pool_total);
        let candidates: Vec<CandidateAnalysis> = point
            .candidates
            .iter()
            .map(|candidate| {
                let exact_weight = Rational::from_f64(candidate.weight);
                let exact = exact_probability(manifest, candidate, exact_weight.as_ref(), exact_total.as_ref());
                let unresolved: Vec<_> =
                    point.unresolved.iter().filter(|issue| issue.candidate_id.as_deref().is_none_or(|id| id == candidate.id)).cloned().collect();
                let rank = ordered.iter().rposition(|other| other.id == candidate.id).map(|position| position as f64 + 1.0);
                CandidateAnalysis {
                    id: candidate.id.clone(),
                    eligibility: if candidate.eligible { TriState::True } else { TriState::False },
                    support_level: if unresolved.is_empty() { SupportLevel::Exact } else { SupportLevel::Unsupported },
                    raw_value: Some(exact_weight.map(RationalJson)),
                    raw_interval: None,
                    conditional_probability: Some(Some(candidate.probability)),
                    exact_conditional_probability: exact.map(RationalJson),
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
                    rank: Some(if candidate.eligible { rank } else { None }),
                    trace: Vec::new(),
                    provenance: surface
                        .candidates
                        .iter()
                        .find(|declared| declared.id == candidate.id)
                        .map(|declared| declared.provenance.clone())
                        .unwrap_or_default(),
                    unresolved,
                }
            })
            .collect();
        let eligible: Vec<&CustomPoolPointCandidate> = ordered.iter().filter(|candidate| candidate.eligible).collect();
        let summary = ScenarioSummary {
            top_outcomes: eligible.iter().take(3).map(|candidate| candidate.id.clone()).collect(),
            bottom_eligible_outcomes: eligible[eligible.len().saturating_sub(3)..].iter().map(|candidate| candidate.id.clone()).collect(),
            impossible_outcomes: ordered.iter().filter(|candidate| candidate.probability == 0.0).map(|candidate| candidate.id.clone()).collect(),
            unresolved_outcomes: candidates.iter().filter(|candidate| !candidate.unresolved.is_empty()).map(|candidate| candidate.id.clone()).collect(),
            dominant_factors: Vec::new(),
            closest_rank_reversal: None,
        };
        analyses.push(ScenarioAnalysis {
            id: scenario.id.clone(),
            label: scenario.label.clone(),
            prevalence: scenario.prevalence,
            pool_complete: true,
            support_level: if point.unresolved.is_empty() { SupportLevel::Exact } else { SupportLevel::Unsupported },
            candidates,
            pool_total: exact_total.map(RationalJson),
            horizon_days: None,
            survival_chance: None,
            survival_chance_interval: None,
            timing_intervals: None,
            scope_pools: None,
            summary,
            unresolved: point.unresolved,
        });
    }
    Ok(analyses)
}

#[cfg(test)]
#[path = "custom_pool_tests.rs"]
mod tests;
