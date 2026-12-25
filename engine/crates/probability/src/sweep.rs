//! Threshold-aware parameter sweeps of a weighted surface: one-path and pairwise grids, rank
//! reversals, breakpoints, local elasticities and pairwise interactions.
//!
//! Ported from `src/hoi4_agent_tools/probability/sweep.ts` (`sweepSurface`, `declaredValues`,
//! `defaultRange`, `values`, `point`, `discoverReversals`, `localElasticities`,
//! `pairwiseInteractions`, `SweepRequest`, `SweepResult`, `DefaultedSweepRange`), commit `a21e67d8`.
//!
//! Differences from the TypeScript, none of which changes an answer:
//! - The cancellation signal is a `cancelled: &dyn Fn() -> bool`; an abort is [`SweepError::Cancelled`].
//! - The result is a [`SweepResultBody`] (the five summaries of the wire result) plus the
//!   defaulted ranges the service reports as a diagnostic.
//! - The assigned values of a point are kept in the order `Object.entries` lists them (integer-like
//!   paths first), the order the TypeScript object serialises in.
//! - A grid cell that is missing from a pairwise group is skipped; the TypeScript would throw a
//!   `TypeError` there, which cannot happen for a grid the sweep itself built.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::definitions::Definitions;
use crate::evaluation::{condition_breakpoint_values, evaluate_surface_scenario, js_sort_by};
use crate::model::{
    InteractionCell, LocalElasticity, Map, PairwiseInteraction, RankReversal, Scenario, ScenarioScalar, ScenarioValue, SweepPoint, SweepPointCandidate,
    SweepResultBody, WeightedSurface,
};
use crate::rational::json_number;
use crate::scenario_state::{js_entries, scenario_path_value, set_scenario_path_value};
use crate::simulation::{Cancelled, numeric_order};
use crate::source_analysis::ServiceError;

/// `SweepRequest`.
#[derive(Clone, Debug, PartialEq)]
pub struct SweepRequest {
    pub paths: Vec<String>,
    pub steps: u64,
    pub pairwise: bool,
    pub find_rank_reversals: bool,
}

/// Paths swept over a default range because the scenario declared only a current value.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultedSweepRange {
    pub scenario_id: String,
    pub path: String,
    pub current: f64,
    pub min: f64,
    pub max: f64,
}

/// `SweepResult`: the wire body and the defaulted ranges.
#[derive(Clone, Debug, PartialEq)]
pub struct SweepResult {
    pub body: SweepResultBody,
    pub defaulted_ranges: Vec<DefaultedSweepRange>,
}

/// What stops a sweep: a refused request (`ServiceError`) or the caller's abort.
#[derive(Clone, Debug, PartialEq)]
pub enum SweepError {
    Service(ServiceError),
    Cancelled(Cancelled),
}

