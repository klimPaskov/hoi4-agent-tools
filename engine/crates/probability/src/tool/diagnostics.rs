//! Diagnostics of a probability result.
//!
//! Ported from `src/hoi4_agent_tools/probability/service.ts` (lines 183 to 970: the diagnostic
//! thresholds, `candidateMetric`, `insideBand`, `filterCandidateMetrics`, `unmetMetricDiagnostics`,
//! `diagnosticsFor`, `gameVersionDiagnostics`, `deduplicateUnresolved`, `resultStatus`,
//! `resultWithoutResources`, `visualOutputs`, `customSurface` and `surfaceReport`).
//!
//! The result data travels as `serde_json::Value` at this layer: scenarios are the JSON of
//! `ScenarioAnalysis`, the surface is the JSON of the TypeScript `SurfaceSummary`. A TypeScript
//! `undefined` is a missing key, so "present" below means "the key exists" (a `null` counts as
//! present, as it does in JavaScript). Numbers JavaScript computes are written as integers when
//! they are whole (see [`num`]), because JavaScript has no integer type.
//!
//! API contract (do not change signatures without telling the integrator):
//!
//! ```text
//! pub struct DiagnosticOptions<'a> { requested_metrics: Option<&'a [String]>, sweep: Option<&'a Value>,
//!     simulation: Option<&'a [Value]>, acceptance_bands: Option<&'a [Value]>,
//!     diagnostic_thresholds: Option<&'a Value>, unresolved: Option<&'a [Value]> }
//! pub fn diagnostics_for(scenarios: &[Value], surface: &Value, options: &DiagnosticOptions) -> Vec<Value>
//! pub fn game_version_diagnostics(verification: &Value) -> Vec<Value>
//! pub fn deduplicate_unresolved(values: Vec<Value>) -> Vec<Value>
//! pub fn result_status(unresolved: &[Value]) -> &'static str
//! pub fn filter_candidate_metrics(candidate: &Value, metrics: &BTreeSet<String>) -> Value
//! pub fn resolved_thresholds(values: Option<&Value>) -> Value            // DEFAULT_DIAGNOSTIC_THRESHOLDS merged
//! pub fn custom_surface(manifest: &Value, source_revision: &str) -> Value  // SurfaceSummary
//! pub fn surface_report(surface: &Value, verification: &Value) -> Value
//! pub fn visual_outputs(outputs: Option<&[String]>) -> Vec<String>
//! pub fn result_without_resources(result: &Value) -> Value
//! ```

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use hoi4_core::canonical::hash_canonical;
use serde_json::{Map, Value, json};

use crate::adapters::probability_adapter;
use crate::model::AdapterId;
use crate::sequence::js_number_text;
use crate::simulation::locale_compare;

pub use crate::model::VERIFIED_GAME_VERSION;
/// `VERIFIED_GAME_RAW_VERSION` of `model.ts`.
pub const VERIFIED_GAME_RAW_VERSION: &str = "1.19.5.0";
/// `VERIFIED_GAME_CHECKSUM` of `model.ts`.
pub const VERIFIED_GAME_CHECKSUM: &str = "c184";

/// The `extra` argument of `diagnosticsFor`. `simulation` is carried for the caller's sake: the
/// TypeScript function never reads it.
#[derive(Clone, Copy, Default)]
pub struct DiagnosticOptions<'a> {
    pub requested_metrics: Option<&'a [String]>,
    pub sweep: Option<&'a Value>,
    pub simulation: Option<&'a [Value]>,
    pub acceptance_bands: Option<&'a [Value]>,
    pub diagnostic_thresholds: Option<&'a Value>,
    pub unresolved: Option<&'a [Value]>,
}

// ---------------------------------------------------------------------------------------------
// JSON helpers with the semantics of the TypeScript the code was ported from.

/// A JavaScript number as JSON: whole values are integers, non-finite ones are `null` (what
/// `JSON.stringify` writes).
fn num(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        return Value::from(value as i64);
    }
    Value::from(value)
}

/// The number a JavaScript comparison or subtraction sees: `null` coerces to 0, anything but a
/// number or `null` is not a number here.
fn js_num(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Null => Some(0.0),
        _ => None,
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

fn num_field(value: &Value, key: &str) -> Option<f64> {
    field(value, key).and_then(js_num)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    field(value, key).and_then(Value::as_str)
}

fn array_field<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    field(value, key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

fn truthy_field(value: &Value, key: &str) -> bool {
    matches!(field(value, key), Some(Value::Bool(true)))
}

/// `${value}` of a string or number.
fn js_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => match number.as_f64() {
            Some(float) if number.as_i64().is_none() && number.as_u64().is_none() => js_number_text(float),
            _ => number.to_string(),
        },
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(other) => other.to_string(),
        None => "undefined".to_string(),
    }
}

/// `a === b` for the identifiers and strings the diagnostics compare.
fn same(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(Value::String(left)), Some(Value::String(right))) => left == right,
        (Some(Value::Number(left)), Some(Value::Number(right))) => left.as_f64() == right.as_f64(),
        (Some(left), Some(right)) => left == right,
        (None, None) => true,
        _ => false,
    }
}

/// `candidate.provenance[0]?.location`, when present.
fn first_location(item: &Value) -> Option<Value> {
    field(item, "provenance")?.get(0)?.get("location").cloned()
}

/// `step.provenance?.location`, when present.
fn step_location(step: &Value) -> Option<Value> {
    field(step, "provenance")?.get("location").cloned()
}

/// One `Diagnostic` object: `location` and `details` are omitted when `None`.
fn diagnostic(code: &str, severity: &str, category: &str, message: String, location: Option<Value>, details: Option<Value>) -> Value {
    let mut object = Map::new();
    object.insert("code".into(), Value::from(code));
    object.insert("severity".into(), Value::from(severity));
    object.insert("category".into(), Value::from(category));
    object.insert("message".into(), Value::from(message));
    if let Some(location) = location {
        object.insert("location".into(), location);
    }
    if let Some(details) = details {
        object.insert("details".into(), details);
    }
    Value::Object(object)
}

fn conditional_probability(candidate: &Value) -> Option<f64> {
    field(candidate, "conditionalProbability").filter(|value| !value.is_null()).and_then(js_num)
}

/// `item?.first ?? item?.second` as a number: `null` and a missing key fall through to `second`.
fn nullish_number(item: Option<&Value>, first: &str, second: &str) -> Option<f64> {
    let item = item?;
    match field(item, first) {
        Some(value) if !value.is_null() => js_num(value),
        _ => field(item, second).and_then(js_num),
    }
}

// ---------------------------------------------------------------------------------------------
// Thresholds, bands and candidate filters.

/// `DEFAULT_DIAGNOSTIC_THRESHOLDS`.
fn default_thresholds() -> Map<String, Value> {
    let mut defaults = Map::new();
    defaults.insert("dominantProbability".into(), json!(0.9));
    defaults.insert("dominantScenarioPrevalence".into(), json!(0.8));
    defaults.insert("starvedProbability".into(), json!(0.01));
    defaults.insert("negligibleCumulativeChance".into(), json!(0.01));
    defaults.insert("extremeGrowthRatio".into(), json!(1000));
    defaults.insert("thresholdCliffDelta".into(), json!(0.5));
    defaults.insert("rareOutcomeMinimumObservations".into(), json!(20));
    defaults
}

/// `resolvedThresholds`: `{ ...DEFAULT_DIAGNOSTIC_THRESHOLDS, ...values }`.
pub fn resolved_thresholds(values: Option<&Value>) -> Value {
    let mut thresholds = default_thresholds();
    if let Some(Value::Object(values)) = values {
        for (key, value) in values {
            thresholds.insert(key.clone(), value.clone());
        }
    }
    Value::Object(thresholds)
}

