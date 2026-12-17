//! Request defaults and the `OperationResult` of both tools (`tool.probability_inspect` and
//! `tool.probability_analyze`). Ported from `probability/operations.ts`, the request schemas of
//! `schemas/probability-requests.ts` and `schemas/probability.ts`, and the probability rule of
//! `schemas/lenient-arguments.ts`.
//!
//! ```text
//! pub fn run_tool(kind: &str /* "inspect" | "analyze" */, request: &Value) -> OpResponse
//! ```
//!
//! The request is the tool request of `hoi4_core::tool` (`arguments` and `workspace`, with the
//! framing fields `id`, `op` and `payload` ignored). The arguments are normalized the way the
//! TypeScript server did before its schema check, then checked against a port of the zod schemas
//! (defaults applied, the same refusals with the same messages as `INVALID_ARGUMENTS`), then run
//! through the flow of `operations.ts` on the [`Analyzer`].
//!
//! The requests the [`Analyzer`] receives are the camelCase JSON of the TypeScript request
//! interfaces of `service.ts` with every default applied:
//!
//! * `evaluate` and `compare`, `sweep`, `simulate`, `sequence`, `render`: `{ workspaceId, ...the
//!   normalized request }`, `workspaceId` being the resolved workspace id.
//! * `inspect`: `{ workspaceId, refresh?, adapter?, source?, candidatePool, customPoolManifest? }`,
//!   the arguments of `ProbabilityAnalyzer.inspect` in one object (`candidatePool` is always an
//!   array, empty when none was given).

use std::cmp::Ordering;
use std::collections::HashSet;

use hoi4_core::ops::OpResponse;
use hoi4_core::tool::ToolRequest;
use serde_json::{Map, Value, json};

use super::diagnostics::game_version_diagnostics;
use super::service::Analyzer;
use super::{ToolCtx, ToolError, ToolResult, empty_service_result, set_inline_files_scanned};
use crate::sequence::js_number_text;

const INLINE_RANKING_SCENARIOS: usize = 4;
const INLINE_RANKING_CANDIDATES: usize = 12;
const INLINE_MISSING_INPUTS: usize = 16;
const INLINE_COMPARISON_CHANGES: usize = 12;

// ---------------------------------------------------------------------------------------------
// Small JavaScript helpers.

/// `Math.round`: ties go toward positive infinity.
fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// A number as JSON text would show it: whole numbers without a fraction, `null` when not finite.
fn number_value(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        return Value::from(if value == 0.0 { 0_i64 } else { value as i64 });
    }
    serde_json::Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
}

/// `rounded` of `operations.ts`: `Math.round(value * 10 ** digits) / 10 ** digits`, `null` for a
/// missing or non-finite value.
fn rounded(value: Option<f64>, digits: i32) -> Value {
    match value {
        Some(value) if value.is_finite() => {
            let scale = 10f64.powi(digits);
            number_value(js_round(value * scale) / scale)
        }
        _ => Value::Null,
    }
}

/// `compareIds`: JavaScript string order (UTF-16 code units).
fn compare_ids(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// The order a JavaScript sort comparator result stands for: `NaN` and zero are equal.
fn diff_order(difference: f64) -> Ordering {
    if difference < 0.0 {
        Ordering::Less
    } else if difference > 0.0 {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `String.prototype.slice(0, limit)`.
fn js_slice(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit {
        return text.to_string();
    }
    String::from_utf16_lossy(&units[..limit])
}

/// The member of an object when present and not `null` (a missing optional property).
fn member<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|entry| !entry.is_null())
}

fn member_text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    member(value, key).and_then(Value::as_str)
}

fn member_number(value: &Value, key: &str) -> Option<f64> {
    member(value, key).and_then(Value::as_f64)
}

fn members<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

// ---------------------------------------------------------------------------------------------
// Result shaping (`operations.ts`).

/// The answer itself, inline: the strongest candidates of the first scenarios.
fn inline_ranking(result: &Value) -> Vec<Value> {
    members(result, "scenarios")
        .iter()
        .take(INLINE_RANKING_SCENARIOS)
        .map(|scenario| {
            let mut ranked: Vec<&Value> = members(scenario, "candidates").iter().collect();
            ranked.sort_by(|left, right| {
                let probability =
                    diff_order(member_number(right, "conditionalProbability").unwrap_or(-1.0) - member_number(left, "conditionalProbability").unwrap_or(-1.0));
                if probability != Ordering::Equal {
                    return probability;
                }
                let weight = |candidate: &Value| candidate.get("rawValue").and_then(|raw| member_number(raw, "value")).unwrap_or(f64::NEG_INFINITY);
                let by_weight = diff_order(weight(*right) - weight(*left));
                if by_weight != Ordering::Equal {
                    return by_weight;
                }
                compare_ids(member_text(left, "id").unwrap_or(""), member_text(right, "id").unwrap_or(""))
            });
            let candidates: Vec<Value> = ranked
                .iter()
                .take(INLINE_RANKING_CANDIDATES)
                .map(|candidate| {
                    let raw_value = candidate.get("rawValue").filter(|raw| !raw.is_null());
                    let mut entry = Map::new();
                    entry.insert("id".into(), candidate.get("id").cloned().unwrap_or(Value::Null));
                    if let Some(eligibility) = candidate.get("eligibility") {
                        entry.insert("eligible".into(), eligibility.clone());
                    }
                    entry.insert("weight".into(), rounded(raw_value.and_then(|raw| member_number(raw, "value")), 6));
                    if raw_value.is_none() {
                        if let Some(interval) = member(candidate, "rawInterval") {
                            entry.insert("weightRange".into(), json!([rounded(member_number(interval, "min"), 6), rounded(member_number(interval, "max"), 6)]));
                        }
                    }
                    entry.insert("probability".into(), rounded(member_number(candidate, "conditionalProbability"), 6));
                    if let Some(days) = member(candidate, "effectiveMtthDays") {
                        entry.insert("mtthDays".into(), rounded(days.as_f64(), 2));
                    }
                    Value::Object(entry)
                })
                .collect();
            let mut ranking = Map::new();
            ranking.insert("scenarioId".into(), scenario.get("id").cloned().unwrap_or(Value::Null));
            if let Some(complete) = scenario.get("poolComplete") {
                ranking.insert("poolComplete".into(), complete.clone());
            }
            ranking.insert("candidates".into(), Value::Array(candidates));
            if ranked.len() > INLINE_RANKING_CANDIDATES {
                ranking.insert("omittedCandidates".into(), Value::from(ranked.len() - INLINE_RANKING_CANDIDATES));
            }
            Value::Object(ranking)
        })
        .collect()
}

/// Facts the scenarios did not declare but a condition or value needs.
fn missing_inputs(result: &Value) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut inputs: Vec<String> = Vec::new();
    for item in members(result, "unresolved") {
        let scenario_input = item.get("details").and_then(|details| details.get("scenarioInput")).and_then(Value::as_str);
        let found = if let Some(input) = scenario_input {
            Some(input.to_string())
        } else if member_text(item, "code") == Some("VALUE_UNRESOLVED") {
            match member_text(item, "path") {
                Some(path) if !(path.starts_with('@') || path.starts_with("constant:")) => Some(path.to_string()),
                _ => None,
            }
        } else {
            None
        };
        if let Some(input) = found {
            if seen.insert(input.clone()) {
                inputs.push(input);
            }
        }
    }
    inputs.sort_by(|left, right| compare_ids(left, right));
    inputs.truncate(INLINE_MISSING_INPUTS);
    inputs
}

fn inline_comparison(result: &Value) -> Vec<Value> {
    let Some(comparison) = member(result, "comparison") else { return Vec::new() };
    let mut changes: Vec<&Value> = members(comparison, "scenarioChanges").iter().collect();
    changes.sort_by(|left, right| {
        let probability =
            diff_order(member_number(right, "probabilityDelta").unwrap_or(0.0).abs() - member_number(left, "probabilityDelta").unwrap_or(0.0).abs());
        if probability != Ordering::Equal {
            return probability;
        }
        let weight = diff_order(member_number(right, "rawDelta").unwrap_or(0.0).abs() - member_number(left, "rawDelta").unwrap_or(0.0).abs());
        if weight != Ordering::Equal {
            return weight;
        }
        compare_ids(member_text(left, "candidateId").unwrap_or(""), member_text(right, "candidateId").unwrap_or(""))
    });
    changes
        .into_iter()
        .take(INLINE_COMPARISON_CHANGES)
        .map(|change| {
            let mut entry = Map::new();
            entry.insert("scenarioId".into(), change.get("scenarioId").cloned().unwrap_or(Value::Null));
            entry.insert("candidateId".into(), change.get("candidateId").cloned().unwrap_or(Value::Null));
            if let Some(delta) = member(change, "rawDelta") {
                entry.insert("weightDelta".into(), rounded(delta.as_f64(), 6));
            }
            if let Some(delta) = member(change, "probabilityDelta") {
                entry.insert("probabilityDelta".into(), rounded(delta.as_f64(), 6));
            }
            if let Some(eligibility) = member(change, "eligibilityChange") {
                let before = eligibility.get("before").and_then(Value::as_str).unwrap_or("undefined");
                let after = eligibility.get("after").and_then(Value::as_str).unwrap_or("undefined");
                entry.insert("eligibility".into(), Value::from(format!("{before}->{after}")));
            }
            Value::Object(entry)
        })
        .collect()
}

/// `probabilityAnalysisData`: the inline summary of an analysis result.
pub fn probability_analysis_data(result: &Value) -> Value {
    let scenarios = members(result, "scenarios");
    let count_candidates = |state: Option<&str>| -> usize {
        scenarios
            .iter()
            .map(|scenario| match state {
                None => members(scenario, "candidates").len(),
                Some(state) => {
                    members(scenario, "candidates").iter().filter(|candidate| candidate.get("eligibility").and_then(Value::as_str) == Some(state)).count()
                }
            })
            .sum()
    };
    let metadata = result.get("metadata").unwrap_or(&Value::Null);
    let mut data = Map::new();
    let copy = |data: &mut Map<String, Value>, key: &str, value: Option<&Value>| {
        if let Some(value) = value.filter(|value| !value.is_null()) {
            data.insert(key.to_string(), value.clone());
        }
    };
    copy(&mut data, "operation", result.get("operation"));
    copy(&mut data, "analysisId", result.get("analysisId"));
    copy(&mut data, "analysisStatus", result.get("status"));
    copy(&mut data, "adapterId", result.get("adapter").and_then(|adapter| adapter.get("id")));
    // Whether the installed build is the one the weighting rules were checked against; an
    // unverified build also gets the PROBABILITY_GAME_BUILD_UNVERIFIED warning.
    copy(&mut data, "gameBuild", metadata.get("gameVersionVerification").and_then(|verification| verification.get("status")));
    copy(&mut data, "sourceRevision", metadata.get("sourceRevision"));
    copy(&mut data, "sourceHash", metadata.get("sourceHash"));
    copy(&mut data, "scenarioHash", metadata.get("scenarioHash"));
    copy(&mut data, "cacheKey", metadata.get("cacheKey"));
    data.insert("scenarios".into(), Value::from(scenarios.len()));
    data.insert("candidates".into(), Value::from(count_candidates(None)));
    data.insert("eligibleCandidates".into(), Value::from(count_candidates(Some("true"))));
    data.insert("excludedCandidates".into(), Value::from(count_candidates(Some("false"))));
    data.insert("unresolvedCandidates".into(), Value::from(count_candidates(Some("unresolved"))));
    if scenarios.iter().any(|scenario| !members(scenario, "scopePools").is_empty()) {
        let pools: usize = scenarios.iter().map(|scenario| members(scenario, "scopePools").len()).sum();
        let pool_candidates: usize =
            scenarios.iter().map(|scenario| members(scenario, "scopePools").iter().map(|pool| members(pool, "candidates").len()).sum::<usize>()).sum();
        data.insert("scopePools".into(), Value::from(pools));
        data.insert("scopePoolCandidates".into(), Value::from(pool_candidates));
    }
    data.insert("unresolved".into(), Value::from(members(result, "unresolved").len()));
    data.insert("diagnostics".into(), Value::from(members(result, "diagnostics").len()));
    if let Some(sweep) = member(result, "sweep") {
        data.insert("sweepPoints".into(), Value::from(members(sweep, "points").len()));
    }
    copy(&mut data, "samples", metadata.get("samples"));
    if let Some(sequence) = member(result, "sequence") {
        copy(&mut data, "sequenceMethod", sequence.get("method"));
    }
    if let Some(comparison) = member(result, "comparison") {
        data.insert("comparisonChanges".into(), Value::from(members(comparison, "scenarioChanges").len()));
    }
    data.insert(
        "visualResources".into(),
        Value::from(
            members(result, "resources").iter().filter(|resource| member_text(resource, "mimeType").is_some_and(|mime| mime.starts_with("image/"))).count(),
        ),
    );
    data.insert("ranking".into(), Value::Array(inline_ranking(result)));
    data.insert("missingInputs".into(), Value::Array(missing_inputs(result).into_iter().map(Value::from).collect()));
    if member(result, "comparison").is_some() {
        data.insert("changes".into(), Value::Array(inline_comparison(result)));
    }
    Value::Object(data)
}