impl std::fmt::Display for SweepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SweepError::Service(error) => error.fmt(f),
            SweepError::Cancelled(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SweepError {}

impl From<ServiceError> for SweepError {
    fn from(error: ServiceError) -> SweepError {
        SweepError::Service(error)
    }
}

pub const MAX_SWEEP_POINTS: usize = 250_000;

/// `defaultRange`: from zero to twice the current value, so the declared value sits in the middle
/// of the sweep.
fn default_range(current: f64) -> (f64, f64) {
    if current == 0.0 {
        return (0.0, 1.0);
    }
    if current > 0.0 { (0.0, current * 2.0) } else { (current * 2.0, 0.0) }
}

/// `[...new Set(values)]` then `.sort((left, right) => left - right)`.
fn distinct_sorted(values: Vec<f64>) -> Vec<f64> {
    let mut seen: HashSet<u64> = HashSet::new();
    let mut distinct: Vec<f64> = Vec::new();
    for value in values {
        // SameValueZero: `-0` equals `0` and a Set stores `+0`; every `NaN` is one value.
        let normalised = if value == 0.0 { 0.0 } else { value };
        let key = if normalised.is_nan() { f64::NAN.to_bits() } else { normalised.to_bits() };
        if seen.insert(key) {
            distinct.push(normalised);
        }
    }
    js_sort_by(&mut distinct, |left, right| numeric_order(*left, *right));
    distinct
}

/// `values`: `steps` points evenly spread over the range (the single value of a degenerate range).
fn range_values(min: f64, max: f64, steps: u64) -> Vec<f64> {
    if min == max {
        return vec![min];
    }
    let divisor = steps as f64 - 1.0;
    (0..steps).map(|index| min + ((max - min) * index as f64) / divisor).collect()
}

fn details(pairs: Vec<(&str, Value)>) -> Option<Map<Value>> {
    Some(pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

/// `declaredValues`: the values of one path the sweep visits in one scenario.
fn declared_values(
    surface: &WeightedSurface<'_>,
    scenario: &Scenario,
    path: &str,
    steps: u64,
    defaulted: &mut Vec<DefaultedSweepRange>,
) -> Result<Vec<f64>, ServiceError> {
    let uncertain = scenario.uncertain_inputs.iter().flatten().find(|input| input.path == path);
    if let Some(range) = uncertain.and_then(|input| input.range.as_ref()) {
        let mut values = range_values(range.min, range.max, steps);
        values.extend(condition_breakpoint_values(surface, range.min, range.max));
        return Ok(distinct_sorted(values));
    }
    if let Some(alternatives) = uncertain.and_then(|input| input.alternatives.as_ref()) {
        let values: Vec<f64> = alternatives
            .iter()
            .filter_map(|value| match value {
                ScenarioScalar::Number(number) => Some(*number),
                _ => None,
            })
            .collect();
        if !values.is_empty() {
            return Ok(distinct_sorted(values));
        }
    }
    if let Some(ScenarioValue::Scalar(ScenarioScalar::Number(current))) = scenario_path_value(scenario, path) {
        let current = *current;
        // Only a current value is declared. Sweeping it as one point would ignore the requested
        // steps, so spread them over a default range and report the range that was chosen.
        let (min, max) = default_range(current);
        if !defaulted.iter().any(|item| item.scenario_id == scenario.id && item.path == path) {
            defaulted.push(DefaultedSweepRange { scenario_id: scenario.id.clone(), path: path.to_string(), current, min, max });
        }
        return Ok(range_values(min, max, steps));
    }
    Err(ServiceError::new(
        "PROBABILITY_SWEEP_RANGE_REQUIRED",
        "Every sweep path requires a scenario range, numeric alternatives, or numeric state value",
        details(vec![("scenarioId", Value::from(scenario.id.clone())), ("path", Value::from(path))]),
    ))
}

/// `point`: the surface evaluated with the assigned values written into the scenario.
fn point(
    surface: &WeightedSurface<'_>,
    scenario: &Scenario,
    definitions: &Definitions<'_>,
    path: &str,
    value: f64,
    assigned: &IndexMap<String, f64>,
) -> SweepPoint {
    let mut updated = scenario.clone();
    updated.uncertain_inputs = Some(Vec::new());
    // `Object.entries` lists integer-like keys first, in ascending order.
    let ordered: Map<f64> = assigned.iter().map(|(key, value)| (key.clone(), *value)).collect();
    let entries: Vec<(String, f64)> = js_entries(&ordered).into_iter().map(|(key, value)| (key.clone(), *value)).collect();
    for (assigned_path, assigned_value) in &entries {
        set_scenario_path_value(&mut updated, assigned_path, &ScenarioValue::Scalar(ScenarioScalar::Number(*assigned_value)));
    }
    let evaluated = evaluate_surface_scenario(surface, &updated, definitions, None);
    let candidates = evaluated
        .candidates
        .iter()
        .map(|candidate| SweepPointCandidate {
            id: candidate.id.clone(),
            raw_value: match &candidate.raw_value {
                Some(Some(raw)) => Some(raw.0.to_number()),
                _ => None,
            },
            conditional_probability: match candidate.conditional_probability {
                Some(Some(probability)) => Some(probability),
                _ => None,
            },
            rank: match candidate.rank {
                Some(Some(rank)) => Some(rank),
                _ => None,
            },
        })
        .collect();
    SweepPoint {
        scenario_id: scenario.id.clone(),
        path: path.to_string(),
        value,
        values: if entries.len() > 1 { Some(entries.into_iter().collect()) } else { None },
        candidates,
    }
}

/// `leader`: the candidate ranked first.
fn leader(point: &SweepPoint) -> Option<&str> {
    point.candidates.iter().find(|candidate| candidate.rank == Some(1.0)).map(|candidate| candidate.id.as_str())
}

/// The indexes of the points of each group, in order of first appearance, sorted by value.
fn sorted_groups(points: &[SweepPoint], keep: impl Fn(&SweepPoint) -> bool, key: impl Fn(&SweepPoint) -> String) -> Vec<Vec<usize>> {
    let mut groups: IndexMap<String, Vec<usize>> = IndexMap::new();
    for (index, item) in points.iter().enumerate() {
        if keep(item) {
            groups.entry(key(item)).or_default().push(index);
        }
    }
    groups
        .into_values()
        .map(|mut group| {
            js_sort_by(&mut group, |left, right| numeric_order(points[*left].value, points[*right].value));
            group
        })
        .collect()
}

/// `discoverReversals`: consecutive points of one path whose leading candidate differs.
fn discover_reversals(points: &[SweepPoint]) -> Vec<RankReversal> {
    let mut output = Vec::new();
    for group in sorted_groups(points, |_| true, |item| format!("{}:{}", item.scenario_id, item.path)) {
        for pair in group.windows(2) {
            let (before, after) = (&points[pair[0]], &points[pair[1]]);
            let (Some(before_leader), Some(after_leader)) = (leader(before), leader(after)) else { continue };
            if before_leader == after_leader {
                continue;
            }
            output.push(RankReversal {
                scenario_id: before.scenario_id.clone(),
                path: before.path.clone(),
                between: (before.value, after.value),
                before_leader: before_leader.to_string(),
                after_leader: after_leader.to_string(),
            });
        }
    }
    output
}

/// `candidateMetrics`: the raw value and conditional probability of a candidate of the point (the
/// last candidate of that id, as a `Map` built from the list keeps).
fn candidate_metrics(point: &SweepPoint, candidate_id: &str) -> Vec<(&'static str, f64)> {
    let Some(candidate) = point.candidates.iter().rev().find(|candidate| candidate.id == candidate_id) else { return Vec::new() };
    let mut metrics = Vec::new();
    if let Some(value) = candidate.raw_value {
        metrics.push(("raw_value", value));
    }
    if let Some(value) = candidate.conditional_probability {
        metrics.push(("conditional_probability", value));
    }
    metrics
}

fn metric_value(point: &SweepPoint, candidate_id: &str, metric: &str) -> Option<f64> {
    candidate_metrics(point, candidate_id).into_iter().find(|(name, _)| *name == metric).map(|(_, value)| value)
}

/// `localElasticities`: slope and elasticity between consecutive one-path points.
fn local_elasticities(points: &[SweepPoint]) -> Vec<LocalElasticity> {
    let mut output = Vec::new();
    for group in sorted_groups(points, |item| item.values.is_none(), |item| format!("{}\0{}", item.scenario_id, item.path)) {
        for pair in group.windows(2) {
            let (before, after) = (&points[pair[0]], &points[pair[1]]);
            let delta_input = after.value - before.value;
            if delta_input == 0.0 {
                continue;
            }
            for candidate in &after.candidates {
                let before_metrics = candidate_metrics(before, &candidate.id);
                for (metric, after_value) in candidate_metrics(after, &candidate.id) {
                    // `new Map(entries).get(metric)`: the last entry of that metric.
                    let Some((_, before_value)) = before_metrics.iter().rev().find(|(name, _)| *name == metric) else { continue };
                    let before_value = *before_value;
                    let slope = (after_value - before_value) / delta_input;
                    let midpoint_input = (before.value + after.value) / 2.0;
                    let midpoint_output = (before_value + after_value) / 2.0;
                    output.push(LocalElasticity {
                        scenario_id: after.scenario_id.clone(),
                        path: after.path.clone(),
                        candidate_id: candidate.id.clone(),
                        metric: metric.to_string(),
                        between: (before.value, after.value),
                        slope,
                        elasticity: if midpoint_input == 0.0 || midpoint_output == 0.0 { None } else { Some((slope * midpoint_input) / midpoint_output) },
                    });
                }
            }
        }
    }
    output
}

/// The key a coordinate has in the TypeScript `${left}\0${right}` text: equal numbers (`-0` and
/// `0` included) share it.
fn coordinate_key(value: f64) -> u64 {
    if value.is_nan() {
        f64::NAN.to_bits()
    } else if value == 0.0 {
        0.0f64.to_bits()
    } else {
        value.to_bits()
    }
}

/// `pairwiseInteractions`: the mixed second difference of every cell of a pairwise grid.
fn pairwise_interactions(points: &[SweepPoint]) -> Vec<PairwiseInteraction> {
    let mut output = Vec::new();
    let mut groups: IndexMap<String, Vec<usize>> = IndexMap::new();
    for (index, item) in points.iter().enumerate() {
        if item.values.is_some() {
            groups.entry(format!("{}\0{}", item.scenario_id, item.path)).or_default().push(index);
        }
    }
    for group in groups.values() {
        let Some(first) = group.first().map(|index| &points[*index]) else { continue };
        let paths: Vec<&str> = first.path.split('|').collect();
        if paths.len() != 2 {
            continue;
        }
        let (left_path, right_path) = (paths[0], paths[1]);
        let coordinate = |item: &SweepPoint, path: &str| item.values.as_ref().and_then(|values| values.get(path)).copied().unwrap_or(f64::NAN);
        let left_values = distinct_sorted(group.iter().map(|index| coordinate(&points[*index], left_path)).collect());
        let right_values = distinct_sorted(group.iter().map(|index| coordinate(&points[*index], right_path)).collect());
        let mut by_coordinates: HashMap<(u64, u64), &SweepPoint> = HashMap::new();
        for index in group {
            let item = &points[*index];
            by_coordinates.insert((coordinate_key(coordinate(item, left_path)), coordinate_key(coordinate(item, right_path))), item);
        }
        for left_index in 1..left_values.len() {
            for right_index in 1..right_values.len() {
                let (left_low, left_high) = (left_values[left_index - 1], left_values[left_index]);
                let (right_low, right_high) = (right_values[right_index - 1], right_values[right_index]);
                let cell = |left: f64, right: f64| by_coordinates.get(&(coordinate_key(left), coordinate_key(right))).copied();
                let (Some(low_low), Some(high_low), Some(low_high), Some(high_high)) =
                    (cell(left_low, right_low), cell(left_high, right_low), cell(left_low, right_high), cell(left_high, right_high))
                else {
                    continue;
                };
                for candidate in &high_high.candidates {
                    for (metric, high_high_value) in candidate_metrics(high_high, &candidate.id) {
                        let (Some(low_low_value), Some(high_low_value), Some(low_high_value)) = (
                            metric_value(low_low, &candidate.id, metric),
                            metric_value(high_low, &candidate.id, metric),
                            metric_value(low_high, &candidate.id, metric),
                        ) else {
                            continue;
                        };
                        let mixed_difference = high_high_value - high_low_value - low_high_value + low_low_value;
                        output.push(PairwiseInteraction {
                            scenario_id: high_high.scenario_id.clone(),
                            paths: (left_path.to_string(), right_path.to_string()),
                            candidate_id: candidate.id.clone(),
                            metric: metric.to_string(),
                            cell: InteractionCell { left: (left_low, left_high), right: (right_low, right_high) },
                            mixed_difference,
                            mixed_difference_per_unit: mixed_difference / ((left_high - left_low) * (right_high - right_low)),
                        });
                    }
                }
            }
        }
    }
    output
}

fn limit_exceeded() -> ServiceError {
    ServiceError::new(
        "PROBABILITY_SWEEP_LIMIT",
        "Expanded threshold-aware sweep exceeds the analysis point limit",
        details(vec![("limit", Value::from(MAX_SWEEP_POINTS as u64))]),
    )
}

/// The abort check of the TypeScript: every 1024th point.
fn check_point(points: &[SweepPoint], cancelled: &dyn Fn() -> bool) -> Result<(), SweepError> {
    if (points.len() & 1023) == 0 && cancelled() {
        return Err(SweepError::Cancelled(Cancelled));
    }
    if points.len() >= MAX_SWEEP_POINTS {
        return Err(SweepError::Service(limit_exceeded()));
    }
    Ok(())
}

/// `sweepSurface`: every requested path, or every pair of paths for a pairwise sweep, over the
/// declared range of each scenario with the thresholds of the surface added to it.
pub fn sweep_surface(
    surface: &WeightedSurface<'_>,
    scenarios: &[Scenario],
    definitions: &Definitions<'_>,
    request: &SweepRequest,
    cancelled: &dyn Fn() -> bool,
) -> Result<SweepResult, SweepError> {
    let scenario_count = scenarios.len() as f64;
    let path_count = request.paths.len() as f64;
    let steps = request.steps as f64;
    let estimate =
        if request.pairwise { scenario_count * (path_count * (path_count - 1.0) / 2.0).max(1.0) * steps.powi(2) } else { scenario_count * path_count * steps };
    if estimate > MAX_SWEEP_POINTS as f64 {
        return Err(SweepError::Service(ServiceError::new(
            "PROBABILITY_SWEEP_LIMIT",
            "Requested sweep exceeds the analysis point limit",
            details(vec![("estimatedPoints", json_number(estimate)), ("limit", Value::from(MAX_SWEEP_POINTS as u64))]),
        )));
    }
    let mut points: Vec<SweepPoint> = Vec::new();
    let mut defaulted_ranges: Vec<DefaultedSweepRange> = Vec::new();
    for scenario in scenarios {
        if request.pairwise && request.paths.len() > 1 {
            for left_index in 0..request.paths.len() {
                for right_index in left_index + 1..request.paths.len() {
                    let (left_path, right_path) = (&request.paths[left_index], &request.paths[right_index]);
                    let left_values = declared_values(surface, scenario, left_path, request.steps, &mut defaulted_ranges)?;
                    let right_values = declared_values(surface, scenario, right_path, request.steps, &mut defaulted_ranges)?;
                    let pair_path = format!("{left_path}|{right_path}");
                    for left in &left_values {
                        for right in &right_values {
                            check_point(&points, cancelled)?;
                            // `{ [leftPath]: left, [rightPath]: right }`: the same path twice keeps the later value.
                            let mut assigned: IndexMap<String, f64> = IndexMap::new();
                            assigned.insert(left_path.clone(), *left);
                            assigned.insert(right_path.clone(), *right);
                            points.push(point(surface, scenario, definitions, &pair_path, *left, &assigned));
                        }
                    }
                }
            }
        } else {
            for path in &request.paths {
                for value in declared_values(surface, scenario, path, request.steps, &mut defaulted_ranges)? {
                    check_point(&points, cancelled)?;
                    let mut assigned: IndexMap<String, f64> = IndexMap::new();
                    assigned.insert(path.clone(), value);
                    points.push(point(surface, scenario, definitions, path, value, &assigned));
                }
            }
        }
    }
    let rank_reversals = if request.find_rank_reversals { discover_reversals(&points) } else { Vec::new() };
    let breakpoints: Vec<SweepPoint> = rank_reversals
        .iter()
        .flat_map(|reversal| {
            let (low, high) = reversal.between;
            points
                .iter()
                .filter(move |item| item.scenario_id == reversal.scenario_id && item.path == reversal.path && (item.value == low || item.value == high))
                .cloned()
        })
        .collect();
    let local_elasticities = local_elasticities(&points);
    let pairwise_interactions = pairwise_interactions(&points);
    Ok(SweepResult { body: SweepResultBody { points, rank_reversals, breakpoints, local_elasticities, pairwise_interactions }, defaulted_ranges })
}

#[cfg(test)]
#[path = "sweep_tests.rs"]
mod tests;