/// `candidateMetric`: the number a band metric reads from a candidate, if the candidate has it.
fn candidate_metric(candidate: Option<&Value>, metric: &str) -> Option<f64> {
    let candidate = candidate?;
    match metric {
        "conditional_probability" => conditional_probability(candidate),
        "cumulative_chance" => num_field(candidate, "cumulativeChance"),
        "effective_mtth_days" => num_field(candidate, "effectiveMtthDays"),
        _ => match field(candidate, "rawValue") {
            Some(raw @ Value::Object(_)) => num_field(raw, "value"),
            _ => None,
        },
    }
}

/// `insideBand`.
fn inside_band(value: f64, band: &Value) -> bool {
    let above_min = match field(band, "min") {
        None => true,
        Some(min) => js_num(min).is_some_and(|min| value >= min),
    };
    let below_max = match field(band, "max") {
        None => true,
        Some(max) => js_num(max).is_some_and(|max| value <= max),
    };
    above_min && below_max
}

/// The keys of one metric group of a candidate, in `filterCandidateMetrics`.
const METRIC_GROUPS: [(&str, &[&str]); 4] = [
    ("raw_value", &["rawValue", "rawInterval"]),
    (
        "conditional_probability",
        &[
            "conditionalProbability",
            "exactConditionalProbability",
            "pathProbability",
            "exactPathProbability",
            "pathProbabilityInterval",
            "conditionalProbabilityInterval",
            "confidenceInterval",
            "sampledFrequency",
        ],
    ),
    (
        "effective_mtth_days",
        &[
            "effectiveMtthDays",
            "timingModel",
            "timingQuantilesDays",
            "timingQuantileIntervals",
            "timingSampleCount",
            "timingEvaluations",
            "timingReservoirCapacity",
            "timingMethod",
            "timingConfidenceMethod",
        ],
    ),
    ("cumulative_chance", &["cumulativeChance", "cumulativeChanceInterval"]),
];

/// `filterCandidateMetrics`: with requested metrics, a candidate keeps only the fields of those
/// metrics (and everything that belongs to no metric group).
pub fn filter_candidate_metrics(candidate: &Value, metrics: &BTreeSet<String>) -> Value {
    if metrics.is_empty() {
        return candidate.clone();
    }
    let mut filtered = candidate.clone();
    if let Value::Object(object) = &mut filtered {
        for (metric, keys) in METRIC_GROUPS {
            if metrics.contains(metric) {
                continue;
            }
            for key in keys {
                object.remove(*key);
            }
        }
    }
    filtered
}

/// A requested metric that no candidate carries gets a reason instead of a silent null.
fn unmet_metric_diagnostics(scenarios: &[Value], surface: &Value, requested: &[String]) -> Vec<Value> {
    let mut output = Vec::new();
    let adapter = field(surface, "adapter").cloned().unwrap_or(Value::Null);
    let adapter_id = str_field(&adapter, "id").unwrap_or("");
    let candidates: Vec<&Value> = scenarios.iter().flat_map(|scenario| array_field(scenario, "candidates")).collect();
    let timed = adapter_id == "event_mean_time_to_happen";
    let pending = candidates.iter().any(|candidate| str_field(candidate, "eligibility") == Some("unresolved"))
        || scenarios.iter().any(|scenario| !array_field(scenario, "unresolved").is_empty());
    let reason_for = |metric: &str| -> Option<String> {
        let carried = candidates.iter().any(|candidate| match metric {
            "conditional_probability" => field(candidate, "conditionalProbability").is_some_and(|value| !value.is_null()),
            "cumulative_chance" => field(candidate, "cumulativeChance").is_some(),
            "effective_mtth_days" => field(candidate, "effectiveMtthDays").is_some(),
            _ => field(candidate, "rawValue").is_some_and(|value| !value.is_null()),
        });
        if carried {
            return None;
        }
        if metric == "conditional_probability" {
            if str_field(&adapter, "selectionRule") == Some("score_only") {
                return Some(format!("{adapter_id} is score-only, so its weights are not normalized into probabilities"));
            }
            if timed {
                return Some("a mean time to happen is a timing model with no categorical probability; use cumulative_chance with horizonDays".to_string());
            }
            if !truthy_field(surface, "poolComplete") && truthy_field(&adapter, "completePoolRequired") {
                return Some("the candidate pool is not proven complete".to_string());
            }
        }
        if metric == "cumulative_chance" || metric == "effective_mtth_days" {
            if !timed {
                return Some(format!("{adapter_id} has no timing model"));
            }
            if metric == "cumulative_chance" && scenarios.iter().all(|scenario| field(scenario, "horizonDays").is_none()) {
                return Some("cumulative_chance needs horizonDays, the number of days to accumulate over".to_string());
            }
        }
        Some(
            if pending {
                "a condition or value in the source needs a scenario fact that was not declared (see missingInputs)"
            } else {
                "the adapter did not produce this metric for the evaluated candidates"
            }
            .to_string(),
        )
    };
    for metric in requested {
        if let Some(reason) = reason_for(metric) {
            output.push(diagnostic(
                "PROBABILITY_METRIC_NOT_COMPUTED",
                "warning",
                "validation",
                format!("{metric} was requested but not computed: {reason}"),
                None,
                Some(json!({ "metric": metric, "adapterId": adapter_id })),
            ));
        }
    }
    output
}

// ---------------------------------------------------------------------------------------------
// diagnosticsFor

/// An insertion-ordered `Map<string, Vec<T>>`.
struct Groups<'a> {
    index: HashMap<String, usize>,
    entries: Vec<(String, Vec<&'a Value>)>,
}

impl<'a> Groups<'a> {
    fn new() -> Groups<'a> {
        Groups { index: HashMap::new(), entries: Vec::new() }
    }

    fn push(&mut self, key: String, value: &'a Value) {
        match self.index.get(&key) {
            Some(&position) => self.entries[position].1.push(value),
            None => {
                self.index.insert(key.clone(), self.entries.len());
                self.entries.push((key, vec![value]));
            }
        }
    }
}