/// `probabilityAnalysisServiceResult`: the `OperationResult` of an analysis result.
pub fn probability_analysis_service_result(workspace_id: &str, result: &Value) -> Map<String, Value> {
    let mut output = empty_service_result(workspace_id, probability_analysis_data(result));
    let status = member_text(result, "status").unwrap_or("");
    let diagnostics = members(result, "diagnostics");
    let code = if status == "complete" {
        "PROBABILITY_ANALYZED"
    } else if status == "stale" {
        if diagnostics.iter().any(|diagnostic| member_text(diagnostic, "code") == Some("PROBABILITY_SCENARIO_STALE")) {
            "PROBABILITY_SCENARIO_STALE"
        } else {
            "PROBABILITY_ANALYSIS_STALE"
        }
    } else {
        "PROBABILITY_ANALYZED_PARTIAL"
    };
    output.insert("code".into(), Value::from(code));
    output.insert("artifacts".into(), Value::Array(members(result, "resources").to_vec()));
    output.insert("diagnostics".into(), Value::Array(diagnostics.to_vec()));
    output.insert(
        "validation".into(),
        json!({
            "passed": status != "blocked" && status != "cancelled",
            "checks": [{
                "id": "uncertainty-visible",
                "passed": true,
                "message": format!("{} unresolved or bounded analysis item(s) are explicit", members(result, "unresolved").len()),
            }],
        }),
    );
    output
}

// ---------------------------------------------------------------------------------------------
// The flows (`inspectProbabilities`, `analyzeProbabilities`).

fn default_scenario_set() -> Value {
    json!({
        "schemaVersion": "1.0",
        "id": "source-defaults",
        "description": "One scenario with no declared facts; conditions that need facts stay unresolved.",
        "scenarios": [{ "id": "no-facts", "state": {} }],
    })
}

/// The arguments of `ProbabilityAnalyzer.inspect` as one request object.
fn inspect_request(
    workspace_id: &str,
    refresh: Option<&Value>,
    adapter: Option<&str>,
    source: Option<&Value>,
    candidate_pool: &[String],
    manifest: Option<&Value>,
) -> Value {
    let mut request = Map::new();
    request.insert("workspaceId".into(), Value::from(workspace_id));
    if let Some(refresh) = refresh {
        request.insert("refresh".into(), refresh.clone());
    }
    if let Some(adapter) = adapter {
        request.insert("adapter".into(), Value::from(adapter));
    }
    if let Some(source) = source {
        request.insert("source".into(), source.clone());
    }
    request.insert("candidatePool".into(), Value::Array(candidate_pool.iter().cloned().map(Value::from).collect()));
    if let Some(manifest) = manifest {
        request.insert("customPoolManifest".into(), manifest.clone());
    }
    Value::Object(request)
}