/// `diagnosticsFor`.
pub fn diagnostics_for(scenarios: &[Value], surface: &Value, options: &DiagnosticOptions) -> Vec<Value> {
    let mut diagnostics = unmet_metric_diagnostics(scenarios, surface, options.requested_metrics.unwrap_or(&[]));
    let thresholds = resolved_thresholds(options.diagnostic_thresholds);
    let threshold = |name: &str| num_field(&thresholds, name).unwrap_or(f64::NAN);
    let dominant_probability = threshold("dominantProbability");
    let starved_probability = threshold("starvedProbability");
    let negligible_cumulative_chance = threshold("negligibleCumulativeChance");
    let extreme_growth_ratio = threshold("extremeGrowthRatio");
    let threshold_cliff_delta = threshold("thresholdCliffDelta");
    let dominant_scenario_prevalence = threshold("dominantScenarioPrevalence");

    let null = Value::Null;
    let adapter = field(surface, "adapter").unwrap_or(&null);
    let adapter_id = str_field(adapter, "id").unwrap_or("");
    let surface_candidates = array_field(surface, "candidates");

    if !truthy_field(surface, "poolComplete") && truthy_field(adapter, "completePoolRequired") {
        diagnostics.push(diagnostic(
            "PROBABILITY_CANDIDATE_POOL_INCOMPLETE",
            "warning",
            "validation",
            "The complete candidate pool is not proven, so normalized probabilities are withheld".to_string(),
            None,
            Some(json!({ "adapterId": adapter_id, "candidatesFound": surface_candidates.len() })),
        ));
    }
    if adapter_id == "event_option_ai_chance"
        && !surface_candidates.is_empty()
        && surface_candidates.iter().all(|candidate| truthy_field(candidate, "hasEligibility"))
    {
        diagnostics.push(diagnostic(
            "EVENT_OPTION_FALLBACK_NOT_PROVEN",
            "warning",
            "validation",
            "Every discovered option is gated; no unconditional AI fallback option is proven".to_string(),
            None,
            None,
        ));
    }

    for scenario in scenarios {
        let scenario_id = js_text(field(scenario, "id"));
        let scenario_candidates = array_field(scenario, "candidates");
        let probabilities: Vec<f64> = scenario_candidates.iter().filter_map(conditional_probability).collect();
        if probabilities.iter().any(|probability| *probability >= dominant_probability) {
            let maximum =
                probabilities.iter().copied().fold(f64::NEG_INFINITY, |left, right| if left.is_nan() || right.is_nan() { f64::NAN } else { left.max(right) });
            diagnostics.push(diagnostic(
                "PROBABILITY_DOMINANT_OUTCOME",
                "warning",
                "design",
                format!("Scenario {scenario_id} has an outcome at or above the configured dominance threshold"),
                None,
                Some(json!({ "scenarioId": field(scenario, "id"), "maximum": num(maximum) })),
            ));
        }
        for candidate in scenario_candidates {
            let candidate_id = js_text(field(candidate, "id"));
            let probability = conditional_probability(candidate);
            let details = || Some(json!({ "scenarioId": field(scenario, "id"), "candidateId": field(candidate, "id") }));
            if str_field(candidate, "eligibility") == Some("true") && probability.is_some_and(|probability| probability <= starved_probability) {
                diagnostics.push(diagnostic(
                    "PROBABILITY_STARVED_OUTCOME",
                    "warning",
                    "design",
                    format!("{candidate_id} is eligible but at or below the configured starvation threshold in {scenario_id}"),
                    first_location(candidate),
                    details(),
                ));
            }
            if adapter_id == "event_option_ai_chance" && probability.is_some_and(|probability| probability > 0.0 && probability < 0.01) {
                diagnostics.push(diagnostic(
                    "EVENT_OPTION_D100_QUANTIZATION_RISK",
                    "warning",
                    "design",
                    format!("{candidate_id} is below one percent; verified event-option runtime selection has d100 granularity"),
                    first_location(candidate),
                    details(),
                ));
            }
            let trace = array_field(candidate, "trace");
            let final_trace = trace.last();
            if array_field(candidate, "unresolved").iter().any(|issue| str_field(issue, "code") == Some("VALUE_NON_FINITE")) {
                diagnostics.push(diagnostic(
                    "PROBABILITY_NON_FINITE_VALUE",
                    "error",
                    "validation",
                    format!("{candidate_id} produces a non-finite value in {scenario_id}; the result is withheld"),
                    first_location(candidate),
                    details(),
                ));
            }
            let final_after = final_trace.and_then(|step| field(step, "after")).and_then(|after| num_field(after, "value")).unwrap_or(0.0);
            if final_after < 0.0 {
                let value = final_trace.and_then(|step| field(step, "after")).and_then(|after| field(after, "value")).cloned().unwrap_or(Value::Null);
                diagnostics.push(diagnostic(
                    "PROBABILITY_NEGATIVE_VALUE_CLAMPED",
                    "warning",
                    "validation",
                    format!("{candidate_id} evaluates below zero in {scenario_id} and is clamped before selection"),
                    first_location(candidate),
                    Some(json!({ "scenarioId": field(scenario, "id"), "candidateId": field(candidate, "id"), "value": value })),
                ));
            }
            for step in trace {
                let before = field(step, "before").and_then(|before| num_field(before, "value")).unwrap_or(0.0).abs();
                let after = field(step, "after").and_then(|after| num_field(after, "value")).unwrap_or(0.0).abs();
                if before > 0.0 && after / before >= extreme_growth_ratio {
                    diagnostics.push(diagnostic(
                        "PROBABILITY_EXTREME_MODIFIER_GROWTH",
                        "warning",
                        "design",
                        format!("{candidate_id} exceeds the configured modifier-growth ratio in one step"),
                        step_location(step),
                        Some(json!({ "scenarioId": field(scenario, "id"), "candidateId": field(candidate, "id"), "before": num(before), "after": num(after) })),
                    ));
                }
            }
            if let Some(interval) = field(candidate, "conditionalProbabilityInterval") {
                let high = num_field(interval, "high");
                let low = num_field(interval, "low");
                if let (Some(high), Some(low)) = (high, low)
                    && high - low >= 0.5
                {
                    diagnostics.push(diagnostic(
                        "PROBABILITY_UNKNOWN_INPUT_DOMINATES_RESULT",
                        "warning",
                        "validation",
                        format!("Uncertain inputs span at least 50 percentage points for {candidate_id} in {scenario_id}"),
                        None,
                        Some(json!({ "scenarioId": field(scenario, "id"), "candidateId": field(candidate, "id"), "interval": interval })),
                    ));
                }
            }
            if let Some(cumulative) = num_field(candidate, "cumulativeChance")
                && cumulative < negligible_cumulative_chance
                && num_field(scenario, "horizonDays").unwrap_or(0.0) > 0.0
            {
                diagnostics.push(diagnostic(
                    "MTTH_HORIZON_CHANCE_NEGLIGIBLE",
                    "info",
                    "design",
                    format!("{candidate_id} is below the configured cumulative-chance threshold inside the requested horizon"),
                    None,
                    Some(json!({
                        "scenarioId": field(scenario, "id"),
                        "candidateId": field(candidate, "id"),
                        "horizonDays": field(scenario, "horizonDays"),
                        "cumulativeChance": field(candidate, "cumulativeChance"),
                    })),
                ));
            }
        }
        let eligible: Vec<&Value> = scenario_candidates.iter().filter(|candidate| str_field(candidate, "eligibility") == Some("true")).collect();
        if str_field(adapter, "selectionRule") == Some("proportional_categorical")
            && truthy_field(scenario, "poolComplete")
            && !eligible.is_empty()
            && eligible.iter().all(|candidate| match field(candidate, "rawValue") {
                Some(raw @ Value::Object(_)) => field(raw, "value").and_then(Value::as_f64) == Some(0.0),
                _ => false,
            })
        {
            diagnostics.push(diagnostic(
                "PROBABILITY_ALL_ELIGIBLE_VALUES_ZERO",
                "warning",
                "validation",
                format!("All eligible values are zero in {scenario_id}; adapter fallback behavior controls the result"),
                None,
                Some(json!({ "scenarioId": field(scenario, "id"), "adapterId": adapter_id })),
            ));
        }
    }

    for scenario in scenarios {
        let intervals = array_field(scenario, "timingIntervals");
        if intervals.iter().any(|interval| str_field(interval, "eligibility") == Some("unresolved")) {
            let unresolved: Vec<&Value> = intervals.iter().filter(|interval| str_field(interval, "eligibility") == Some("unresolved")).collect();
            diagnostics.push(diagnostic(
                "MTTH_SCHEDULE_INTERVAL_UNRESOLVED",
                "warning",
                "validation",
                format!("Scenario {} has a timing interval whose eligibility cannot be established", js_text(field(scenario, "id"))),
                None,
                Some(json!({ "scenarioId": field(scenario, "id"), "unresolvedIntervals": unresolved })),
            ));
        }
    }

    for candidate in surface_candidates {
        let candidate_id = js_text(field(candidate, "id"));
        let results: Vec<&Value> = scenarios
            .iter()
            .filter_map(|scenario| array_field(scenario, "candidates").iter().find(|result| same(field(result, "id"), field(candidate, "id"))))
            .collect();
        if !results.is_empty() && results.iter().all(|result| str_field(result, "eligibility") == Some("false")) {
            diagnostics.push(diagnostic(
                "PROBABILITY_OUTCOME_NEVER_ELIGIBLE",
                "warning",
                "design",
                format!("{candidate_id} is never eligible across the supplied scenarios"),
                first_location(candidate),
                Some(json!({ "candidateId": field(candidate, "id"), "scenarios": results.len() })),
            ));
        }
        let all_steps: Vec<&Value> = results.iter().flat_map(|result| array_field(result, "trace")).collect();
        let step_key = |step: &Value| format!("{}:{}", js_text(field(step, "operation")), js_text(field(step, "expression")));
        let mut modifier_keys: Vec<String> = Vec::new();
        for step in &all_steps {
            if str_field(step, "operation") == Some("eligibility") {
                continue;
            }
            let key = step_key(step);
            if !modifier_keys.contains(&key) {
                modifier_keys.push(key);
            }
        }
        for key in &modifier_keys {
            let applications: Vec<&&Value> = all_steps.iter().filter(|step| step_key(step) == *key).collect();
            if !applications.is_empty() && applications.iter().all(|step| str_field(step, "applied") == Some("false")) {
                diagnostics.push(diagnostic(
                    "PROBABILITY_MODIFIER_UNSATISFIED_IN_SCENARIOS",
                    "info",
                    "design",
                    format!("{candidate_id} modifier {key} is not active in any supplied scenario"),
                    applications.first().and_then(|step| step_location(step)),
                    Some(json!({ "candidateId": field(candidate, "id"), "modifier": key, "scenarios": results.len() })),
                ));
            }
        }
        // `new Map(entries).values()`: the first occurrence fixes the position, the last one the value.
        let mut term_index: HashMap<String, usize> = HashMap::new();
        let mut source_terms: Vec<&Value> = Vec::new();
        for step in all_steps.iter().copied().filter(|step| str_field(step, "operation") != Some("eligibility") && field(step, "conditionExpression").is_some())
        {
            let provenance = field(step, "provenance");
            let mut identity = Map::new();
            for (key, source) in [("path", provenance), ("astPath", provenance), ("location", provenance)] {
                if let Some(value) = source.and_then(|provenance| field(provenance, key)) {
                    identity.insert(key.to_string(), value.clone());
                }
            }
            for key in ["operation", "expression", "conditionExpression"] {
                if let Some(value) = field(step, key) {
                    identity.insert(key.to_string(), value.clone());
                }
            }
            let hash = hash_canonical(&Value::Object(identity));
            match term_index.get(&hash) {
                Some(&position) => source_terms[position] = step,
                None => {
                    term_index.insert(hash, source_terms.len());
                    source_terms.push(step);
                }
            }
        }
        let mut exact_modifier_groups = Groups::new();
        let mut condition_groups = Groups::new();
        for term in source_terms.iter().copied() {
            let operation = js_text(field(term, "operation"));
            let expression = js_text(field(term, "expression"));
            let condition = match field(term, "conditionExpression") {
                Some(Value::Null) | None => String::new(),
                other => js_text(other),
            };
            exact_modifier_groups.push(format!("{operation}\0{expression}\0{condition}"), term);
            condition_groups.push(format!("{operation}\0{condition}"), term);
        }
        for (signature, terms) in &exact_modifier_groups.entries {
            if terms.len() < 2 {
                continue;
            }
            diagnostics.push(diagnostic(
                "PROBABILITY_DUPLICATE_MODIFIER",
                "warning",
                "design",
                format!("{candidate_id} repeats the same modifier operation and condition"),
                terms.first().and_then(|term| step_location(term)),
                Some(json!({ "candidateId": field(candidate, "id"), "signature": signature, "occurrences": terms.len() })),
            ));
        }
        for (condition, terms) in &condition_groups.entries {
            let mut expressions: Vec<Value> = Vec::new();
            for term in terms {
                let expression = field(term, "expression").cloned().unwrap_or(Value::Null);
                if !expressions.iter().any(|seen| same(Some(seen), Some(&expression))) {
                    expressions.push(expression);
                }
            }
            if expressions.len() < 2 {
                continue;
            }
            diagnostics.push(diagnostic(
                "PROBABILITY_CONFLICTING_MODIFIER_CONDITION",
                "warning",
                "design",
                format!("{candidate_id} applies different modifier values under the same condition"),
                terms.first().and_then(|term| step_location(term)),
                Some(json!({ "candidateId": field(candidate, "id"), "condition": condition, "expressions": expressions })),
            ));
        }
    }

    let mut dominant_counts: Vec<(String, usize)> = Vec::new();
    for scenario in scenarios {
        let dominant = array_field(scenario, "candidates")
            .iter()
            .find(|candidate| conditional_probability(candidate).is_some_and(|probability| probability >= dominant_probability));
        if let Some(dominant) = dominant {
            let id = js_text(field(dominant, "id"));
            match dominant_counts.iter_mut().find(|(seen, _)| *seen == id) {
                Some((_, count)) => *count += 1,
                None => dominant_counts.push((id, 1)),
            }
        }
    }
    for (candidate_id, count) in &dominant_counts {
        if scenarios.len() >= 2 && (*count as f64) / (scenarios.len() as f64) >= dominant_scenario_prevalence {
            diagnostics.push(diagnostic(
                "PROBABILITY_OUTCOME_DOMINANT_ACROSS_SCENARIOS",
                "warning",
                "design",
                format!("{candidate_id} exceeds the configured dominance threshold in {count} of {} supplied scenarios", scenarios.len()),
                None,
                Some(json!({ "candidateId": candidate_id, "dominantScenarios": count, "suppliedScenarios": scenarios.len() })),
            ));
        }
    }

    let sweep_points: &[Value] = options.sweep.map(|sweep| array_field(sweep, "points")).unwrap_or(&[]);
    let mut ordered_sweep: Vec<&Value> = sweep_points.iter().collect();
    ordered_sweep.sort_by(|left, right| {
        locale_compare(str_field(left, "scenarioId").unwrap_or(""), str_field(right, "scenarioId").unwrap_or(""))
            .then_with(|| locale_compare(str_field(left, "path").unwrap_or(""), str_field(right, "path").unwrap_or("")))
            .then_with(|| {
                let difference = num_field(left, "value").unwrap_or(f64::NAN) - num_field(right, "value").unwrap_or(f64::NAN);
                difference.partial_cmp(&0.0).unwrap_or(Ordering::Equal)
            })
    });
    for index in 1..ordered_sweep.len() {
        let before = ordered_sweep[index - 1];
        let after = ordered_sweep[index];
        if !same(field(before, "scenarioId"), field(after, "scenarioId")) || !same(field(before, "path"), field(after, "path")) {
            continue;
        }
        for candidate in array_field(after, "candidates") {
            let previous = array_field(before, "candidates").iter().find(|item| same(field(item, "id"), field(candidate, "id")));
            let before_value = nullish_number(previous, "conditionalProbability", "rawValue");
            let after_value = nullish_number(Some(candidate), "conditionalProbability", "rawValue");
            if let (Some(before_value), Some(after_value)) = (before_value, after_value)
                && (after_value - before_value).abs() >= threshold_cliff_delta
            {
                diagnostics.push(diagnostic(
                    "PROBABILITY_SWEEP_THRESHOLD_CLIFF",
                    "warning",
                    "design",
                    format!("{} exceeds the configured change threshold between adjacent sweep points", js_text(field(candidate, "id"))),
                    None,
                    Some(json!({
                        "scenarioId": field(after, "scenarioId"),
                        "candidateId": field(candidate, "id"),
                        "path": field(after, "path"),
                        "between": [field(before, "value"), field(after, "value")],
                        "delta": num(after_value - before_value),
                    })),
                ));
            }
        }
    }

    for band in options.acceptance_bands.unwrap_or(&[]) {
        let band_id = js_text(field(band, "id"));
        let band_candidate = js_text(field(band, "candidateId"));
        let metric = str_field(band, "metric").unwrap_or("");
        let band_scenario = field(band, "scenarioId");
        let matching: Vec<&Value> = scenarios.iter().filter(|scenario| band_scenario.is_none() || same(band_scenario, field(scenario, "id"))).collect();
        if matching.is_empty() {
            diagnostics.push(diagnostic(
                "PROBABILITY_ACCEPTANCE_BAND_UNRESOLVED",
                "warning",
                "validation",
                format!("Acceptance band {band_id} names no supplied scenario"),
                None,
                Some(json!({ "band": band })),
            ));
        }
        let min = field(band, "min").and_then(js_num);
        let max = field(band, "max").and_then(js_num);
        for scenario in matching {
            let scenario_id = js_text(field(scenario, "id"));
            let candidate = array_field(scenario, "candidates").iter().find(|item| same(field(item, "id"), field(band, "candidateId")));
            let Some(value) = candidate_metric(candidate, metric) else {
                diagnostics.push(diagnostic(
                    "PROBABILITY_ACCEPTANCE_BAND_UNRESOLVED",
                    "warning",
                    "validation",
                    format!("Acceptance band {band_id} cannot be evaluated for {scenario_id}"),
                    None,
                    Some(json!({ "band": band, "scenarioId": field(scenario, "id") })),
                ));
                if min.is_some_and(|min| min > 0.0) {
                    diagnostics.push(diagnostic(
                        "PROBABILITY_INTENDED_OUTCOME_UNREACHABLE",
                        "warning",
                        "design",
                        format!("{band_candidate} cannot be shown to reach the intended minimum in {scenario_id}"),
                        None,
                        Some(json!({ "band": band, "scenarioId": field(scenario, "id") })),
                    ));
                }
                continue;
            };
            if inside_band(value, band) {
                continue;
            }
            diagnostics.push(diagnostic(
                "PROBABILITY_ACCEPTANCE_BAND_MISSED",
                "warning",
                "design",
                format!("{band_candidate} is outside acceptance band {band_id} in {scenario_id}"),
                candidate.and_then(first_location),
                Some(json!({ "band": band, "scenarioId": field(scenario, "id"), "value": num(value) })),
            ));
            if max.is_some_and(|max| value > max) && (metric == "conditional_probability" || metric == "cumulative_chance") {
                diagnostics.push(diagnostic(
                    "PROBABILITY_RARE_OUTCOME_UNEXPECTEDLY_COMMON",
                    "warning",
                    "design",
                    format!("{band_candidate} exceeds its declared maximum in {scenario_id}"),
                    None,
                    Some(json!({ "band": band, "scenarioId": field(scenario, "id"), "value": num(value) })),
                ));
            }
            if min.is_some_and(|min| value < min)
                && (candidate.is_some_and(|item| str_field(item, "eligibility") == Some("false")) || value <= starved_probability)
            {
                diagnostics.push(diagnostic(
                    "PROBABILITY_INTENDED_OUTCOME_UNREACHABLE",
                    "warning",
                    "design",
                    format!("{band_candidate} is effectively unreachable relative to acceptance band {band_id}"),
                    None,
                    Some(json!({ "band": band, "scenarioId": field(scenario, "id"), "value": num(value) })),
                ));
            }
        }
        if options.sweep.is_some() && (metric == "raw_value" || metric == "conditional_probability") {
            let mut values: Vec<f64> = Vec::new();
            for point in sweep_points {
                if band_scenario.is_some() && !same(field(point, "scenarioId"), band_scenario) {
                    continue;
                }
                let Some(candidate) = array_field(point, "candidates").iter().find(|item| same(field(item, "id"), field(band, "candidateId"))) else {
                    continue;
                };
                let key = if metric == "raw_value" { "rawValue" } else { "conditionalProbability" };
                if let Some(value) = field(candidate, key).and_then(js_num) {
                    values.push(value);
                }
            }
            if values.is_empty() || !values.iter().any(|value| inside_band(*value, band)) {
                diagnostics.push(diagnostic(
                    "PROBABILITY_SWEEP_TARGET_BAND_UNREACHED",
                    "warning",
                    "design",
                    format!("The tested sweep never reaches acceptance band {band_id}"),
                    None,
                    Some(json!({ "band": band, "testedValues": values.len() })),
                ));
            }
        }
    }

    for issue in options.unresolved.unwrap_or(&[]) {
        let code = str_field(issue, "code").unwrap_or("");
        if code != "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY" && code != "MONTE_CARLO_RARE_OUTCOME_UNRESOLVED" {
            continue;
        }
        diagnostics.push(diagnostic(code, "warning", "validation", js_text(field(issue, "message")), step_location(issue), field(issue, "details").cloned()));
    }
    diagnostics
}

// ---------------------------------------------------------------------------------------------
// The rest of the service helpers.

/// `gameVersionDiagnostics`: reports an installed game the adapters were not checked against (#70).
pub fn game_version_diagnostics(verification: &Value) -> Vec<Value> {
    if str_field(verification, "status") != Some("workspace_observed") {
        return Vec::new();
    }
    let observed = ["observedVersion", "observedRawVersion"]
        .iter()
        .find_map(|key| field(verification, key).filter(|value| !value.is_null()))
        .map(|value| js_text(Some(value)))
        .unwrap_or_else(|| "unknown".to_string());
    let mut details = Map::new();
    details.insert("adapterTarget".into(), field(verification, "adapterTarget").cloned().unwrap_or(Value::Null));
    for key in ["observedRawVersion", "observedChecksum"] {
        if let Some(value) = field(verification, key) {
            details.insert(key.into(), value.clone());
        }
    }
    vec![diagnostic(
        "PROBABILITY_GAME_BUILD_UNVERIFIED",
        "warning",
        "configuration",
        format!(
            "The installed game is {observed}, but the weighting rules were checked against {}. The documented rules are applied unchanged, so recheck results that depend on rules the new build may have changed.",
            js_text(field(verification, "adapterTarget"))
        ),
        None,
        Some(Value::Object(details)),
    )]
}