/// Discover the weighted surface and, unless evaluate is false, evaluate it in the same call.
fn inspect_probabilities(ctx: &ToolCtx, input: &Map<String, Value>) -> ToolResult<Map<String, Value>> {
    let analyzer = Analyzer::new(ctx);
    let workspace_id = ctx.workspace_id();
    let requested_adapter = input.get("adapter").and_then(Value::as_str);
    let mut source: Option<Value> = input.get("source").cloned();
    let candidate_pool: Vec<String> = input
        .get("candidatePool")
        .and_then(Value::as_array)
        .map(|pool| pool.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let manifest: Option<Value> = input.get("customPoolManifest").cloned();
    // A pool alone names what to inspect: its first ID finds the defining file.
    if source.is_none() && manifest.is_none() && !candidate_pool.is_empty() {
        source = Some(json!({ "identifier": candidate_pool[0] }));
    }
    let evaluate_wanted = input.get("evaluate") != Some(&Value::Bool(false));
    let mut inspected =
        analyzer.inspect(&inspect_request(workspace_id, input.get("refresh"), requested_adapter, source.as_ref(), &candidate_pool, manifest.as_ref()))?;
    // A wrong adapter guess, such as a mission named as a decision, should not cost another call.
    let suggested: Option<String> = inspected.get("discovery").and_then(|discovery| member_text(discovery, "suggestedAdapter")).map(str::to_string);
    let discovery_reason: Option<String> = inspected.get("discovery").and_then(|discovery| member_text(discovery, "reason")).map(str::to_string);
    let source_identifier_given = source.as_ref().is_some_and(|source| member(source, "identifier").is_some());
    // Without an adapter, an identifier or pool that names weighted blocks picks its own adapter:
    // an event id evaluates its options rather than returning the whole source inventory.
    let named_by_source = requested_adapter.is_none()
        && discovery_reason.as_deref() == Some("source_inventory")
        && inspected.get("discovery").is_some_and(|discovery| {
            members(discovery, "availableAdapters").iter().any(|available| {
                member_text(available, "adapterId") == suggested.as_deref()
                    && (member_number(available, "identifierMatchCount").unwrap_or(0.0) > 0.0
                        || member_number(available, "candidatePoolMatchCount").unwrap_or(0.0) > 0.0)
            })
        })
        && (source_identifier_given || !candidate_pool.is_empty());
    let alternatives: Vec<String> = if named_by_source {
        inspected
            .get("discovery")
            .map(|discovery| {
                members(discovery, "availableAdapters")
                    .iter()
                    .filter(|available| {
                        member_text(available, "adapterId") != suggested.as_deref()
                            && if source_identifier_given {
                                member_number(available, "identifierMatchCount").unwrap_or(0.0) > 0.0
                            } else {
                                member_number(available, "candidatePoolMatchCount").unwrap_or(0.0) > 0.0
                            }
                    })
                    .filter_map(|available| member_text(available, "adapterId").map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if evaluate_wanted
        && member(&inspected, "surface").is_none()
        && suggested.is_some()
        && suggested.as_deref() != requested_adapter
        && (named_by_source
            || matches!(discovery_reason.as_deref(), Some("candidate_pool_not_found") | Some("requested_adapter_empty") | Some("identifier_not_found")))
    {
        inspected = analyzer.inspect(&inspect_request(workspace_id, None, suggested.as_deref(), source.as_ref(), &candidate_pool, manifest.as_ref()))?;
    }
    let surface: Option<Value> = member(&inspected, "surface").cloned();
    if evaluate_wanted && surface.is_some() && (source.is_some() || manifest.is_some()) {
        let surface = surface.unwrap_or(Value::Null);
        let adapter_id = surface.get("adapter").and_then(|adapter| adapter.get("id")).cloned().unwrap_or(Value::Null);
        let mut request = Map::new();
        request.insert("workspaceId".into(), Value::from(workspace_id));
        request.insert("adapter".into(), adapter_id.clone());
        if let Some(source) = &source {
            request.insert("source".into(), source.clone());
        }
        if let Some(manifest) = &manifest {
            request.insert("customPoolManifest".into(), manifest.clone());
        }
        if !candidate_pool.is_empty() {
            request.insert("candidatePool".into(), Value::Array(candidate_pool.iter().cloned().map(Value::from).collect()));
        }
        request.insert("scenarioSet".into(), input.get("scenarioSet").cloned().unwrap_or_else(default_scenario_set));
        for key in ["horizonDays", "metrics", "acceptanceBands", "diagnosticThresholds", "outputs"] {
            if let Some(value) = input.get(key) {
                request.insert(key.into(), value.clone());
            }
        }
        let analyzed = analyzer.evaluate(&Value::Object(request))?;
        let mut result = probability_analysis_service_result(workspace_id, &analyzed);
        let mut artifacts: Vec<Value> = result.get("artifacts").and_then(Value::as_array).cloned().unwrap_or_default();
        artifacts.extend(members(&inspected, "artifacts").iter().cloned());
        result.insert("artifacts".into(), Value::Array(artifacts));
        let mut diagnostics: Vec<Value> = result.get("diagnostics").and_then(Value::as_array).cloned().unwrap_or_default();
        if named_by_source && !alternatives.is_empty() {
            let adapter_text = adapter_id.as_str().unwrap_or("undefined");
            diagnostics.insert(
                0,
                json!({
                    "code": "PROBABILITY_ADAPTER_SELECTED",
                    "severity": "info",
                    "category": "configuration",
                    "message": format!("No adapter was requested, so {adapter_text} was used; pass adapter to evaluate {} instead", alternatives.join(", ")),
                    "details": { "adapterId": adapter_id, "alternatives": alternatives },
                }),
            );
        }
        if input.get("scenarioSet").is_none() {
            diagnostics.insert(
                0,
                json!({
                    "code": "PROBABILITY_DEFAULT_SCENARIO",
                    "severity": "info",
                    "category": "configuration",
                    "message": "Evaluated without declared facts; pass scenarioSet with the facts in missingInputs to resolve the remaining conditions",
                }),
            );
        }
        result.insert("diagnostics".into(), Value::Array(diagnostics));
        return Ok(result);
    }
    let required_inputs: Vec<&Value> = surface.as_ref().map(|surface| members(surface, "requiredInputs").iter().collect()).unwrap_or_default();
    fn is_adapter_input(path: &Value) -> bool {
        matches!(path.as_str(), Some("focus.external_factors_complete") | Some("technology.external_factors_complete"))
    }
    let source_required: Vec<Value> = required_inputs.iter().copied().filter(|path| !is_adapter_input(path)).cloned().collect();
    let adapter_required: Vec<Value> = required_inputs.iter().copied().filter(|path| is_adapter_input(path)).cloned().collect();
    let discovery = member(&inspected, "discovery");
    let available: &[Value] = discovery.map(|discovery| members(discovery, "availableAdapters")).unwrap_or(&[]);
    let mut data = Map::new();
    data.insert("adapters".into(), Value::from(members(&inspected, "adapters").len()));
    if let Some(surface) = &surface {
        if let Some(id) = surface.get("adapter").and_then(|adapter| adapter.get("id")) {
            data.insert("adapterId".into(), id.clone());
        }
        for (key, source_key) in [("sourceRevision", "sourceRevision"), ("sourceHash", "sourceHash"), ("poolComplete", "poolComplete")] {
            if let Some(value) = surface.get(source_key) {
                data.insert(key.into(), value.clone());
            }
        }
    }
    if let Some(discovery) = discovery {
        for key in ["requestedAdapter", "suggestedAdapter"] {
            if let Some(value) = member(discovery, key) {
                data.insert(key.into(), value.clone());
            }
        }
        if let Some(reason) = discovery.get("reason") {
            data.insert("discoveryReason".into(), reason.clone());
        }
        for key in ["sourceRevision", "sourceHash"] {
            if let Some(value) = discovery.get(key) {
                data.insert(key.into(), value.clone());
            }
        }
    }
    data.insert("candidates".into(), surface.as_ref().and_then(|surface| surface.get("candidateCount").cloned()).unwrap_or_else(|| Value::from(0)));
    let available_candidates: u64 = available.iter().map(|entry| entry.get("candidateCount").and_then(Value::as_u64).unwrap_or(0)).sum();
    data.insert("availableCandidates".into(), Value::from(available_candidates));
    data.insert(
        "availableAdapters".into(),
        Value::Array(
            available
                .iter()
                .map(|entry| {
                    json!({
                        "adapterId": entry.get("adapterId").cloned().unwrap_or(Value::Null),
                        "candidates": entry.get("candidateCount").cloned().unwrap_or(Value::Null),
                        "identifierMatches": entry.get("identifierMatchCount").cloned().unwrap_or(Value::Null),
                        "candidatePoolMatches": entry.get("candidatePoolMatchCount").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect(),
        ),
    );
    data.insert("candidateExamples".into(), Value::Array(discovery.map(|discovery| members(discovery, "exampleCandidateIds").to_vec()).unwrap_or_default()));
    data.insert("requiredInputs".into(), Value::from(required_inputs.len()));
    data.insert("requiredInputPaths".into(), Value::Array(source_required.iter().take(32).cloned().collect()));
    data.insert("requiredInputPathsTruncated".into(), Value::Bool(source_required.len() > 32));
    data.insert("adapterRequiredInputPaths".into(), Value::Array(adapter_required));
    data.insert("unresolved".into(), Value::from(surface.as_ref().map(|surface| members(surface, "unsupported").len()).unwrap_or(0)));
    let mut result = empty_service_result(workspace_id, Value::Object(data));
    let code = if surface.is_some() {
        "PROBABILITY_SOURCE_INSPECTED"
    } else if discovery.is_some() {
        "PROBABILITY_SOURCE_DISCOVERED"
    } else {
        "PROBABILITY_ADAPTERS_LISTED"
    };
    result.insert("code".into(), Value::from(code));
    if let Some(surface) = &surface {
        let verification = surface.get("gameVersionVerification").unwrap_or(&Value::Null);
        let mut diagnostics = game_version_diagnostics(verification);
        diagnostics.extend(result.get("diagnostics").and_then(Value::as_array).cloned().unwrap_or_default());
        result.insert("diagnostics".into(), Value::Array(diagnostics));
    }
    result.insert("artifacts".into(), Value::Array(members(&inspected, "artifacts").to_vec()));
    let files: Vec<String> = members(&inspected, "filesScanned").iter().filter_map(|file| file.as_str().map(str::to_string)).collect();
    set_inline_files_scanned(&mut result, &files);
    Ok(result)
}

/// Compare, sweep, simulate, sequence, or render through one entry point.
fn analyze_probabilities(ctx: &ToolCtx, analysis: &str, mut input: Map<String, Value>) -> ToolResult<Map<String, Value>> {
    let analyzer = Analyzer::new(ctx);
    input.insert("workspaceId".into(), Value::from(ctx.workspace_id()));
    if analysis == "render" {
        // The JSON result needs no picture of its own.
        if let Some(Value::Array(outputs)) = input.get("outputs") {
            let filtered: Vec<Value> = outputs.iter().filter(|output| output.as_str() != Some("json")).cloned().collect();
            input.insert("outputs".into(), Value::Array(filtered));
        }
    }
    let request = Value::Object(input);
    let analyzed = match analysis {
        "compare" => analyzer.compare(&request)?,
        "sweep" => analyzer.sweep(&request)?,
        "simulate" => analyzer.simulate(&request)?,
        "sequence" => analyzer.sequence(&request)?,
        _ => analyzer.render(&request)?,
    };
    Ok(probability_analysis_service_result(ctx.workspace_id(), &analyzed))
}

// ---------------------------------------------------------------------------------------------
// The argument shorthands of `schemas/lenient-arguments.ts` for the probability tools.

/// A scenario object without `id` takes its `name` or `label`, or a positional id.
fn with_scenario_id(scenario: &Value, fallback: &str) -> Value {
    let Value::Object(map) = scenario else { return scenario.clone() };
    if map.contains_key("id") {
        return scenario.clone();
    }
    let mut rest = map.clone();
    rest.remove("name");
    let id = match map.get("name") {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        _ => match map.get("label") {
            Some(Value::String(label)) if !label.is_empty() => label.clone(),
            _ => fallback.to_string(),
        },
    };
    let mut out = Map::new();
    out.insert("id".into(), Value::from(id));
    for (key, value) in rest {
        out.insert(key, value);
    }
    Value::Object(out)
}

fn normalize_condition_scenario(value: &Value, index: usize) -> Value {
    let scenario = with_scenario_id(value, &format!("scenario-{}", index + 1));
    match scenario {
        Value::Object(mut map) => {
            if !map.contains_key("state") {
                map.insert("state".into(), json!({}));
            }
            Value::Object(map)
        }
        other => other,
    }
}

/// A probability scenario set as a bare array, or without its id.
fn normalize_scenario_set(value: &Value) -> Value {
    let set = match value {
        Value::Array(_) => json!({ "scenarios": value }),
        other => other.clone(),
    };
    let Value::Object(mut map) = set else { return set };
    let Some(Value::Array(scenarios)) = map.get("scenarios").cloned() else { return Value::Object(map) };
    if !map.contains_key("id") {
        map.insert("id".into(), Value::from("scenarios"));
    }
    let scenarios: Vec<Value> = scenarios.iter().enumerate().map(|(index, scenario)| normalize_condition_scenario(scenario, index)).collect();
    map.insert("scenarios".into(), Value::Array(scenarios));
    Value::Object(map)
}

/// `normalizeProbabilityArguments`: one unambiguous shorthand maps to one canonical value.
fn normalize_probability_arguments(args: &Value) -> Value {
    let Value::Object(original) = args else { return args.clone() };
    let mut result = original.clone();
    if let Some(set) = result.get("scenarioSet").cloned() {
        result.insert("scenarioSet".into(), normalize_scenario_set(&set));
    }
    if let Some(Value::String(source)) = result.get("source").cloned() {
        let is_text_file = source.len() >= 4 && source.is_char_boundary(source.len() - 4) && source[source.len() - 4..].eq_ignore_ascii_case(".txt");
        let canonical = if is_text_file { json!({ "path": source }) } else { json!({ "identifier": source }) };
        result.insert("source".into(), canonical);
    }
    if let Some(Value::String(id)) = result.get("candidatePool").cloned() {
        result.insert("candidatePool".into(), json!([id]));
    }
    // The description says surfaces are found by path; a top-level `path` names the source file.
    if let Some(Value::String(path)) = result.get("path").cloned() {
        if !result.contains_key("source") {
            result.remove("path");
            result.insert("source".into(), json!({ "path": path }));
        }
    }
    Value::Object(result)
}

// ---------------------------------------------------------------------------------------------
// A port of the zod schemas that check the arguments (defaults, refusals and their messages).

#[derive(Clone, Debug)]
enum Seg {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug)]
enum IssueKind {
    InvalidType,
    InvalidValue(Vec<Value>),
    Range,
    Format,
    UnrecognizedKeys(Vec<String>),
    InvalidKey,
    InvalidUnion(Vec<Vec<Issue>>),
    Custom,
}

/// One schema issue. `abort` marks the issues that stop the checks and refinements after them.
#[derive(Clone, Debug)]
struct Issue {
    path: Vec<Seg>,
    kind: IssueKind,
    message: String,
    abort: bool,
}

fn custom_issue(path: Vec<Seg>, message: &str) -> Issue {
    Issue { path, kind: IssueKind::Custom, message: message.to_string(), abort: false }
}

fn key_seg(name: &str) -> Seg {
    Seg::Key(name.to_string())
}

type StrTest = fn(&str) -> bool;
type Refine = fn(&Map<String, Value>) -> Vec<Issue>;
type ValueCheck = fn(&Value) -> Option<&'static str>;

#[derive(Clone)]
struct Pattern {
    text: &'static str,
    test: StrTest,
}

#[derive(Clone)]
struct StrTy {
    min: Option<usize>,
    max: Option<usize>,
    pattern: Option<Pattern>,
    refines: Vec<(&'static str, StrTest)>,
}

#[derive(Clone)]
struct NumTy {
    int: bool,
    min: Option<f64>,
    min_exclusive: bool,
    max: Option<f64>,
}

#[derive(Clone)]
struct Field {
    name: &'static str,
    ty: Ty,
    optional: bool,
    default: Option<Value>,
}

#[derive(Clone)]
struct ObjTy {
    fields: Vec<Field>,
    refines: Vec<Refine>,
}

#[derive(Clone)]
enum Ty {
    Str(StrTy),
    Num(NumTy),
    Bool,
    Null,
    LitStr(&'static str),
    LitTrue,
    Enum(&'static [&'static str]),
    Arr(Box<Ty>, Option<usize>, Option<usize>),
    Rec(Box<Ty>, Box<Ty>),
    Obj(Box<ObjTy>),
    Union(Vec<Ty>),
    Checked(Box<Ty>, ValueCheck),
}

fn type_name(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn type_issue(expected: &str, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    issues.push(Issue {
        path: path.to_vec(),
        kind: IssueKind::InvalidType,
        message: format!("Invalid input: expected {expected}, received {}", type_name(value)),
        abort: true,
    });
    Value::Null
}

fn range_issue(path: &[Seg], message: String, issues: &mut Vec<Issue>) {
    issues.push(Issue { path: path.to_vec(), kind: IssueKind::Range, message, abort: false });
}

fn quoted(text: &str) -> String {
    format!("\"{text}\"")
}

fn parse_str(spec: &StrTy, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    let Some(Value::String(text)) = value else { return type_issue("string", value, path, issues) };
    let length = js_len(text);
    if let Some(min) = spec.min {
        if length < min {
            range_issue(path, format!("Too small: expected string to have >={min} characters"), issues);
        }
    }
    if let Some(max) = spec.max {
        if length > max {
            range_issue(path, format!("Too big: expected string to have <={max} characters"), issues);
        }
    }
    if let Some(pattern) = &spec.pattern {
        if !(pattern.test)(text) {
            issues.push(Issue {
                path: path.to_vec(),
                kind: IssueKind::Format,
                message: format!("Invalid string: must match pattern {}", pattern.text),
                abort: false,
            });
        }
    }
    for (message, valid) in &spec.refines {
        if !valid(text) {
            issues.push(custom_issue(path.to_vec(), message));
        }
    }
    Value::String(text.clone())
}

fn parse_num(spec: &NumTy, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    let Some(Value::Number(number)) = value else { return type_issue("number", value, path, issues) };
    let x = number.as_f64().unwrap_or(f64::NAN);
    if spec.int && x.fract() != 0.0 {
        type_issue("int", value, path, issues);
        return Value::Number(number.clone());
    }
    if let Some(min) = spec.min {
        let below = if spec.min_exclusive { x <= min } else { x < min };
        if below {
            let sign = if spec.min_exclusive { ">" } else { ">=" };
            range_issue(path, format!("Too small: expected number to be {sign}{}", js_number_text(min)), issues);
        }
    }
    if let Some(max) = spec.max {
        if x > max {
            range_issue(path, format!("Too big: expected number to be <={}", js_number_text(max)), issues);
        }
    }
    Value::Number(number.clone())
}

fn parse_array(item: &Ty, min: Option<usize>, max: Option<usize>, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    let Some(Value::Array(items)) = value else { return type_issue("array", value, path, issues) };
    let mark = issues.len();
    let mut out = Vec::with_capacity(items.len());
    for (index, entry) in items.iter().enumerate() {
        let mut child = path.to_vec();
        child.push(Seg::Index(index));
        out.push(parse(item, Some(entry), &child, issues));
    }
    if !issues[mark..].iter().any(|issue| issue.abort) {
        if let Some(min) = min {
            if items.len() < min {
                range_issue(path, format!("Too small: expected array to have >={min} items"), issues);
            }
        }
        if let Some(max) = max {
            if items.len() > max {
                range_issue(path, format!("Too big: expected array to have <={max} items"), issues);
            }
        }
    }
    Value::Array(out)
}

fn parse_record(key: &Ty, item: &Ty, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    let Some(Value::Object(map)) = value else { return type_issue("record", value, path, issues) };
    let mut out = Map::new();
    for (name, entry) in map {
        let mut child = path.to_vec();
        child.push(Seg::Key(name.clone()));
        let mut key_issues = Vec::new();
        parse(key, Some(&Value::String(name.clone())), &[], &mut key_issues);
        if !key_issues.is_empty() {
            issues.push(Issue { path: child, kind: IssueKind::InvalidKey, message: "Invalid key in record".to_string(), abort: true });
            continue;
        }
        out.insert(name.clone(), parse(item, Some(entry), &child, issues));
    }
    Value::Object(out)
}

fn parse_object(spec: &ObjTy, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    let Some(Value::Object(map)) = value else { return type_issue("object", value, path, issues) };
    let mark = issues.len();
    let mut out = Map::new();
    for field in &spec.fields {
        let mut child = path.to_vec();
        child.push(key_seg(field.name));
        match map.get(field.name) {
            None => {
                if let Some(default) = &field.default {
                    out.insert(field.name.to_string(), default.clone());
                } else if !field.optional {
                    parse(&field.ty, None, &child, issues);
                }
            }
            Some(entry) => {
                let parsed = parse(&field.ty, Some(entry), &child, issues);
                out.insert(field.name.to_string(), parsed);
            }
        }
    }
    let unknown: Vec<String> = map.keys().filter(|key| !spec.fields.iter().any(|field| field.name == key.as_str())).cloned().collect();
    if !unknown.is_empty() {
        let list: Vec<String> = unknown.iter().map(|key| quoted(key)).collect();
        issues.push(Issue {
            path: path.to_vec(),
            kind: IssueKind::UnrecognizedKeys(unknown.clone()),
            message: format!("Unrecognized key{}: {}", if unknown.len() > 1 { "s" } else { "" }, list.join(", ")),
            abort: true,
        });
    }
    for refine in &spec.refines {
        if issues[mark..].iter().any(|issue| issue.abort) {
            break;
        }
        for mut extra in refine(&out) {
            let mut full = path.to_vec();
            full.append(&mut extra.path);
            extra.path = full;
            issues.push(extra);
        }
    }
    Value::Object(out)
}

fn parse_union(options: &[Ty], value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    let mut errors: Vec<Vec<Issue>> = Vec::new();
    for option in options {
        let mut local = Vec::new();
        let out = parse(option, value, &[], &mut local);
        if local.is_empty() {
            return out;
        }
        errors.push(local);
    }
    issues.push(Issue { path: path.to_vec(), kind: IssueKind::InvalidUnion(errors), message: "Invalid input".to_string(), abort: true });
    Value::Null
}

fn parse(ty: &Ty, value: Option<&Value>, path: &[Seg], issues: &mut Vec<Issue>) -> Value {
    match ty {
        Ty::Str(spec) => parse_str(spec, value, path, issues),
        Ty::Num(spec) => parse_num(spec, value, path, issues),
        Ty::Bool => match value {
            Some(Value::Bool(flag)) => Value::Bool(*flag),
            _ => type_issue("boolean", value, path, issues),
        },
        Ty::Null => match value {
            Some(Value::Null) => Value::Null,
            _ => type_issue("null", value, path, issues),
        },
        Ty::LitStr(expected) => match value {
            Some(Value::String(text)) if text.as_str() == *expected => Value::String(text.clone()),
            _ => {
                issues.push(Issue {
                    path: path.to_vec(),
                    kind: IssueKind::InvalidValue(vec![Value::from(*expected)]),
                    message: format!("Invalid input: expected {}", quoted(expected)),
                    abort: true,
                });
                Value::Null
            }
        },
        Ty::LitTrue => match value {
            Some(Value::Bool(true)) => Value::Bool(true),
            _ => {
                issues.push(Issue {
                    path: path.to_vec(),
                    kind: IssueKind::InvalidValue(vec![Value::Bool(true)]),
                    message: "Invalid input: expected true".to_string(),
                    abort: true,
                });
                Value::Null
            }
        },
        Ty::Enum(options) => match value {
            Some(Value::String(text)) if options.contains(&text.as_str()) => Value::String(text.clone()),
            _ => {
                let list: Vec<String> = options.iter().map(|option| quoted(option)).collect();
                issues.push(Issue {
                    path: path.to_vec(),
                    kind: IssueKind::InvalidValue(options.iter().map(|option| Value::from(*option)).collect()),
                    message: format!("Invalid option: expected one of {}", list.join("|")),
                    abort: true,
                });
                Value::Null
            }
        },
        Ty::Arr(item, min, max) => parse_array(item, *min, *max, value, path, issues),
        Ty::Rec(key, item) => parse_record(key, item, value, path, issues),
        Ty::Obj(spec) => parse_object(spec, value, path, issues),
        Ty::Union(options) => parse_union(options, value, path, issues),
        Ty::Checked(inner, check) => {
            let mark = issues.len();
            let out = parse(inner, value, path, issues);
            if !issues[mark..].iter().any(|issue| issue.abort) {
                if let Some(message) = check(&out) {
                    issues.push(custom_issue(path.to_vec(), message));
                }
            }
            out
        }
    }
}

// Constructors.

fn string(min: Option<usize>, max: usize) -> Ty {
    Ty::Str(StrTy { min, max: Some(max), pattern: None, refines: Vec::new() })
}

fn patterned(text: &'static str, test: StrTest) -> Ty {
    Ty::Str(StrTy { min: None, max: None, pattern: Some(Pattern { text, test }), refines: Vec::new() })
}

fn number(int: bool, min: Option<f64>, min_exclusive: bool, max: Option<f64>) -> Ty {
    Ty::Num(NumTy { int, min, min_exclusive, max })
}

fn any_number() -> Ty {
    number(false, None, false, None)
}

fn array(item: Ty, min: Option<usize>, max: usize) -> Ty {
    Ty::Arr(Box::new(item), min, Some(max))
}

fn record(key: Ty, item: Ty) -> Ty {
    Ty::Rec(Box::new(key), Box::new(item))
}

fn object(fields: Vec<Field>, refines: Vec<Refine>) -> Ty {
    Ty::Obj(Box::new(ObjTy { fields, refines }))
}

fn required(name: &'static str, ty: Ty) -> Field {
    Field { name, ty, optional: false, default: None }
}

fn optional(name: &'static str, ty: Ty) -> Field {
    Field { name, ty, optional: true, default: None }
}

fn defaulted(name: &'static str, ty: Ty, default: Value) -> Field {
    Field { name, ty, optional: true, default: Some(default) }
}

fn enumeration(options: &'static [&'static str]) -> Ty {
    Ty::Enum(options)
}

// Pattern and refinement tests.

fn is_workspace_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-')
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_control_key(text: &str) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty() && bytes.len() <= 9 && (b'1'..=b'9').contains(&bytes[0]) && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn is_control_value(text: &str) -> bool {
    text.len() == 3 && text.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

fn has_no_nul(text: &str) -> bool {
    !text.contains('\0')
}

fn is_relative_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    !(drive || (!bytes.is_empty() && (bytes[0] == b'/' || bytes[0] == b'\\')))
}

fn has_no_parent_segment(text: &str) -> bool {
    !text.replace('\\', "/").split('/').any(|segment| segment == "..")
}

fn is_exact_source_path(text: &str) -> bool {
    !text.chars().any(|c| matches!(c, ':' | '*' | '?' | '[' | ']' | '{' | '}' | '!'))
}

/// `workspaceRelativePathSchema.safeParse(value).success`.
fn is_workspace_relative_path(text: &str) -> bool {
    let length = js_len(text);
    length >= 1 && length <= 1024 && has_no_nul(text) && is_relative_path(text) && has_no_parent_segment(text)
}

fn workspace_relative_path() -> StrTy {
    StrTy {
        min: Some(1),
        max: Some(1024),
        pattern: None,
        refines: vec![
            ("Path contains a NUL byte", has_no_nul as StrTest),
            ("Path must be workspace-relative", is_relative_path as StrTest),
            ("Parent path segments are forbidden", has_no_parent_segment as StrTest),
        ],
    }
}

fn workspace_id_ty() -> Ty {
    patterned("/^[a-z][a-z0-9_-]{0,63}$/u", is_workspace_id)
}

fn sha256_ty() -> Ty {
    patterned("/^[a-f0-9]{64}$/u", is_sha256)
}

const ADAPTERS: &[&str] = &[
    "event_mean_time_to_happen",
    "event_option_ai_chance",
    "decision_ai_will_do",
    "mission_ai_will_do",
    "national_focus_ai_will_do",
    "technology_ai_will_do",
    "doctrine_ai_will_do",
    "direct_random",
    "random_list",
    "ai_strategy_factor",
    "custom_weighted_pool",
];
const METRICS: &[&str] = &["conditional_probability", "raw_value", "cumulative_chance", "effective_mtth_days"];
const OUTPUTS: &[&str] = &["json", "ranking", "matrix", "waterfall", "timing", "sensitivity", "threshold", "sequence", "comparison", "unresolved"];
const SAMPLING_METHODS: &[&str] = &["latin_hypercube", "pseudo_random"];
const ANALYSES: &[&str] = &["compare", "sweep", "simulate", "sequence", "render"];

// The nested schemas of `schemas/probability.ts`.

fn scalar() -> Ty {
    Ty::Union(vec![string(None, 4096), any_number(), Ty::Bool, Ty::Null])
}

fn scenario_value() -> Ty {
    Ty::Union(vec![scalar(), array(scalar(), None, 100_000)])
}

fn number_of(map: &Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key).and_then(Value::as_f64)
}

fn distribution_refine(distribution: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let kind = distribution.get("kind").and_then(Value::as_str).unwrap_or("");
    let (min, max, mode) = (number_of(distribution, "min"), number_of(distribution, "max"), number_of(distribution, "mode"));
    let (mean, stddev) = (number_of(distribution, "mean"), number_of(distribution, "stddev"));
    let values = distribution.get("values").and_then(Value::as_array);
    let probabilities = distribution.get("probabilities").and_then(Value::as_array);
    if (kind == "uniform" || kind == "triangular") && (min.is_none() || max.is_none() || min > max) {
        issues.push(custom_issue(Vec::new(), &format!("{kind} requires min <= max")));
    }
    if kind == "triangular" {
        let outside = match (mode, min, max) {
            (Some(mode), Some(min), Some(max)) => mode < min || mode > max,
            _ => true,
        };
        if outside {
            issues.push(custom_issue(Vec::new(), "triangular mode must be inside min and max"));
        }
    }
    if (kind == "normal" || kind == "lognormal") && (mean.is_none() || stddev.is_none()) {
        issues.push(custom_issue(Vec::new(), &format!("{kind} requires mean and stddev")));
    }
    if (kind == "categorical" || kind == "empirical") && values.is_none() {
        issues.push(custom_issue(Vec::new(), &format!("{kind} requires values")));
    }
    if let (Some(probabilities), Some(values)) = (probabilities, values) {
        if probabilities.len() != values.len() {
            issues.push(custom_issue(Vec::new(), "probabilities must match values length"));
        }
    }
    if let Some(probabilities) = probabilities {
        let sum: f64 = probabilities.iter().fold(0.0, |sum, value| sum + value.as_f64().unwrap_or(0.0));
        if (sum - 1.0).abs() > 1e-9 {
            issues.push(custom_issue(Vec::new(), "probabilities must sum to one"));
        }
    }
    issues
}

fn distribution_ty() -> Ty {
    object(
        vec![
            required("kind", enumeration(&["uniform", "triangular", "normal", "lognormal", "categorical", "empirical"])),
            optional("min", any_number()),
            optional("max", any_number()),
            optional("mode", any_number()),
            optional("mean", any_number()),
            optional("stddev", number(false, Some(0.0), true, None)),
            optional("values", array(scalar(), Some(1), 100_000)),
            optional("probabilities", array(number(false, Some(0.0), false, Some(1.0)), Some(1), 100_000)),
        ],
        vec![distribution_refine as Refine],
    )
}

fn uncertain_input_refine(value: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let variants = ["range", "alternatives", "distribution", "unresolved"].iter().filter(|key| value.contains_key(**key)).count();
    if variants != 1 {
        issues.push(custom_issue(Vec::new(), "Each uncertain input requires exactly one range, alternatives, distribution, or unresolved marker"));
    }
    if let Some(Value::Object(range)) = value.get("range") {
        if let (Some(min), Some(max)) = (number_of(range, "min"), number_of(range, "max")) {
            if min > max {
                issues.push(custom_issue(vec![key_seg("range")], "Range min must not exceed max"));
            }
        }
    }
    issues
}

fn uncertain_input_ty() -> Ty {
    object(
        vec![
            required("path", string(Some(1), 1024)),
            optional("range", object(vec![required("min", any_number()), required("max", any_number())], Vec::new())),
            optional("alternatives", array(scalar(), Some(1), 100_000)),
            optional("distribution", distribution_ty()),
            optional("unresolved", Ty::LitTrue),
        ],
        vec![uncertain_input_refine as Refine],
    )
}

fn scope_binding_ty() -> Ty {
    object(
        vec![
            required("id", string(Some(1), 512)),
            optional("type", enumeration(&["country", "state", "character", "unit_leader", "operative", "strategic_region", "province", "unknown"])),
            optional("actor", string(None, 256)),
            defaulted("state", record(string(Some(1), 1024), scenario_value()), json!({})),
            optional("flags", array(string(Some(1), 512), None, 100_000)),
            optional("eventTargets", record(string(None, 512), string(None, 512))),
            optional("weight", Ty::Union(vec![number(false, Some(0.0), false, None), string(Some(1), 1024)])),
        ],
        Vec::new(),
    )
}

fn scope_pool_filter_refine(filter: &Map<String, Value>) -> Vec<Issue> {
    if filter.contains_key("inlineClausewitz") == filter.contains_key("scriptedTrigger") {
        return vec![custom_issue(Vec::new(), "Scope-pool filter requires exactly one inlineClausewitz or scriptedTrigger")];
    }
    Vec::new()
}

fn has_duplicates(values: &[Option<&str>]) -> bool {
    let mut seen: HashSet<&str> = HashSet::new();
    values.iter().flatten().any(|value| !seen.insert(*value))
}

fn scope_pool_refine(pool: &Map<String, Value>) -> Vec<Issue> {
    let ids: Vec<Option<&str>> = pool
        .get("candidates")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(|item| item.get("id").and_then(Value::as_str)).collect())
        .unwrap_or_default();
    if has_duplicates(&ids) {
        return vec![custom_issue(vec![key_seg("candidates")], "Scope-pool candidate IDs must be unique")];
    }
    Vec::new()
}

fn scope_pool_ty() -> Ty {
    object(
        vec![
            required("id", string(Some(1), 512)),
            defaulted("bindAs", string(Some(1), 512), json!("THIS")),
            defaulted("selection", enumeration(&["enumeration", "uniform", "proportional_categorical"]), json!("enumeration")),
            defaulted("complete", Ty::Bool, json!(false)),
            optional(
                "filter",
                object(
                    vec![optional("inlineClausewitz", string(Some(1), 1_048_576)), optional("scriptedTrigger", string(Some(1), 512))],
                    vec![scope_pool_filter_refine as Refine],
                ),
            ),
            required("candidates", array(scope_binding_ty(), Some(1), 100_000)),
        ],
        vec![scope_pool_refine as Refine],
    )
}

fn controls_check(value: &Value) -> Option<&'static str> {
    match value {
        Value::Object(map) if map.len() > 2_048 => Some("Too many declared state controllers"),
        _ => None,
    }
}

fn controls_ty() -> Ty {
    Ty::Checked(
        Box::new(record(patterned("/^[1-9][0-9]{0,8}$/u", is_control_key), patterned("/^[A-Z0-9]{3}$/u", is_control_value))),
        controls_check as ValueCheck,
    )
}

fn scenario_refine(scenario: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let pool_ids: Vec<Option<&str>> = scenario
        .get("scopePools")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(|item| item.get("id").and_then(Value::as_str)).collect())
        .unwrap_or_default();
    if has_duplicates(&pool_ids) {
        issues.push(custom_issue(vec![key_seg("scopePools")], "Scope-pool IDs must be unique within a scenario"));
    }
    let paths: Vec<Option<&str>> = scenario
        .get("uncertainInputs")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(|item| item.get("path").and_then(Value::as_str)).collect())
        .unwrap_or_default();
    if has_duplicates(&paths) {
        issues.push(custom_issue(vec![key_seg("uncertainInputs")], "Uncertain input paths must be unique within a scenario"));
    }
    if let Some(Value::Array(correlations)) = scenario.get("correlations") {
        for (index, correlation) in correlations.iter().enumerate() {
            let left = correlation.get("left").and_then(Value::as_str);
            let right = correlation.get("right").and_then(Value::as_str);
            let named = |end: Option<&str>| end.is_some_and(|end| paths.contains(&Some(end)));
            if !named(left) || !named(right) {
                issues
                    .push(custom_issue(vec![key_seg("correlations"), Seg::Index(index)], "Correlation endpoints must name uncertain inputs in this scenario"));
            }
            if left == right {
                issues.push(custom_issue(vec![key_seg("correlations"), Seg::Index(index)], "Self-correlation is implicit and must not be declared"));
            }
        }
    }
    issues
}

fn scenario_ty() -> Ty {
    object(
        vec![
            required("id", string(Some(1), 512)),
            optional("label", string(None, 4096)),
            optional("prevalence", number(false, Some(0.0), false, Some(1.0))),
            optional("actor", string(None, 256)),
            optional("date", string(None, 64)),
            optional("controls", controls_ty()),
            required("state", record(string(Some(1), 1024), scenario_value())),
            optional("flags", array(string(Some(1), 512), None, 100_000)),
            optional("eventTargets", record(string(None, 512), string(None, 512))),
            optional("scopes", record(string(Some(1), 512), scope_binding_ty())),
            optional("scopePools", array(scope_pool_ty(), None, 100_000)),
            optional("candidateOverrides", record(string(None, 512), Ty::Bool)),
            optional("uncertainInputs", array(uncertain_input_ty(), None, 10_000)),
            optional(
                "correlations",
                array(
                    object(
                        vec![
                            required("left", string(Some(1), 1024)),
                            required("right", string(Some(1), 1024)),
                            required("coefficient", number(false, Some(-1.0), false, Some(1.0))),
                        ],
                        Vec::new(),
                    ),
                    None,
                    10_000,
                ),
            ),
            optional(
                "schedule",
                array(
                    object(
                        vec![
                            required("atDay", number(false, Some(0.0), false, None)),
                            required("set", record(string(None, 1024), scenario_value())),
                            optional("clearFlags", array(string(None, 512), None, 100_000)),
                            optional("addFlags", array(string(None, 512), None, 100_000)),
                        ],
                        Vec::new(),
                    ),
                    None,
                    100_000,
                ),
            ),
        ],
        vec![scenario_refine as Refine],
    )
}

fn scenario_set_ty() -> Ty {
    object(
        vec![
            defaulted("schemaVersion", Ty::LitStr("1.0"), json!("1.0")),
            required("id", string(Some(1), 512)),
            optional("workspaceId", workspace_id_ty()),
            optional("description", string(None, 8192)),
            optional("surfaceHint", enumeration(ADAPTERS)),
            required("scenarios", array(scenario_ty(), Some(1), 10_000)),
        ],
        Vec::new(),
    )
}

fn acceptance_band_refine(band: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let (min, max) = (number_of(band, "min"), number_of(band, "max"));
    let metric = band.get("metric").and_then(Value::as_str).unwrap_or("");
    if min.is_none() && max.is_none() {
        issues.push(custom_issue(Vec::new(), "Acceptance band requires min, max, or both"));
    }
    if let (Some(min), Some(max)) = (min, max) {
        if min > max {
            issues.push(custom_issue(Vec::new(), "Acceptance band min must not exceed max"));
        }
    }
    let outside = |bound: Option<f64>| bound.is_some_and(|bound| !(0.0..=1.0).contains(&bound));
    if (metric == "conditional_probability" || metric == "cumulative_chance") && (outside(min) || outside(max)) {
        issues.push(custom_issue(Vec::new(), &format!("{metric} acceptance bounds must be between zero and one")));
    }
    issues
}

fn acceptance_bands_ty() -> Ty {
    array(
        object(
            vec![
                required("id", string(Some(1), 512)),
                optional("label", string(None, 4096)),
                optional("scenarioId", string(Some(1), 512)),
                required("candidateId", string(Some(1), 512)),
                required("metric", enumeration(METRICS)),
                optional("min", any_number()),
                optional("max", any_number()),
            ],
            vec![acceptance_band_refine as Refine],
        ),
        None,
        100_000,
    )
}

fn diagnostic_thresholds_ty() -> Ty {
    let unit = || number(false, Some(0.0), false, Some(1.0));
    object(
        vec![
            optional("dominantProbability", unit()),
            optional("dominantScenarioPrevalence", unit()),
            optional("starvedProbability", unit()),
            optional("negligibleCumulativeChance", unit()),
            optional("extremeGrowthRatio", number(false, Some(0.0), true, None)),
            optional("thresholdCliffDelta", number(false, Some(0.0), true, None)),
            optional("rareOutcomeMinimumObservations", number(true, Some(0.0), true, None)),
        ],
        Vec::new(),
    )
}

fn source_snapshot_refine(source: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    if !source.contains_key("snapshotPath") {
        return issues;
    }
    if !source.contains_key("path") || !source.contains_key("expectedSourceHash") {
        issues.push(custom_issue(Vec::new(), "snapshotPath requires the logical source path and expectedSourceHash of the frozen bytes"));
    }
    if source.contains_key("inlineClausewitz") || source.contains_key("virtualPatch") {
        issues.push(custom_issue(Vec::new(), "snapshotPath cannot be combined with inline source or a virtual patch"));
    }
    if let Some(path) = source.get("path") {
        if !path.as_str().is_some_and(is_workspace_relative_path) {
            issues.push(custom_issue(vec![key_seg("path")], "Snapshot logical source path must be workspace-relative"));
        }
    }
    issues
}

fn source_named_refine(source: &Map<String, Value>) -> Vec<Issue> {
    if ["identifier", "path", "inlineClausewitz", "virtualPatch"].iter().any(|key| source.contains_key(*key)) {
        return Vec::new();
    }
    vec![custom_issue(Vec::new(), "Source requires an identifier, path, inline Clausewitz source, or virtual patch")]
}

fn source_path_ty() -> Ty {
    let mut spec = workspace_relative_path();
    spec.refines.push(("Source path must be an exact workspace-relative file path", is_exact_source_path as StrTest));
    Ty::Str(spec)
}

fn source_ty() -> Ty {
    object(
        vec![
            optional("identifier", string(Some(1), 1024)),
            optional("path", source_path_ty()),
            optional("snapshotPath", source_path_ty()),
            optional("line", number(true, Some(1.0), false, None)),
            optional("inlineClausewitz", string(None, 16_777_216)),
            optional("virtualPatch", string(None, 16_777_216)),
            optional("expectedSourceHash", sha256_ty()),
        ],
        vec![source_snapshot_refine as Refine, source_named_refine as Refine],
    )
}

fn pool_weight() -> Ty {
    Ty::Union(vec![any_number(), string(None, 1024)])
}

fn manifest_refine(manifest: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let candidates: &[Value] = manifest.get("candidates").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let ids: Vec<Option<&str>> = candidates.iter().map(|candidate| candidate.get("id").and_then(Value::as_str)).collect();
    let candidate_ids: HashSet<&str> = ids.iter().flatten().copied().collect();
    if candidate_ids.len() != candidates.len() {
        issues.push(custom_issue(vec![key_seg("candidates")], "Candidate IDs must be unique"));
    }
    if let Some(selection) = manifest.get("selection") {
        if let (Some(min), Some(max)) = (selection.get("timerMinDays").and_then(Value::as_f64), selection.get("timerMaxDays").and_then(Value::as_f64)) {
            if min > max {
                issues.push(custom_issue(vec![key_seg("selection")], "timerMinDays must not exceed timerMaxDays"));
            }
        }
    }
    let categories: HashSet<&str> = candidates.iter().filter_map(|candidate| candidate.get("category").and_then(Value::as_str)).collect();
    let state = manifest.get("state").and_then(Value::as_object);
    let mut check_target = |target: &str, path: Vec<Seg>| {
        if target == "selected.candidate" || target == "selection" {
            return;
        }
        if let Some(name) = target.strip_prefix("state.") {
            if !state.is_some_and(|state| state.contains_key(name)) {
                issues.push(custom_issue(path, &format!("Transition target {target} is not declared in state")));
            }
            return;
        }
        if target.starts_with("candidate.") {
            let id = target.split('.').nth(1);
            if !id.is_some_and(|id| candidate_ids.contains(id)) {
                issues.push(custom_issue(path, &format!("Transition target {target} names an unknown candidate")));
            }
            return;
        }
        if let Some(id) = target.strip_prefix("category.") {
            if !categories.contains(id) {
                issues.push(custom_issue(path, &format!("Transition target {target} names an unknown category")));
            }
            return;
        }
        if target.starts_with("selection.") {
            return;
        }
        issues.push(custom_issue(path, &format!("Transition target {target} is outside declared pool state")));
    };
    if let Some(Value::Array(recovery)) = manifest.get("recovery") {
        for (index, entry) in recovery.iter().enumerate() {
            if let Some(target) = entry.get("target").and_then(Value::as_str) {
                check_target(target, vec![key_seg("recovery"), Seg::Index(index), key_seg("target")]);
            }
        }
    }
    if let Some(Value::Array(transitions)) = manifest.get("transitions") {
        for (transition_index, transition) in transitions.iter().enumerate() {
            if let Some(Value::Array(actions)) = transition.get("actions") {
                for (action_index, action) in actions.iter().enumerate() {
                    if let Some(target) = action.get("target").and_then(Value::as_str) {
                        check_target(
                            target,
                            vec![key_seg("transitions"), Seg::Index(transition_index), key_seg("actions"), Seg::Index(action_index), key_seg("target")],
                        );
                    }
                }
            }
        }
    }
    issues
}

fn manifest_ty() -> Ty {
    let candidate = object(
        vec![
            required("id", string(Some(1), 512)),
            optional("category", string(None, 512)),
            required("weight", pool_weight()),
            optional("cap", pool_weight()),
            optional("eligibleWhen", string(None, 4096)),
            optional("oneTime", Ty::Bool),
            optional("cooldownDays", number(false, Some(0.0), false, None)),
        ],
        Vec::new(),
    );
    let action = object(
        vec![
            required(
                "operation",
                enumeration(&["set", "add", "multiply", "cap", "remove", "cooldown", "reset_category", "compress_timer", "reset_timer", "terminate"]),
            ),
            required("target", string(Some(1), 1024)),
            optional("value", scalar()),
        ],
        Vec::new(),
    );
    object(
        vec![
            defaulted("schemaVersion", Ty::LitStr("1.0"), json!("1.0")),
            required("id", string(Some(1), 512)),
            optional("description", string(None, 8192)),
            required(
                "selection",
                object(
                    vec![
                        required("mode", enumeration(&["categorical_weighted", "independent_chances"])),
                        required("cadence", enumeration(&["daily", "weekly", "monthly", "timer"])),
                        optional("timerMinDays", number(false, Some(0.0), false, None)),
                        optional("timerMaxDays", number(false, Some(0.0), false, None)),
                        optional("rounding", enumeration(&["exact", "floor", "ceil", "nearest"])),
                    ],
                    Vec::new(),
                ),
            ),
            optional("state", record(string(None, 1024), scalar())),
            required("candidates", array(candidate, Some(1), 100_000)),
            optional(
                "recovery",
                array(
                    object(
                        vec![
                            required("cadence", enumeration(&["daily", "weekly", "monthly"])),
                            required("target", string(Some(1), 1024)),
                            required("amount", pool_weight()),
                            optional("cap", pool_weight()),
                        ],
                        Vec::new(),
                    ),
                    None,
                    100_000,
                ),
            ),
            required(
                "transitions",
                array(object(vec![required("when", string(None, 4096)), required("actions", array(action, None, 100_000))], Vec::new()), None, 100_000),
            ),
        ],
        vec![manifest_refine as Refine],
    )
}

fn render_filter_ty() -> Ty {
    object(
        vec![
            optional("scenarioIds", array(string(Some(1), 512), None, 10_000)),
            optional("candidateIds", array(string(Some(1), 512), None, 100_000)),
            optional("diagnosticSeverities", array(enumeration(&["info", "warning", "error", "blocker"]), None, 4)),
            optional("sourcePaths", array(string(Some(1), 4096), None, 10_000)),
            optional("metrics", array(enumeration(METRICS), None, 4)),
            defaulted("offset", number(true, Some(0.0), false, None), json!(0)),
            defaulted("limit", number(true, Some(1.0), false, Some(100_000.0)), json!(10_000)),
        ],
        Vec::new(),
    )
}

// The request schemas of `schemas/probability-requests.ts`.

fn workspace_id_field() -> Field {
    defaulted("workspaceId", workspace_id_ty(), json!("current"))
}

fn candidate_pool_ty() -> Ty {
    array(string(Some(1), 512), None, 100_000)
}

fn outputs_ty() -> Ty {
    array(enumeration(OUTPUTS), None, 10)
}

fn horizon_ty() -> Ty {
    number(false, Some(0.0), true, Some(1_000_000.0))
}

fn metrics_ty() -> Ty {
    array(enumeration(METRICS), Some(1), 4)
}

fn samples_ty() -> Ty {
    number(true, Some(100.0), false, Some(10_000_000.0))
}

fn seed_ty() -> Ty {
    number(true, Some(-2_147_483_648.0), false, Some(2_147_483_647.0))
}

fn confidence_ty() -> Ty {
    number(false, Some(0.5), false, Some(0.9999))
}

fn common_shape() -> Vec<Field> {
    vec![
        workspace_id_field(),
        optional("adapter", enumeration(ADAPTERS)),
        required("scenarioSet", scenario_set_ty()),
        optional("candidatePool", candidate_pool_ty()),
        optional("horizonDays", horizon_ty()),
        optional("metrics", metrics_ty()),
        optional("acceptanceBands", acceptance_bands_ty()),
        optional("diagnosticThresholds", diagnostic_thresholds_ty()),
        optional("outputs", outputs_ty()),
        optional("refresh", Ty::Bool),
    ]
}

fn inspect_refine(value: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let has = |key: &str| value.contains_key(key);
    if has("source") && has("customPoolManifest") {
        issues.push(custom_issue(Vec::new(), "Provide either source or customPoolManifest"));
    }
    if has("customPoolManifest") && value.get("adapter").is_some_and(|adapter| adapter.as_str() != Some("custom_weighted_pool")) {
        issues.push(custom_issue(vec![key_seg("adapter")], "customPoolManifest requires adapter custom_weighted_pool"));
    }
    let pool_empty = value.get("candidatePool").and_then(Value::as_array).map(Vec::len).unwrap_or(0) == 0;
    if !has("source") && !has("customPoolManifest") && pool_empty && has("adapter") {
        issues.push(custom_issue(
            vec![key_seg("source")],
            "Name what to inspect: source.path, source.identifier, or candidatePool IDs such as a decision or event ID",
        ));
    }
    issues
}

fn inspect_ty() -> Ty {
    object(
        vec![
            workspace_id_field(),
            optional("adapter", enumeration(ADAPTERS)),
            optional("source", source_ty()),
            optional("customPoolManifest", manifest_ty()),
            optional("candidatePool", candidate_pool_ty()),
            optional("evaluate", Ty::Bool),
            optional("scenarioSet", scenario_set_ty()),
            optional("horizonDays", horizon_ty()),
            optional("metrics", metrics_ty()),
            optional("acceptanceBands", acceptance_bands_ty()),
            optional("diagnosticThresholds", diagnostic_thresholds_ty()),
            optional("outputs", outputs_ty()),
            optional("refresh", Ty::Bool),
        ],
        vec![inspect_refine as Refine],
    )
}

fn sweep_ty() -> Ty {
    let mut fields = common_shape();
    fields.push(required("source", source_ty()));
    fields.push(required(
        "sweep",
        object(
            vec![
                required("paths", array(string(Some(1), 1024), Some(1), 32)),
                defaulted("steps", number(true, Some(2.0), false, Some(10_000.0)), json!(25)),
                defaulted("pairwise", Ty::Bool, json!(false)),
                defaulted("findRankReversals", Ty::Bool, json!(true)),
            ],
            Vec::new(),
        ),
    ));
    object(fields, Vec::new())
}

fn simulate_ty() -> Ty {
    let mut fields = common_shape();
    fields.push(required("source", source_ty()));
    fields.push(defaulted("samples", samples_ty(), json!(100_000)));
    fields.push(defaulted("seed", seed_ty(), json!(1)));
    fields.push(defaulted("confidenceLevel", confidence_ty(), json!(0.95)));
    fields.push(defaulted("samplingMethod", enumeration(SAMPLING_METHODS), json!("latin_hypercube")));
    object(fields, Vec::new())
}

fn sequence_ty() -> Ty {
    object(
        vec![
            workspace_id_field(),
            required("scenarioSet", scenario_set_ty()),
            required("customPoolManifest", manifest_ty()),
            required("horizonDays", horizon_ty()),
            defaulted("maxSteps", number(true, Some(1.0), false, Some(100_000.0)), json!(1_000)),
            defaulted("samples", samples_ty(), json!(100_000)),
            defaulted("seed", seed_ty(), json!(1)),
            defaulted("confidenceLevel", confidence_ty(), json!(0.95)),
            optional("acceptanceBands", acceptance_bands_ty()),
            optional("diagnosticThresholds", diagnostic_thresholds_ty()),
            optional("outputs", outputs_ty()),
        ],
        Vec::new(),
    )
}

fn compare_refine(value: &Map<String, Value>) -> Vec<Issue> {
    let mut issues = Vec::new();
    let has = |key: &str| value.contains_key(key);
    let source_mode = has("before") || has("after");
    let manifest_mode = has("beforeManifest") || has("afterManifest");
    if source_mode == manifest_mode {
        issues.push(custom_issue(Vec::new(), "Compare either before/after sources or beforeManifest/afterManifest"));
    }
    if source_mode && (!has("before") || !has("after")) {
        issues.push(custom_issue(Vec::new(), "Source comparison requires before and after"));
    }
    if manifest_mode && (!has("beforeManifest") || !has("afterManifest")) {
        issues.push(custom_issue(Vec::new(), "Custom-pool comparison requires beforeManifest and afterManifest"));
    }
    if manifest_mode && value.get("adapter").is_some_and(|adapter| adapter.as_str() != Some("custom_weighted_pool")) {
        issues.push(custom_issue(vec![key_seg("adapter")], "Manifest comparison requires adapter custom_weighted_pool"));
    }
    issues
}

fn compare_ty() -> Ty {
    object(
        vec![
            workspace_id_field(),
            optional("adapter", enumeration(ADAPTERS)),
            optional("before", source_ty()),
            optional("after", source_ty()),
            optional("beforeManifest", manifest_ty()),
            optional("afterManifest", manifest_ty()),
            required("scenarioSet", scenario_set_ty()),
            optional("candidatePool", candidate_pool_ty()),
            optional("horizonDays", horizon_ty()),
            optional("acceptanceBands", acceptance_bands_ty()),
            optional("diagnosticThresholds", diagnostic_thresholds_ty()),
            optional("outputs", outputs_ty()),
            optional("refresh", Ty::Bool),
        ],
        vec![compare_refine as Refine],
    )
}

fn render_ty() -> Ty {
    object(
        vec![
            workspace_id_field(),
            required("analysisId", string(Some(1), 256)),
            optional("expectedScenarioHash", sha256_ty()),
            required("outputs", array(enumeration(OUTPUTS), Some(1), 10)),
            defaulted("includeHtml", Ty::Bool, json!(false)),
            optional("filter", render_filter_ty()),
        ],
        Vec::new(),
    )
}

fn analysis_variant(analysis: &str) -> Option<Ty> {
    match analysis {
        "compare" => Some(compare_ty()),
        "sweep" => Some(sweep_ty()),
        "simulate" => Some(simulate_ty()),
        "sequence" => Some(sequence_ty()),
        "render" => Some(render_ty()),
        _ => None,
    }
}

fn analyze_refine(value: &Map<String, Value>) -> Vec<Issue> {
    let mut rest = value.clone();
    let analysis = rest.remove("analysis").and_then(|analysis| analysis.as_str().map(str::to_string)).unwrap_or_default();
    let Some(variant) = analysis_variant(&analysis) else { return Vec::new() };
    let mut inner = Vec::new();
    parse(&variant, Some(&Value::Object(rest)), &[], &mut inner);
    inner
        .into_iter()
        .map(|issue| {
            let message = if matches!(issue.kind, IssueKind::UnrecognizedKeys(_)) {
                format!("{} (not used by analysis {analysis})", issue.message)
            } else {
                issue.message
            };
            Issue { path: issue.path, kind: IssueKind::Custom, message, abort: false }
        })
        .collect()
}

fn analyze_ty() -> Ty {
    object(
        vec![
            workspace_id_field(),
            required("analysis", enumeration(ANALYSES)),
            optional("adapter", enumeration(ADAPTERS)),
            optional("source", source_ty()),
            optional("before", source_ty()),
            optional("after", source_ty()),
            optional("beforeManifest", manifest_ty()),
            optional("afterManifest", manifest_ty()),
            optional("customPoolManifest", manifest_ty()),
            optional("scenarioSet", scenario_set_ty()),
            optional("candidatePool", candidate_pool_ty()),
            optional("horizonDays", horizon_ty()),
            optional("metrics", metrics_ty()),
            optional("acceptanceBands", acceptance_bands_ty()),
            optional("diagnosticThresholds", diagnostic_thresholds_ty()),
            optional("outputs", outputs_ty()),
            optional(
                "sweep",
                object(
                    vec![
                        required("paths", array(string(Some(1), 1024), Some(1), 32)),
                        optional("steps", number(true, Some(2.0), false, Some(10_000.0))),
                        optional("pairwise", Ty::Bool),
                        optional("findRankReversals", Ty::Bool),
                    ],
                    Vec::new(),
                ),
            ),
            optional("samples", samples_ty()),
            optional("seed", seed_ty()),
            optional("confidenceLevel", confidence_ty()),
            optional("samplingMethod", enumeration(SAMPLING_METHODS)),
            optional("maxSteps", number(true, Some(1.0), false, Some(100_000.0))),
            optional("analysisId", string(Some(1), 256)),
            optional("expectedScenarioHash", sha256_ty()),
            optional("includeHtml", Ty::Bool),
            optional("filter", render_filter_ty()),
            optional("refresh", Ty::Bool),
        ],
        vec![analyze_refine as Refine],
    )
}

// The refusal of invalid arguments (`argument-errors.ts`).

const INSPECT_TOOL: &str = "hoi4.probability_inspect";
const ANALYZE_TOOL: &str = "hoi4.probability_analyze";
const INSPECT_EXAMPLE: &str = r#"{"candidatePool":["my_decision"]} or {"source":"events/my_events.txt","adapter":"event_option_ai_chance"}"#;
const ANALYZE_EXAMPLE: &str = r#"{"analysis":"sweep","source":"common/decisions/my_decisions.txt","candidatePool":["my_decision"],"scenarioSet":[{"actor":"GER","state":{"variable.pressure":10}}],"sweep":{"paths":["variable.pressure"],"steps":10}}"#;

/// `acceptedFields`: the fields the object at a path accepts.
fn accepted_fields(ty: &Ty, path: &[Seg]) -> Vec<String> {
    match ty {
        Ty::Checked(inner, _) => accepted_fields(inner, path),
        Ty::Union(options) => {
            let mut fields: Vec<String> = Vec::new();
            for option in options {
                for field in accepted_fields(option, path) {
                    if !fields.contains(&field) {
                        fields.push(field);
                    }
                }
            }
            fields
        }
        Ty::Arr(item, _, _) => match path.first() {
            Some(Seg::Index(_)) => accepted_fields(item, &path[1..]),
            _ => Vec::new(),
        },
        Ty::Rec(_, item) => {
            if path.is_empty() {
                Vec::new()
            } else {
                accepted_fields(item, &path[1..])
            }
        }
        Ty::Obj(spec) => match path.first() {
            None => spec.fields.iter().map(|field| field.name.to_string()).collect(),
            Some(segment) => {
                let name = match segment {
                    Seg::Key(name) => name.clone(),
                    Seg::Index(index) => index.to_string(),
                };
                spec.fields.iter().find(|field| field.name == name).map(|field| accepted_fields(&field.ty, &path[1..])).unwrap_or_default()
            }
        },
        _ => Vec::new(),
    }
}

fn path_text(path: &[Seg]) -> String {
    path.iter()
        .map(|segment| match segment {
            Seg::Key(name) => name.clone(),
            Seg::Index(index) => index.to_string(),
        })
        .collect::<Vec<String>>()
        .join(".")
}

/// `describeIssue`: the field and the problem of one issue.
fn describe_issue(issue: &Issue, root: &Ty) -> (String, String) {
    let field = if issue.path.is_empty() { "(arguments)".to_string() } else { path_text(&issue.path) };
    let mut problem = issue.message.clone();
    match &issue.kind {
        IssueKind::UnrecognizedKeys(keys) => {
            let accepted = accepted_fields(root, &issue.path);
            problem = format!(
                "unknown field{} {}{}",
                if keys.len() == 1 { "" } else { "s" },
                keys.join(", "),
                if accepted.is_empty() { String::new() } else { format!("; accepted fields: {}", accepted.join(", ")) }
            );
        }
        IssueKind::InvalidValue(values) => {
            problem = format!("expected one of {}", values.iter().map(Value::to_string).collect::<Vec<String>>().join(", "));
        }
        IssueKind::InvalidUnion(errors) => {
            // Name the alternative that came closest: the one with the fewest problems.
            if let Some(first) = errors.iter().min_by_key(|option| option.len()).and_then(|option| option.first()) {
                let nested = describe_issue(first, root);
                problem = format!(
                    "{}; closest form: {}{}",
                    issue.message,
                    if nested.0 == "(arguments)" { String::new() } else { format!("{}: ", nested.0) },
                    nested.1
                );
            }
        }
        _ => {}
    }
    (field, js_slice(&problem, 300))
}

/// `invalidArgumentsError`: each wrong field, what it expected and a working call.
fn invalid_arguments_error(tool: &str, example: &str, issues: &[Issue], root: &Ty) -> ToolError {
    let described: Vec<(String, String)> = issues.iter().take(6).map(|issue| describe_issue(issue, root)).collect();
    let summary: Vec<String> = described.iter().map(|(field, problem)| format!("{field}: {problem}")).collect();
    let message = [
        format!("Invalid arguments for {tool}: {}.", summary.join("; ")),
        format!("Example: {example}."),
        "The tool input schema lists every accepted field.".to_string(),
    ]
    .join(" ");
    let listed: Vec<Value> = described.iter().map(|(field, problem)| json!({ "field": field, "problem": problem })).collect();
    ToolError::with_details("INVALID_ARGUMENTS", js_slice(&message, 1_500), json!({ "tool": tool, "issues": listed, "example": example }))
}

fn tool_example(tool: &str) -> &'static str {
    if tool == ANALYZE_TOOL { ANALYZE_EXAMPLE } else { INSPECT_EXAMPLE }
}

fn check_arguments(tool: &str, root: &Ty, args: &Value) -> Result<Value, ToolError> {
    let mut issues = Vec::new();
    let parsed = parse(root, Some(args), &[], &mut issues);
    if issues.is_empty() { Ok(parsed) } else { Err(invalid_arguments_error(tool, tool_example(tool), &issues, root)) }
}

/// The inspect request with every default applied (the arguments are normalized first).
fn inspect_input(arguments: &Value) -> Result<Map<String, Value>, ToolError> {
    let normalized = normalize_probability_arguments(arguments);
    match check_arguments(INSPECT_TOOL, &inspect_ty(), &normalized)? {
        Value::Object(map) => Ok(map),
        _ => Ok(Map::new()),
    }
}

/// `splitProbabilityAnalyzeRequest`: the analysis kind and that analysis's own request with every
/// default applied.
fn analyze_input(arguments: &Value) -> Result<(String, Map<String, Value>), ToolError> {
    let normalized = normalize_probability_arguments(arguments);
    let root = analyze_ty();
    let Value::Object(mut shaped) = check_arguments(ANALYZE_TOOL, &root, &normalized)? else { return Ok((String::new(), Map::new())) };
    let analysis = shaped.remove("analysis").and_then(|analysis| analysis.as_str().map(str::to_string)).unwrap_or_default();
    let Some(variant) = analysis_variant(&analysis) else { return Ok((analysis, shaped)) };
    let mut issues = Vec::new();
    let parsed = parse(&variant, Some(&Value::Object(shaped)), &[], &mut issues);
    if !issues.is_empty() {
        return Err(invalid_arguments_error(ANALYZE_TOOL, ANALYZE_EXAMPLE, &issues, &root));
    }
    match parsed {
        Value::Object(request) => Ok((analysis, request)),
        _ => Ok((analysis, Map::new())),
    }
}

// ---------------------------------------------------------------------------------------------
// The entry point.

enum Parsed {
    Inspect(Map<String, Value>),
    Analyze(String, Map<String, Value>),
}

fn run(kind: &str, request: &Value) -> ToolResult<Map<String, Value>> {
    let arguments = request.get("arguments").cloned().unwrap_or_else(|| json!({}));
    // The arguments are checked before the workspace is read, as the server checked them before
    // it resolved the workspace.
    let parsed = match kind {
        "inspect" => Parsed::Inspect(inspect_input(&arguments)?),
        "analyze" => {
            let (analysis, input) = analyze_input(&arguments)?;
            Parsed::Analyze(analysis, input)
        }
        other => return Err(ToolError::new("INVALID_REQUEST", format!("unknown probability tool {other}"))),
    };
    let mut tool_request = Map::new();
    tool_request.insert("arguments".into(), arguments);
    if let Some(workspace) = request.get("workspace") {
        tool_request.insert("workspace".into(), workspace.clone());
    }
    let tool_request: ToolRequest =
        serde_json::from_value(Value::Object(tool_request)).map_err(|error| ToolError::new("INVALID_REQUEST", format!("invalid tool request: {error}")))?;
    let ctx = ToolCtx::from_request(&tool_request)?;
    match parsed {
        Parsed::Analyze(analysis, input) => analyze_probabilities(&ctx, &analysis, input),
        Parsed::Inspect(input) => inspect_probabilities(&ctx, &input),
    }
}

/// `tool.probability_inspect` (`kind` is `"inspect"`) and `tool.probability_analyze` (`"analyze"`):
/// the `OperationResult` object of the call, or the error with the TypeScript service's code.
pub fn run_tool(kind: &str, request: &Value) -> OpResponse {
    match run(kind, request) {
        Ok(result) => OpResponse::ok(Value::Object(result)),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analysis_with_candidates(candidates: Value) -> Value {
        json!({
            "status": "complete",
            "operation": "evaluate",
            "analysisId": "a1",
            "metadata": { "gameVersionVerification": { "status": "workspace_verified" }, "sourceRevision": "r", "sourceHash": "h", "scenarioHash": "s", "cacheKey": "c" },
            "adapter": { "id": "decision_ai_will_do" },
            "scenarios": [{ "id": "base", "poolComplete": true, "candidates": candidates }],
            "diagnostics": [],
            "unresolved": [],
            "resources": [],
        })
    }

    #[test]
    fn rounds_like_math_round() {
        assert_eq!(rounded(Some(0.1234567), 6), json!(0.123457));
        assert_eq!(rounded(Some(2.5), 0), json!(3));
        assert_eq!(rounded(Some(-2.5), 0), json!(-2));
        assert_eq!(rounded(Some(-0.0000001), 6), json!(0));
        assert_eq!(rounded(Some(1.005), 2), json!(1));
        assert_eq!(rounded(Some(0.49999999999999994), 0), json!(0));
        assert_eq!(rounded(None, 6), Value::Null);
        assert_eq!(rounded(Some(f64::INFINITY), 6), Value::Null);
        assert_eq!(rounded(Some(12.0), 6), json!(12));
    }

    #[test]
    fn ranks_candidates_by_probability_then_weight_then_id() {
        let result = analysis_with_candidates(json!([
            { "id": "b", "eligibility": "true", "rawValue": { "value": 2.0 }, "conditionalProbability": 0.25 },
            { "id": "a", "eligibility": "true", "rawValue": { "value": 2.0 }, "conditionalProbability": 0.25 },
            { "id": "top", "eligibility": "true", "rawValue": { "value": 1.0 }, "conditionalProbability": 0.5 },
            { "id": "unknown", "eligibility": "unresolved", "rawInterval": { "min": 1.0, "max": 3.0 }, "conditionalProbability": null },
            { "id": "heavy", "eligibility": "true", "rawValue": { "value": 9.0 } },
        ]));
        let ranking = inline_ranking(&result);
        assert_eq!(ranking.len(), 1);
        let ids: Vec<&str> = ranking[0]["candidates"].as_array().unwrap().iter().map(|candidate| candidate["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["top", "a", "b", "heavy", "unknown"]);
        assert_eq!(ranking[0]["candidates"][4]["weightRange"], json!([1, 3]));
        assert_eq!(ranking[0]["candidates"][4]["probability"], Value::Null);
        assert_eq!(ranking[0]["candidates"][0]["weight"], json!(1));
        assert!(ranking[0].get("omittedCandidates").is_none());
        assert_eq!(ranking[0]["poolComplete"], json!(true));
    }

    #[test]
    fn omits_candidates_beyond_the_inline_limit() {
        let candidates: Vec<Value> = (0..15).map(|index| json!({ "id": format!("c{index:02}"), "eligibility": "true", "rawValue": { "value": 1.0 }, "conditionalProbability": 0.1, "effectiveMtthDays": 12.3456 })).collect();
        let ranking = inline_ranking(&analysis_with_candidates(Value::Array(candidates)));
        assert_eq!(ranking[0]["candidates"].as_array().unwrap().len(), 12);
        assert_eq!(ranking[0]["omittedCandidates"], json!(3));
        assert_eq!(ranking[0]["candidates"][0]["mtthDays"], json!(12.35));
    }

    #[test]
    fn lists_missing_inputs_sorted_and_without_constants() {
        let result = json!({ "unresolved": [
            { "code": "VALUE_UNRESOLVED", "path": "variable.b" },
            { "code": "VALUE_UNRESOLVED", "path": "@const" },
            { "code": "VALUE_UNRESOLVED", "path": "constant:x" },
            { "code": "OTHER", "path": "ignored" },
            { "code": "OTHER", "details": { "scenarioInput": "has_war" } },
            { "code": "VALUE_UNRESOLVED", "path": "variable.b" },
            { "code": "VALUE_UNRESOLVED", "path": "variable.a" },
        ] });
        assert_eq!(missing_inputs(&result), vec!["has_war", "variable.a", "variable.b"]);
        let many: Vec<Value> = (0..20).map(|index| json!({ "code": "VALUE_UNRESOLVED", "path": format!("p{index:02}") })).collect();
        assert_eq!(missing_inputs(&json!({ "unresolved": many })).len(), 16);
    }

    #[test]
    fn orders_comparison_changes_by_effect() {
        let result = json!({ "comparison": { "scenarioChanges": [
            { "scenarioId": "s", "candidateId": "b", "probabilityDelta": 0.1, "rawDelta": 1.0 },
            { "scenarioId": "s", "candidateId": "a", "probabilityDelta": -0.3, "eligibilityChange": { "before": "true", "after": "false" } },
            { "scenarioId": "s", "candidateId": "c", "probabilityDelta": 0.1, "rawDelta": 2.0 },
        ] } });
        let changes = inline_comparison(&result);
        let ids: Vec<&str> = changes.iter().map(|change| change["candidateId"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["a", "c", "b"]);
        assert_eq!(changes[0]["eligibility"], json!("true->false"));
        assert_eq!(changes[0]["probabilityDelta"], json!(-0.3));
        assert!(changes[0].get("weightDelta").is_none());
        assert_eq!(changes[1]["weightDelta"], json!(2));
    }

    #[test]
    fn selects_the_result_code_by_status() {
        let mut result = analysis_with_candidates(json!([]));
        assert_eq!(probability_analysis_service_result("w", &result)["code"], json!("PROBABILITY_ANALYZED"));
        result["status"] = json!("partial");
        assert_eq!(probability_analysis_service_result("w", &result)["code"], json!("PROBABILITY_ANALYZED_PARTIAL"));
        result["status"] = json!("blocked");
        let blocked = probability_analysis_service_result("w", &result);
        assert_eq!(blocked["code"], json!("PROBABILITY_ANALYZED_PARTIAL"));
        assert_eq!(blocked["validation"]["passed"], json!(false));
        result["status"] = json!("stale");
        assert_eq!(probability_analysis_service_result("w", &result)["code"], json!("PROBABILITY_ANALYSIS_STALE"));
        result["diagnostics"] = json!([{ "code": "PROBABILITY_SCENARIO_STALE" }]);
        let stale = probability_analysis_service_result("w", &result);
        assert_eq!(stale["code"], json!("PROBABILITY_SCENARIO_STALE"));
        assert_eq!(stale["diagnostics"].as_array().unwrap().len(), 1);
        assert_eq!(stale["validation"]["checks"][0]["message"], json!("0 unresolved or bounded analysis item(s) are explicit"));
    }

    #[test]
    fn summarizes_an_analysis() {
        let mut result = analysis_with_candidates(json!([
            { "id": "a", "eligibility": "true" },
            { "id": "b", "eligibility": "false" },
            { "id": "c", "eligibility": "unresolved" },
        ]));
        result["resources"] = json!([{ "mimeType": "image/png" }, { "mimeType": "text/html" }]);
        result["sweep"] = json!({ "points": [1, 2] });
        result["metadata"]["samples"] = json!(500);
        let data = probability_analysis_data(&result);
        assert_eq!(data["candidates"], json!(3));
        assert_eq!(data["eligibleCandidates"], json!(1));
        assert_eq!(data["excludedCandidates"], json!(1));
        assert_eq!(data["unresolvedCandidates"], json!(1));
        assert_eq!(data["visualResources"], json!(1));
        assert_eq!(data["sweepPoints"], json!(2));
        assert_eq!(data["samples"], json!(500));
        assert_eq!(data["gameBuild"], json!("workspace_verified"));
        assert_eq!(data["analysisStatus"], json!("complete"));
        assert!(data.get("scopePools").is_none());
        assert!(data.get("changes").is_none());
    }

    fn valid_manifest() -> Value {
        json!({
            "id": "pool",
            "selection": { "mode": "categorical_weighted", "cadence": "daily" },
            "candidates": [{ "id": "a", "weight": 1 }],
            "transitions": [],
        })
    }

    fn analyze(arguments: Value) -> Result<(String, Map<String, Value>), ToolError> {
        analyze_input(&arguments)
    }

    const SOURCE: &str = "common/decisions/my_decisions.txt";

    #[test]
    fn applies_the_sweep_defaults() {
        let (analysis, request) =
            analyze(json!({ "analysis": "sweep", "source": SOURCE, "scenarioSet": [{ "state": {} }], "sweep": { "paths": ["variable.pressure"] } })).unwrap();
        assert_eq!(analysis, "sweep");
        assert_eq!(request["sweep"], json!({ "paths": ["variable.pressure"], "steps": 25, "pairwise": false, "findRankReversals": true }));
        assert_eq!(request["source"], json!({ "path": SOURCE }));
        assert_eq!(request["workspaceId"], json!("current"));
        assert_eq!(request["scenarioSet"]["id"], json!("scenarios"));
        assert_eq!(request["scenarioSet"]["schemaVersion"], json!("1.0"));
        assert_eq!(request["scenarioSet"]["scenarios"][0]["id"], json!("scenario-1"));
        assert!(!request.contains_key("analysis"));
    }

    #[test]
    fn applies_the_simulate_defaults() {
        let (_, request) =
            analyze(json!({ "analysis": "simulate", "source": { "identifier": "my_decision" }, "scenarioSet": [{ "name": "war", "state": {} }] })).unwrap();
        assert_eq!(request["samples"], json!(100_000));
        assert_eq!(request["seed"], json!(1));
        assert_eq!(request["confidenceLevel"], json!(0.95));
        assert_eq!(request["samplingMethod"], json!("latin_hypercube"));
        assert_eq!(request["scenarioSet"]["scenarios"][0]["id"], json!("war"));
        let (_, explicit) = analyze(json!({ "analysis": "simulate", "source": SOURCE, "scenarioSet": [{ "state": {} }], "samples": 200, "seed": -5, "samplingMethod": "pseudo_random" })).unwrap();
        assert_eq!(explicit["samples"], json!(200));
        assert_eq!(explicit["seed"], json!(-5));
        assert_eq!(explicit["samplingMethod"], json!("pseudo_random"));
    }

    #[test]
    fn applies_the_sequence_and_render_defaults() {
        let manifest = json!({
            "id": "pool",
            "selection": { "mode": "categorical_weighted", "cadence": "daily" },
            "candidates": [{ "id": "a", "weight": 1 }],
            "transitions": [],
        });
        let (_, sequence) =
            analyze(json!({ "analysis": "sequence", "scenarioSet": [{ "state": {} }], "customPoolManifest": manifest, "horizonDays": 30 })).unwrap();
        assert_eq!(sequence["maxSteps"], json!(1_000));
        assert_eq!(sequence["samples"], json!(100_000));
        assert_eq!(sequence["seed"], json!(1));
        assert_eq!(sequence["confidenceLevel"], json!(0.95));
        assert_eq!(sequence["customPoolManifest"]["schemaVersion"], json!("1.0"));
        let (analysis, render) = analyze(json!({ "analysis": "render", "analysisId": "a1", "outputs": ["json", "ranking"], "filter": {} })).unwrap();
        assert_eq!(analysis, "render");
        assert_eq!(render["includeHtml"], json!(false));
        assert_eq!(render["filter"], json!({ "offset": 0, "limit": 10_000 }));
        assert_eq!(render["outputs"], json!(["json", "ranking"]));
    }

    #[test]
    fn refuses_a_field_the_analysis_does_not_use() {
        let manifest = json!({ "id": "pool", "selection": { "mode": "categorical_weighted", "cadence": "daily" }, "candidates": [{ "id": "a", "weight": 1 }], "transitions": [] });
        let error =
            analyze(json!({ "analysis": "sequence", "scenarioSet": [{ "state": {} }], "customPoolManifest": manifest, "horizonDays": 30, "refresh": true }))
                .unwrap_err();
        assert_eq!(error.code, "INVALID_ARGUMENTS");
        assert!(error.message.contains("(arguments): Unrecognized key: \"refresh\" (not used by analysis sequence)"), "{}", error.message);
        assert_eq!(error.details["tool"], json!("hoi4.probability_analyze"));
        assert_eq!(error.details["issues"][0]["field"], json!("(arguments)"));
        assert!(error.details["example"].as_str().unwrap().starts_with("{\"analysis\":\"sweep\""));
    }

    #[test]
    fn refuses_a_compare_without_both_sides() {
        let before = json!({ "path": SOURCE });
        let error = analyze(json!({ "analysis": "compare", "before": before, "scenarioSet": [{ "state": {} }] })).unwrap_err();
        assert!(error.message.contains("Source comparison requires before and after"), "{}", error.message);
        let both =
            analyze(json!({ "analysis": "compare", "before": before, "beforeManifest": valid_manifest(), "scenarioSet": [{ "state": {} }] })).unwrap_err();
        assert!(both.message.contains("Compare either before/after sources or beforeManifest/afterManifest"), "{}", both.message);
        let one_manifest = analyze(json!({ "analysis": "compare", "beforeManifest": valid_manifest(), "scenarioSet": [{ "state": {} }] })).unwrap_err();
        assert!(one_manifest.message.contains("Custom-pool comparison requires beforeManifest and afterManifest"), "{}", one_manifest.message);
        let ok =
            analyze(json!({ "analysis": "compare", "before": before, "after": { "inlineClausewitz": "a = b" }, "scenarioSet": [{ "state": {} }] })).unwrap();
        assert_eq!(ok.0, "compare");
    }

    #[test]
    fn refuses_unknown_top_level_fields_with_the_accepted_list() {
        let error = analyze(json!({ "analysis": "sweep", "bogus": 1 })).unwrap_err();
        assert!(error.message.contains("unknown field \"bogus\"") || error.message.contains("unknown field bogus"), "{}", error.message);
        assert!(error.message.contains("accepted fields: workspaceId, analysis, adapter"), "{}", error.message);
    }

    #[test]
    fn reports_out_of_range_and_wrong_type_values() {
        let error = analyze(json!({ "analysis": "simulate", "source": SOURCE, "scenarioSet": [{ "state": {} }], "samples": 5 })).unwrap_err();
        assert!(error.message.contains("samples: Too small: expected number to be >=100"), "{}", error.message);
        let wrong = analyze(json!({ "analysis": "simulate", "source": SOURCE, "scenarioSet": [{ "state": {} }], "samples": 100.5 })).unwrap_err();
        assert!(wrong.message.contains("samples: Invalid input: expected int, received number"), "{}", wrong.message);
        let missing = analyze(json!({ "analysis": "sweep", "source": SOURCE, "scenarioSet": [{ "state": {} }] })).unwrap_err();
        assert!(missing.message.contains("sweep: Invalid input: expected object, received undefined"), "{}", missing.message);
        let option = analyze(json!({ "analysis": "nothing" })).unwrap_err();
        assert!(option.message.contains("analysis: expected one of \"compare\", \"sweep\", \"simulate\", \"sequence\", \"render\""), "{}", option.message);
    }

    #[test]
    fn applies_the_inspect_shorthands_and_refusals() {
        let input = inspect_input(&json!({ "source": "events/my_events.txt", "candidatePool": "my.1" })).unwrap();
        assert_eq!(input["source"], json!({ "path": "events/my_events.txt" }));
        assert_eq!(input["candidatePool"], json!(["my.1"]));
        let by_path = inspect_input(&json!({ "path": "events/e.txt" })).unwrap();
        assert_eq!(by_path["source"], json!({ "path": "events/e.txt" }));
        assert!(!by_path.contains_key("path"));
        let error = inspect_input(&json!({ "adapter": "decision_ai_will_do" })).unwrap_err();
        assert!(error.message.contains("source: Name what to inspect"), "{}", error.message);
        assert!(error.details["example"].as_str().unwrap().contains("event_option_ai_chance"));
        let both = inspect_input(&json!({ "source": { "identifier": "x" }, "customPoolManifest": valid_manifest() })).unwrap_err();
        assert!(both.message.contains("Provide either source or customPoolManifest"), "{}", both.message);
        let adapter = inspect_input(&json!({ "customPoolManifest": { "id": "p", "selection": { "mode": "categorical_weighted", "cadence": "daily" }, "candidates": [{ "id": "a", "weight": 1 }], "transitions": [] }, "adapter": "random_list" })).unwrap_err();
        assert!(adapter.message.contains("adapter: customPoolManifest requires adapter custom_weighted_pool"), "{}", adapter.message);
    }

    #[test]
    fn checks_the_nested_schemas() {
        let error =
            inspect_input(&json!({ "source": { "path": "../escape.txt" }, "scenarioSet": [{ "id": "a", "state": { "x": { "no": 1 } } }] })).unwrap_err();
        assert!(error.message.contains("source.path: Parent path segments are forbidden"), "{}", error.message);
        assert!(error.message.contains("scenarioSet.scenarios.0.state.x:"), "{}", error.message);
        assert!(
            error.message.contains("closest form: Invalid input: expected string, received object") || error.message.contains("closest form"),
            "{}",
            error.message
        );
        let snapshot = inspect_input(&json!({ "source": { "snapshotPath": "a.txt" } })).unwrap_err();
        assert!(snapshot.message.contains("snapshotPath requires the logical source path and expectedSourceHash of the frozen bytes"), "{}", snapshot.message);
        let none = inspect_input(&json!({ "source": {} })).unwrap_err();
        assert!(none.message.contains("Source requires an identifier, path, inline Clausewitz source, or virtual patch"), "{}", none.message);
        let uncertain =
            inspect_input(&json!({ "scenarioSet": { "id": "s", "scenarios": [{ "id": "a", "state": {}, "uncertainInputs": [{ "path": "x" }] }] } }))
                .unwrap_err();
        assert!(
            uncertain.message.contains("Each uncertain input requires exactly one range, alternatives, distribution, or unresolved marker"),
            "{}",
            uncertain.message
        );
        let band =
            inspect_input(&json!({ "acceptanceBands": [{ "id": "b", "candidateId": "c", "metric": "conditional_probability", "min": 2 }] })).unwrap_err();
        assert!(band.message.contains("conditional_probability acceptance bounds must be between zero and one"), "{}", band.message);
    }

    #[test]
    fn checks_the_manifest_transition_targets() {
        let manifest = json!({
            "id": "p",
            "selection": { "mode": "categorical_weighted", "cadence": "daily" },
            "state": { "heat": 1 },
            "candidates": [{ "id": "a", "weight": 1, "category": "c1" }],
            "transitions": [{ "when": "true", "actions": [
                { "operation": "set", "target": "state.cold", "value": 1 },
                { "operation": "set", "target": "candidate.zzz" },
                { "operation": "set", "target": "category.other" },
                { "operation": "set", "target": "elsewhere" },
                { "operation": "set", "target": "state.heat" },
            ] }],
        });
        let error = inspect_input(&json!({ "customPoolManifest": manifest })).unwrap_err();
        for message in [
            "Transition target state.cold is not declared in state",
            "Transition target candidate.zzz names an unknown candidate",
            "Transition target category.other names an unknown category",
            "Transition target elsewhere is outside declared pool state",
        ] {
            assert!(error.message.contains(message) || error.details["issues"].to_string().contains(message), "{message}: {}", error.message);
        }
        assert_eq!(error.details["issues"][0]["field"], json!("customPoolManifest.transitions.0.actions.0.target"));
    }

    #[test]
    fn compares_ids_by_code_unit() {
        assert_eq!(compare_ids("a", "b"), Ordering::Less);
        assert_eq!(compare_ids("B", "a"), Ordering::Less);
        assert_eq!(compare_ids("\u{ffff}", "\u{10000}"), Ordering::Greater);
        assert_eq!(compare_ids("x", "x"), Ordering::Equal);
    }

    #[test]
    fn answers_a_refusal_for_a_missing_workspace() {
        let response = run_tool("inspect", &json!({ "id": 1, "op": "tool.probability_inspect", "arguments": { "candidatePool": ["my_decision"] } }));
        let error = response.result.unwrap_err();
        assert_eq!(error["code"], json!("WORKSPACE_REQUIRED"));
        let invalid = run_tool("analyze", &json!({ "arguments": { "analysis": "render" } }));
        assert_eq!(invalid.result.unwrap_err()["code"], json!("INVALID_ARGUMENTS"));
    }
}