/// `deduplicateUnresolved`: the first of each unresolved fact with the same code, message, path,
/// candidate and provenance.
pub fn deduplicate_unresolved(values: Vec<Value>) -> Vec<Value> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut output = Vec::new();
    for value in values {
        let mut identity = Map::new();
        for key in ["code", "message", "path", "candidateId", "provenance"] {
            if let Some(member) = field(&value, key) {
                identity.insert(key.to_string(), member.clone());
            }
        }
        if seen.insert(hash_canonical(&Value::Object(identity))) {
            output.push(value);
        }
    }
    output
}

/// `resultStatus`.
pub fn result_status(unresolved: &[Value]) -> &'static str {
    if unresolved.is_empty() { "complete" } else { "partial" }
}

/// `resultWithoutResources`: `{ ...result, resources: [] }`.
pub fn result_without_resources(result: &Value) -> Value {
    let mut result = result.clone();
    if let Value::Object(object) = &mut result {
        object.insert("resources".into(), json!([]));
    }
    result
}

/// `visualOutputs`: the requested outputs that are not `json`.
pub fn visual_outputs(outputs: Option<&[String]>) -> Vec<String> {
    outputs.unwrap_or(&[]).iter().filter(|output| output.as_str() != "json").cloned().collect()
}

/// `customSurface`: the `SurfaceSummary` of a declared custom weighted pool (the manifest as the
/// request declared it).
pub fn custom_surface(manifest: &Value, source_revision: &str) -> Value {
    let source_hash = hash_canonical(manifest);
    let manifest_id = field(manifest, "id");
    let candidates: Vec<Value> = array_field(manifest, "candidates")
        .iter()
        .map(|candidate| {
            let id = field(candidate, "id").cloned().unwrap_or(Value::Null);
            json!({
                "id": id,
                "sourceKind": "custom_pool_candidate",
                "provenance": [{
                    "path": format!("manifest:{}", js_text(manifest_id)),
                    "rootKind": "fixture",
                    "loadOrder": 0,
                    "sourceHash": source_hash,
                    "symbol": id,
                }],
                "hasEligibility": field(candidate, "eligibleWhen").is_some(),
                "hasWeightBlock": true,
                "requiredInputs": [],
                "referencedProvenance": [],
                "analysisSupport": "exact",
            })
        })
        .collect();
    json!({
        "id": manifest_id,
        "adapter": serde_json::to_value(probability_adapter(AdapterId::CustomWeightedPool)).unwrap_or(Value::Null),
        "poolComplete": true,
        "sourceRevision": source_revision,
        "sourceHash": source_hash,
        "filesScanned": [],
        "candidateCount": candidates.len(),
        "candidates": candidates,
        "requiredInputs": [],
        "unsupported": [],
    })
}

/// `surfaceReport`: the surface as the inspection report states it.
pub fn surface_report(surface: &Value, verification: &Value) -> Value {
    let mut report = Map::new();
    for key in ["id", "adapter", "poolComplete", "sourceRevision", "sourceHash"] {
        if let Some(value) = field(surface, key) {
            report.insert(key.into(), value.clone());
        }
    }
    report.insert("gameVersionVerification".into(), verification.clone());
    for key in ["candidateCount", "candidates", "requiredInputs", "unsupported"] {
        if let Some(value) = field(surface, key) {
            report.insert(key.into(), value.clone());
        }
    }
    Value::Object(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface(adapter_id: &str, selection_rule: &str, pool_complete: bool, complete_required: bool, candidates: Value) -> Value {
        json!({
            "id": "s",
            "adapter": { "id": adapter_id, "selectionRule": selection_rule, "completePoolRequired": complete_required },
            "poolComplete": pool_complete,
            "candidates": candidates,
        })
    }

    fn codes(diagnostics: &[Value]) -> Vec<String> {
        diagnostics.iter().map(|item| item["code"].as_str().unwrap().to_string()).collect()
    }

    fn run(scenarios: &[Value], surface: &Value, options: &DiagnosticOptions) -> Vec<Value> {
        diagnostics_for(scenarios, surface, options)
    }

    fn candidate(id: &str, eligibility: &str, probability: Option<f64>) -> Value {
        let mut value = json!({ "id": id, "eligibility": eligibility, "trace": [], "provenance": [], "unresolved": [] });
        if let Some(probability) = probability {
            value["conditionalProbability"] = json!(probability);
        }
        value
    }

    fn scenario(id: &str, candidates: Vec<Value>) -> Value {
        json!({ "id": id, "poolComplete": true, "candidates": candidates, "unresolved": [] })
    }

    #[test]
    fn thresholds_merge_over_the_defaults() {
        let merged = resolved_thresholds(Some(&json!({ "dominantProbability": 0.5 })));
        assert_eq!(merged["dominantProbability"], json!(0.5));
        assert_eq!(merged["extremeGrowthRatio"], json!(1000));
        assert_eq!(merged["rareOutcomeMinimumObservations"], json!(20));
        assert_eq!(resolved_thresholds(None)["starvedProbability"], json!(0.01));
    }

    #[test]
    fn pool_fallback_and_dominance_codes() {
        let surface =
            surface("event_option_ai_chance", "proportional_categorical", false, true, json!([{ "id": "a", "hasEligibility": true, "provenance": [] }]));
        let scenarios = [scenario("one", vec![candidate("a", "true", Some(0.95)), candidate("b", "true", Some(0.005))])];
        let found = run(&scenarios, &surface, &DiagnosticOptions::default());
        assert_eq!(
            codes(&found),
            vec![
                "PROBABILITY_CANDIDATE_POOL_INCOMPLETE",
                "EVENT_OPTION_FALLBACK_NOT_PROVEN",
                "PROBABILITY_DOMINANT_OUTCOME",
                "PROBABILITY_STARVED_OUTCOME",
                "EVENT_OPTION_D100_QUANTIZATION_RISK",
            ]
        );
        assert_eq!(found[0]["details"], json!({ "adapterId": "event_option_ai_chance", "candidatesFound": 1 }));
        assert_eq!(found[2]["message"], "Scenario one has an outcome at or above the configured dominance threshold");
        assert_eq!(found[2]["details"], json!({ "scenarioId": "one", "maximum": 0.95 }));
        assert_eq!(found[3]["message"], "b is eligible but at or below the configured starvation threshold in one");
        assert_eq!(found[4]["message"], "b is below one percent; verified event-option runtime selection has d100 granularity");
    }

    #[test]
    fn a_location_travels_with_the_candidate() {
        let mut starved = candidate("a", "true", Some(0.0));
        starved["provenance"] = json!([{ "path": "p", "location": { "line": 3, "column": 4 } }]);
        let found =
            run(&[scenario("one", vec![starved])], &surface("direct_random", "independent_chance", true, false, json!([])), &DiagnosticOptions::default());
        assert_eq!(codes(&found), vec!["PROBABILITY_STARVED_OUTCOME"]);
        assert_eq!(found[0]["location"], json!({ "line": 3, "column": 4 }));
    }

    #[test]
    fn non_finite_negative_and_growth_steps() {
        let mut broken = candidate("a", "true", None);
        broken["unresolved"] = json!([{ "code": "VALUE_NON_FINITE", "message": "m" }]);
        broken["trace"] = json!([
            { "operation": "base", "expression": "1", "applied": "true", "before": { "value": 1 }, "after": { "value": 2000 } },
            { "operation": "add", "expression": "-5000", "applied": "true", "before": { "value": 0 }, "after": { "value": -3 } },
        ]);
        let found =
            run(&[scenario("one", vec![broken])], &surface("direct_random", "independent_chance", true, false, json!([])), &DiagnosticOptions::default());
        assert_eq!(codes(&found), vec!["PROBABILITY_NON_FINITE_VALUE", "PROBABILITY_NEGATIVE_VALUE_CLAMPED", "PROBABILITY_EXTREME_MODIFIER_GROWTH"]);
        assert_eq!(found[0]["severity"], "error");
        assert_eq!(found[1]["details"], json!({ "scenarioId": "one", "candidateId": "a", "value": -3 }));
        assert_eq!(found[2]["details"], json!({ "scenarioId": "one", "candidateId": "a", "before": 1, "after": 2000 }));
    }

    #[test]
    fn interval_and_horizon_codes() {
        let mut wide = candidate("a", "true", Some(0.5));
        wide["conditionalProbabilityInterval"] = json!({ "low": 0.1, "high": 0.7 });
        wide["cumulativeChance"] = json!(0.001);
        let mut one = scenario("one", vec![wide]);
        one["horizonDays"] = json!(365);
        let found = run(&[one], &surface("event_mean_time_to_happen", "time_to_happen", true, false, json!([])), &DiagnosticOptions::default());
        assert_eq!(codes(&found), vec!["PROBABILITY_UNKNOWN_INPUT_DOMINATES_RESULT", "MTTH_HORIZON_CHANCE_NEGLIGIBLE"]);
        assert_eq!(found[0]["message"], "Uncertain inputs span at least 50 percentage points for a in one");
        assert_eq!(found[1]["severity"], "info");
        assert_eq!(found[1]["details"], json!({ "scenarioId": "one", "candidateId": "a", "horizonDays": 365, "cumulativeChance": 0.001 }));
    }

    #[test]
    fn all_eligible_zero_and_unresolved_timing() {
        let mut zero = candidate("a", "true", Some(0.0));
        zero["rawValue"] = json!({ "value": 0 });
        let mut one = scenario("one", vec![zero]);
        one["timingIntervals"] = json!([{ "startDay": 0, "endDay": 5, "eligibility": "unresolved" }, { "startDay": 5, "endDay": 6, "eligibility": "true" }]);
        let found = run(&[one], &surface("event_option_ai_chance", "proportional_categorical", true, true, json!([])), &DiagnosticOptions::default());
        assert_eq!(codes(&found), vec!["PROBABILITY_STARVED_OUTCOME", "PROBABILITY_ALL_ELIGIBLE_VALUES_ZERO", "MTTH_SCHEDULE_INTERVAL_UNRESOLVED"]);
        assert_eq!(found[2]["details"]["unresolvedIntervals"], json!([{ "startDay": 0, "endDay": 5, "eligibility": "unresolved" }]));
    }

    #[test]
    fn never_eligible_and_inactive_modifiers() {
        let mut never = candidate("a", "false", None);
        never["trace"] = json!([{ "operation": "factor", "expression": "2", "applied": "false" }]);
        let surface = surface("direct_random", "independent_chance", true, false, json!([{ "id": "a", "hasEligibility": false, "provenance": [] }]));
        let found = run(&[scenario("one", vec![never.clone()]), scenario("two", vec![never])], &surface, &DiagnosticOptions::default());
        assert_eq!(codes(&found), vec!["PROBABILITY_OUTCOME_NEVER_ELIGIBLE", "PROBABILITY_MODIFIER_UNSATISFIED_IN_SCENARIOS"]);
        assert_eq!(found[0]["details"], json!({ "candidateId": "a", "scenarios": 2 }));
        assert_eq!(found[1]["message"], "a modifier factor:2 is not active in any supplied scenario");
        assert_eq!(found[1]["details"], json!({ "candidateId": "a", "modifier": "factor:2", "scenarios": 2 }));
    }

    #[test]
    fn duplicate_and_conflicting_modifiers() {
        let step = |expression: &str, condition: &str, line: u64| {
            json!({
                "operation": "factor", "expression": expression, "applied": "true", "conditionExpression": condition,
                "provenance": { "path": "p", "location": { "line": line } },
            })
        };
        let mut result = candidate("a", "true", None);
        result["trace"] = json!([step("2", "c", 1), step("2", "c", 2), step("3", "c", 3), step("2", "c", 1)]);
        let surface = surface("direct_random", "independent_chance", true, false, json!([{ "id": "a", "hasEligibility": false, "provenance": [] }]));
        let found = run(&[scenario("one", vec![result])], &surface, &DiagnosticOptions::default());
        assert_eq!(codes(&found), vec!["PROBABILITY_DUPLICATE_MODIFIER", "PROBABILITY_CONFLICTING_MODIFIER_CONDITION"]);
        // Steps one and four share their source identity, so three distinct terms remain.
        assert_eq!(found[0]["details"], json!({ "candidateId": "a", "signature": "factor\u{0}2\u{0}c", "occurrences": 2 }));
        assert_eq!(found[0]["location"], json!({ "line": 1 }));
        assert_eq!(found[1]["details"], json!({ "candidateId": "a", "condition": "factor\u{0}c", "expressions": ["2", "3"] }));
    }

    #[test]
    fn dominance_across_scenarios() {
        let scenarios = [
            scenario("one", vec![candidate("a", "true", Some(0.95))]),
            scenario("two", vec![candidate("a", "true", Some(0.92))]),
            scenario("three", vec![candidate("a", "true", Some(0.1))]),
        ];
        let found = run(&scenarios, &surface("direct_random", "independent_chance", true, false, json!([])), &DiagnosticOptions::default());
        assert!(!codes(&found).contains(&"PROBABILITY_OUTCOME_DOMINANT_ACROSS_SCENARIOS".to_string()));
        let found = run(&scenarios[..2], &surface("direct_random", "independent_chance", true, false, json!([])), &DiagnosticOptions::default());
        let last = found.last().unwrap();
        assert_eq!(last["code"], "PROBABILITY_OUTCOME_DOMINANT_ACROSS_SCENARIOS");
        assert_eq!(last["message"], "a exceeds the configured dominance threshold in 2 of 2 supplied scenarios");
        assert_eq!(last["details"], json!({ "candidateId": "a", "dominantScenarios": 2, "suppliedScenarios": 2 }));
    }

    #[test]
    fn sweep_cliffs_use_adjacent_ordered_points() {
        let point = |scenario: &str, value: f64, probability: f64| json!({ "scenarioId": scenario, "path": "x", "value": value, "candidates": [{ "id": "a", "conditionalProbability": probability }] });
        let sweep = json!({ "points": [point("one", 10.0, 0.9), point("one", 0.0, 0.1), point("one", 5.0, 0.4)] });
        let options = DiagnosticOptions { sweep: Some(&sweep), ..DiagnosticOptions::default() };
        let found = run(&[], &surface("direct_random", "independent_chance", true, false, json!([])), &options);
        assert_eq!(codes(&found), vec!["PROBABILITY_SWEEP_THRESHOLD_CLIFF"]);
        assert_eq!(found[0]["message"], "a exceeds the configured change threshold between adjacent sweep points");
        assert_eq!(found[0]["details"]["between"], json!([5.0, 10.0]));
        assert_eq!(found[0]["details"]["delta"], json!(0.5));
    }

    #[test]
    fn acceptance_bands() {
        let surface = surface("direct_random", "independent_chance", true, false, json!([]));
        let scenarios = [scenario("one", vec![candidate("a", "true", Some(0.7)), candidate("b", "false", Some(0.0))])];
        let bands = [
            json!({ "id": "high", "candidateId": "a", "metric": "conditional_probability", "max": 0.5 }),
            json!({ "id": "low", "candidateId": "b", "metric": "conditional_probability", "min": 0.2 }),
            json!({ "id": "gone", "scenarioId": "nope", "candidateId": "a", "metric": "conditional_probability" }),
            json!({ "id": "absent", "candidateId": "zzz", "metric": "raw_value", "min": 0.1 }),
        ];
        let found = run(&scenarios, &surface, &DiagnosticOptions { acceptance_bands: Some(&bands), ..DiagnosticOptions::default() });
        assert_eq!(
            codes(&found),
            vec![
                "PROBABILITY_ACCEPTANCE_BAND_MISSED",
                "PROBABILITY_RARE_OUTCOME_UNEXPECTEDLY_COMMON",
                "PROBABILITY_ACCEPTANCE_BAND_MISSED",
                "PROBABILITY_INTENDED_OUTCOME_UNREACHABLE",
                "PROBABILITY_ACCEPTANCE_BAND_UNRESOLVED",
                "PROBABILITY_ACCEPTANCE_BAND_UNRESOLVED",
                "PROBABILITY_INTENDED_OUTCOME_UNREACHABLE",
            ]
        );
        assert_eq!(found[0]["message"], "a is outside acceptance band high in one");
        assert_eq!(found[0]["details"], json!({ "band": bands[0], "scenarioId": "one", "value": 0.7 }));
        assert_eq!(found[3]["message"], "b is effectively unreachable relative to acceptance band low");
        assert_eq!(found[4]["message"], "Acceptance band gone names no supplied scenario");
        assert_eq!(found[5]["message"], "Acceptance band absent cannot be evaluated for one");
        assert_eq!(found[6]["message"], "zzz cannot be shown to reach the intended minimum in one");
    }

    #[test]
    fn sweep_target_band_unreached() {
        let sweep = json!({ "points": [{ "scenarioId": "one", "path": "x", "value": 1, "candidates": [{ "id": "a", "rawValue": 1 }] }] });
        let bands = [json!({ "id": "target", "candidateId": "a", "metric": "raw_value", "min": 5 })];
        let options = DiagnosticOptions { sweep: Some(&sweep), acceptance_bands: Some(&bands), ..DiagnosticOptions::default() };
        let mut observed = candidate("a", "true", None);
        observed["rawValue"] = json!({ "value": 1 });
        let found = run(&[scenario("one", vec![observed])], &surface("direct_random", "independent_chance", true, false, json!([])), &options);
        assert_eq!(codes(&found), vec!["PROBABILITY_ACCEPTANCE_BAND_MISSED", "PROBABILITY_SWEEP_TARGET_BAND_UNREACHED"]);
        assert_eq!(found[1]["details"], json!({ "band": bands[0], "testedValues": 1 }));
        assert_eq!(found[1]["message"], "The tested sweep never reaches acceptance band target");
    }

    #[test]
    fn requested_metrics_that_no_candidate_carries() {
        let requested = ["conditional_probability".to_string(), "cumulative_chance".to_string(), "raw_value".to_string()];
        let options = DiagnosticOptions { requested_metrics: Some(&requested), ..DiagnosticOptions::default() };
        let score = surface("decision_ai_will_do", "score_only", true, false, json!([]));
        let found = run(&[scenario("one", vec![candidate("a", "unresolved", None)])], &score, &options);
        assert_eq!(found.len(), 3);
        assert_eq!(
            found[0]["message"],
            "conditional_probability was requested but not computed: decision_ai_will_do is score-only, so its weights are not normalized into probabilities"
        );
        assert_eq!(found[1]["message"], "cumulative_chance was requested but not computed: decision_ai_will_do has no timing model");
        assert_eq!(
            found[2]["message"],
            "raw_value was requested but not computed: a condition or value in the source needs a scenario fact that was not declared (see missingInputs)"
        );
        assert_eq!(found[2]["details"], json!({ "metric": "raw_value", "adapterId": "decision_ai_will_do" }));
        let timed = surface("event_mean_time_to_happen", "time_to_happen", true, false, json!([]));
        let found = run(&[scenario("one", vec![candidate("a", "true", None)])], &timed, &options);
        assert_eq!(
            found[0]["message"],
            "conditional_probability was requested but not computed: a mean time to happen is a timing model with no categorical probability; use cumulative_chance with horizonDays"
        );
        assert_eq!(
            found[1]["message"],
            "cumulative_chance was requested but not computed: cumulative_chance needs horizonDays, the number of days to accumulate over"
        );
        assert_eq!(found[2]["message"], "raw_value was requested but not computed: the adapter did not produce this metric for the evaluated candidates");
        let met = run(
            &[scenario("one", vec![candidate("a", "true", Some(0.5))])],
            &timed,
            &DiagnosticOptions { requested_metrics: Some(&requested[..1]), ..DiagnosticOptions::default() },
        );
        assert!(met.is_empty());
    }

    #[test]
    fn unresolved_issues_that_become_diagnostics() {
        let issues = [
            json!({ "code": "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY", "message": "m", "provenance": { "path": "p", "location": { "line": 1 } }, "details": { "k": 1 } }),
            json!({ "code": "OTHER", "message": "x" }),
            json!({ "code": "MONTE_CARLO_RARE_OUTCOME_UNRESOLVED", "message": "r" }),
        ];
        let found = run(
            &[],
            &surface("direct_random", "independent_chance", true, false, json!([])),
            &DiagnosticOptions { unresolved: Some(&issues), ..DiagnosticOptions::default() },
        );
        assert_eq!(codes(&found), vec!["CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY", "MONTE_CARLO_RARE_OUTCOME_UNRESOLVED"]);
        assert_eq!(found[0]["location"], json!({ "line": 1 }));
        assert_eq!(found[0]["details"], json!({ "k": 1 }));
        assert!(found[1].get("location").is_none() && found[1].get("details").is_none());
    }

    #[test]
    fn game_version_diagnostic_only_for_an_observed_build() {
        assert!(game_version_diagnostics(&json!({ "status": "workspace_verified", "adapterTarget": VERIFIED_GAME_VERSION })).is_empty());
        let found = game_version_diagnostics(
            &json!({ "status": "workspace_observed", "adapterTarget": VERIFIED_GAME_VERSION, "observedRawVersion": "1.20.0.0", "observedChecksum": "ffff" }),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["code"], "PROBABILITY_GAME_BUILD_UNVERIFIED");
        assert!(
            found[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("The installed game is 1.20.0.0, but the weighting rules were checked against Operation Postern 1.19.5.0 (c184).")
        );
        assert_eq!(found[0]["details"], json!({ "adapterTarget": VERIFIED_GAME_VERSION, "observedRawVersion": "1.20.0.0", "observedChecksum": "ffff" }));
        let unknown = game_version_diagnostics(&json!({ "status": "workspace_observed", "adapterTarget": VERIFIED_GAME_VERSION }));
        assert!(unknown[0]["message"].as_str().unwrap().starts_with("The installed game is unknown, but"));
        assert_eq!(unknown[0]["details"], json!({ "adapterTarget": VERIFIED_GAME_VERSION }));
    }

    #[test]
    fn candidate_metric_filter_keeps_only_requested_groups() {
        let candidate =
            json!({ "id": "a", "rawValue": { "value": 1 }, "conditionalProbability": 0.5, "effectiveMtthDays": 3, "cumulativeChance": 0.2, "trace": [] });
        assert_eq!(filter_candidate_metrics(&candidate, &BTreeSet::new()), candidate);
        let only_raw: BTreeSet<String> = ["raw_value".to_string()].into_iter().collect();
        assert_eq!(filter_candidate_metrics(&candidate, &only_raw), json!({ "id": "a", "rawValue": { "value": 1 }, "trace": [] }));
        let two: BTreeSet<String> = ["cumulative_chance".to_string(), "conditional_probability".to_string()].into_iter().collect();
        assert_eq!(filter_candidate_metrics(&candidate, &two), json!({ "id": "a", "conditionalProbability": 0.5, "cumulativeChance": 0.2, "trace": [] }));
    }

    #[test]
    fn small_helpers() {
        let first = json!({ "code": "A", "message": "m", "provenance": { "path": "p" } });
        let second = json!({ "code": "A", "message": "m", "provenance": { "path": "p" }, "details": { "x": 1 } });
        let third = json!({ "code": "A", "message": "m", "path": "q" });
        assert_eq!(deduplicate_unresolved(vec![first.clone(), second, third.clone()]), vec![first, third]);
        assert_eq!(result_status(&[]), "complete");
        assert_eq!(result_status(&[json!({})]), "partial");
        assert_eq!(result_without_resources(&json!({ "a": 1, "resources": [1] })), json!({ "a": 1, "resources": [] }));
        let outputs = ["json".to_string(), "svg".to_string(), "html".to_string()];
        assert_eq!(visual_outputs(Some(&outputs)), vec!["svg".to_string(), "html".to_string()]);
        assert!(visual_outputs(None).is_empty());
    }

    #[test]
    fn custom_surface_and_report() {
        let manifest = json!({ "id": "pool", "candidates": [{ "id": "x", "weight": 1, "eligibleWhen": "a" }, { "id": "y", "weight": 2 }] });
        let surface = custom_surface(&manifest, "rev");
        assert_eq!(surface["id"], "pool");
        assert_eq!(surface["adapter"]["id"], "custom_weighted_pool");
        assert_eq!(surface["poolComplete"], true);
        assert_eq!(surface["sourceRevision"], "rev");
        assert_eq!(surface["sourceHash"], hash_canonical(&manifest));
        assert_eq!(surface["candidateCount"], 2);
        assert_eq!(surface["candidates"][0]["hasEligibility"], true);
        assert_eq!(surface["candidates"][1]["hasEligibility"], false);
        assert_eq!(surface["candidates"][1]["hasWeightBlock"], true);
        assert_eq!(surface["candidates"][1]["analysisSupport"], "exact");
        assert_eq!(surface["candidates"][1]["sourceKind"], "custom_pool_candidate");
        assert_eq!(
            surface["candidates"][1]["provenance"],
            json!([{ "path": "manifest:pool", "rootKind": "fixture", "loadOrder": 0, "sourceHash": hash_canonical(&manifest), "symbol": "y" }])
        );
        let verification = json!({ "status": "adapter_target_only", "adapterTarget": VERIFIED_GAME_VERSION });
        let report = surface_report(&surface, &verification);
        assert_eq!(report["gameVersionVerification"], verification);
        assert_eq!(report["candidateCount"], 2);
        assert!(report.get("filesScanned").is_none());
    }
}
