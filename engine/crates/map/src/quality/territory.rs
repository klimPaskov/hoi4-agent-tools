//! Border quality of the proposed map for the operations that ask for it (ADR 0060, ADR 0059).
//!
//! Ported from `src/hoi4_agent_tools/map/territory-quality.ts`, commit `b55a8aad`. The operations
//! are `assign_territory`, `repartition_states` and `create_world`. The metric runs on the final
//! index, after every operation of the request, so it measures what would be written. `report`
//! adds diagnostics; `enforce` also blocks the write when a layer misses its targets.
//!
//! The write packet turns each operation's border-quality settings into a
//! [`TerritoryQualityRequest`]; this module knows no write type.

use std::collections::BTreeMap;

use hoi4_core::canonical::canonical_json;
use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::border::{
    BorderLayerReport, BorderLayerStatus, BorderQualityOptions, BorderQualityReport, BorderTargetCheck, BorderTargets, border_quality_diagnostics,
    border_targets_for_layer, check_border_targets, describe_failures, js_string, measure_border_naturalness,
};
use super::input::{BorderQualityScope, PixelBox, SkippedInput, border_quality_input_from_index};
use crate::model::{MapError, MapIndex};

/// `BorderQualityMode` without `off`: an operation that measures nothing makes no request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QualityMode {
    Report,
    Enforce,
}

/// One operation's border quality request (`Request` of the TypeScript module).
#[derive(Clone, Debug)]
pub struct TerritoryQualityRequest {
    pub operation_id: String,
    /// The operation's kind, for example `assign_territory` or `create_world`.
    pub kind: String,
    pub mode: QualityMode,
    pub layers: Vec<String>,
    /// `borderTargets` of the operation.
    pub overrides: Option<BorderTargets>,
    /// The layers that must pass in `enforce`.
    pub enforced: Vec<String>,
    /// Where to measure; `None` for the whole map.
    pub scope: Option<BorderQualityScope>,
}

/// `MapOperationBlocker`.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QualityBlocker {
    pub code: String,
    pub message: String,
    pub operation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LayerVerdict {
    pub layer: String,
    pub mode: QualityMode,
    pub targets: BorderTargets,
    pub check: BorderTargetCheck,
    pub report: BorderLayerReport,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OperationQuality {
    pub operation_id: String,
    pub kind: String,
    pub layers: Vec<LayerVerdict>,
}

#[derive(Clone, Debug)]
pub struct TerritoryQuality {
    pub diagnostics: Vec<Diagnostic>,
    pub blockers: Vec<QualityBlocker>,
    pub operations: Vec<OperationQuality>,
    /// The layers measured, in full, for the artifact.
    pub report: Option<BorderQualityReport>,
    pub skipped_inputs: Vec<SkippedInput>,
}

/// `targetsFor`: the layer's review targets with the operation's overrides on top.
pub fn targets_for(layer: &str, overrides: Option<&BorderTargets>) -> BorderTargets {
    let mut targets = border_targets_for_layer(layer);
    if let Some(overrides) = overrides {
        if overrides.min_enrichment.is_some() {
            targets.min_enrichment = overrides.min_enrichment;
        }
        if overrides.max_straightness.is_some() {
            targets.max_straightness = overrides.max_straightness;
        }
        if overrides.min_natural_share.is_some() {
            targets.min_natural_share = overrides.min_natural_share;
        }
    }
    targets
}

fn map_diagnostic(code: &str, severity: Severity, message: String, operation_id: &str, details: Option<Value>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Map, message);
    diagnostic.operation_id = Some(operation_id.to_string());
    if let Some(Value::Object(map)) = details {
        diagnostic.details = Some(map);
    }
    diagnostic
}

fn scope_value(scope: &BorderQualityScope) -> Value {
    let mut map = Map::new();
    if let Some(owners) = &scope.owners {
        map.insert("owners".into(), json!(owners));
    }
    if let Some(ids) = &scope.state_ids {
        map.insert("stateIds".into(), json!(ids));
    }
    if let Some(b) = &scope.box_ {
        map.insert("box".into(), json!(PixelBox { x: b.x, y: b.y, width: b.width, height: b.height }));
    }
    Value::Object(map)
}

fn or_na(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| v.to_string())
}

/// `evaluateTerritoryQuality`: measures the final index for the operations that asked for
/// border quality: once for the whole map and once more for each distinct scope.
pub fn evaluate_territory_quality(final_index: &MapIndex, asked: &[TerritoryQualityRequest]) -> Result<Option<TerritoryQuality>, MapError> {
    if asked.is_empty() {
        return Ok(None);
    }
    // Groups by scope, in the code-unit order of the scope's canonical text ('' sorts first).
    let mut groups: BTreeMap<Vec<u16>, Vec<&TerritoryQualityRequest>> = BTreeMap::new();
    for request in asked {
        let key = request.scope.as_ref().map_or_else(String::new, |scope| canonical_json(&scope_value(scope)));
        groups.entry(key.encode_utf16().collect()).or_default().push(request);
    }
    let mut results: Vec<TerritoryQuality> = Vec::new();
    for requests in groups.values() {
        results.push(evaluate_requests(final_index, requests));
    }
    let report = results.first().and_then(|r| r.report.clone());
    let skipped_inputs = results.first().map(|r| r.skipped_inputs.clone()).unwrap_or_default();
    Ok(Some(TerritoryQuality {
        diagnostics: results.iter().flat_map(|r| r.diagnostics.clone()).collect(),
        blockers: results.iter().flat_map(|r| r.blockers.clone()).collect(),
        operations: results.iter().flat_map(|r| r.operations.clone()).collect(),
        report,
        skipped_inputs,
    }))
}

/// `evaluateRequests`: measures the final index once, for requests that share one scope.
fn evaluate_requests(final_index: &MapIndex, asked: &[&TerritoryQualityRequest]) -> TerritoryQuality {
    let scope = asked[0].scope.as_ref();
    let wanted: std::collections::HashSet<&str> = asked.iter().flat_map(|r| r.layers.iter().map(String::as_str)).collect();
    let measured = border_quality_input_from_index(final_index, scope).and_then(|mut from_index| {
        let skipped = std::mem::take(&mut from_index.skipped);
        from_index.input.layers.retain(|layer| wanted.contains(layer.name.as_str()));
        let result = measure_border_naturalness(&from_index.input, &BorderQualityOptions::default())?;
        Ok((result.report, skipped))
    });
    let (report, skipped) = match measured {
        Ok(found) => found,
        Err(error) => {
            let mut blockers = Vec::new();
            let mut diagnostics = Vec::new();
            for request in asked {
                let text = format!("Border quality could not be measured ({}): {}", error.code, error.message);
                if request.mode == QualityMode::Enforce {
                    blockers.push(QualityBlocker {
                        code: "MAP_BORDER_QUALITY_UNAVAILABLE".into(),
                        message: text.clone(),
                        operation_id: request.operation_id.clone(),
                        details: None,
                    });
                }
                diagnostics.push(map_diagnostic(
                    "MAP_BORDER_QUALITY_UNAVAILABLE",
                    if request.mode == QualityMode::Enforce { Severity::Blocker } else { Severity::Warning },
                    text,
                    &request.operation_id,
                    None,
                ));
            }
            return TerritoryQuality { diagnostics, blockers, operations: Vec::new(), report: None, skipped_inputs: Vec::new() };
        }
    };
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut blockers: Vec<QualityBlocker> = Vec::new();
    let mut operations: Vec<OperationQuality> = Vec::new();
    let layer_reports: BTreeMap<&str, &BorderLayerReport> = report.layers.iter().map(|layer| (layer.layer.as_str(), layer)).collect();
    let inputs_missing: Vec<Diagnostic> = border_quality_diagnostics(&BorderQualityReport { layers: Vec::new(), ..report.clone() }, None)
        .into_iter()
        .filter(|d| d.code == "MAP_BORDER_INPUT_MISSING")
        .collect();
    for request in asked {
        let mut verdicts: Vec<LayerVerdict> = Vec::new();
        for layer in &request.layers {
            let Some(layer_report) = layer_reports.get(layer.as_str()) else { continue };
            let targets = targets_for(layer, request.overrides.as_ref());
            let check = check_border_targets(layer_report, &targets);
            verdicts.push(LayerVerdict { layer: layer.clone(), mode: request.mode, targets, check: check.clone(), report: (*layer_report).clone() });
            let judged = layer_report.status == BorderLayerStatus::Ok;
            let enforced_here = request.mode == QualityMode::Enforce && request.enforced.contains(layer);
            if enforced_here && judged && !check.passed {
                let worst = layer_report.worst_runs.first();
                let longest = match worst {
                    None => "no long artificial run".to_string(),
                    Some(run) => format!(
                        "the longest artificial run is {} pixels between {} and {} near ({}, {})",
                        run.edges, run.sides[0], run.sides[1], run.from.x, run.from.y
                    ),
                };
                let message = format!(
                    "The {layer} borders look artificial: {}. Natural share {}; {longest}. Move seeds or blocked/forced land, or lower the targets with borderTargets, or use borderQuality \"report\".",
                    describe_failures(&check),
                    js_string(layer_report.natural.share)
                );
                let code = if request.kind == "create_world" { "MAP_WORLD_BORDER_ARTIFICIAL" } else { "MAP_TERRITORY_BORDER_ARTIFICIAL" };
                let details = json!({ "layer": layer, "failures": check.failures, "worstRun": worst });
                blockers.push(QualityBlocker {
                    code: code.into(),
                    message: message.clone(),
                    operation_id: request.operation_id.clone(),
                    details: Some(details.clone()),
                });
                diagnostics.push(map_diagnostic(code, Severity::Blocker, message, &request.operation_id, Some(details)));
                continue;
            }
            if !judged {
                let not_meaningful = layer_report.status == BorderLayerStatus::NotMeaningful;
                diagnostics.push(map_diagnostic(
                    if not_meaningful { "MAP_BORDER_NOT_MEANINGFUL" } else { "MAP_BORDER_NOT_JUDGED" },
                    Severity::Info,
                    format!(
                        "The {layer} border naturalness was not judged ({}): {}",
                        layer_report.status.as_str(),
                        if not_meaningful { "the map has too few rivers, slopes or shores to align to" } else { "there are too few borders" }
                    ),
                    &request.operation_id,
                    Some(json!({ "layer": layer, "status": layer_report.status, "baseRate": layer_report.barrier.base_rate })),
                ));
                continue;
            }
            let single = BorderQualityReport {
                layers: vec![(*layer_report).clone()],
                targets: Map::from_iter([(layer.clone(), serde_json::to_value(targets).unwrap_or(Value::Null))]),
                ..report.clone()
            };
            for mut diagnostic in border_quality_diagnostics(&single, Some(&targets)) {
                if diagnostic.code == "MAP_BORDER_ARTIFICIAL_REVIEW" {
                    diagnostic.operation_id = Some(request.operation_id.clone());
                    diagnostics.push(diagnostic);
                }
            }
        }
        let summary = verdicts
            .iter()
            .map(|v| {
                let straight = v.report.straightness.fraction.map_or_else(String::new, |fraction| format!(", straight {fraction}"));
                format!(
                    "{} enrichment {}, natural share {}{straight} ({} the targets)",
                    v.layer,
                    or_na(v.report.barrier.enrichment),
                    or_na(v.report.natural.share),
                    if v.check.passed { "meets" } else { "misses" }
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let mut details = Map::new();
        details.insert(
            "layers".into(),
            Value::Array(
                verdicts
                    .iter()
                    .map(|v| {
                        json!({
                            "layer": v.layer,
                            "status": v.report.status,
                            "enrichment": v.report.barrier.enrichment,
                            "alignment": v.report.barrier.alignment,
                            "baseRate": v.report.barrier.base_rate,
                            "naturalShare": v.report.natural.share,
                            "straightFraction": v.report.straightness.fraction,
                            "passed": v.check.passed,
                            "targets": v.targets,
                        })
                    })
                    .collect(),
            ),
        );
        if let Some(scope) = scope {
            details.insert("scope".into(), scope_value(scope));
            details.insert("scopePixels".into(), json!(report.scope_pixels));
        }
        operations.push(OperationQuality { operation_id: request.operation_id.clone(), kind: request.kind.clone(), layers: verdicts });
        diagnostics.push(map_diagnostic(
            "MAP_BORDER_QUALITY_MEASURED",
            Severity::Info,
            format!("Border naturalness of the proposed map{}: {summary}", if scope.is_some() { " inside the scope" } else { "" }),
            &request.operation_id,
            Some(Value::Object(details)),
        ));
    }
    diagnostics.extend(inputs_missing.into_iter().take(1));
    TerritoryQuality { diagnostics, blockers, operations, report: Some(report), skipped_inputs: skipped }
}

/// `territoryArtifactContent`: the complete territory report written as
/// `map-territory-report.json`. `reports` are the operations' reports, each with its
/// `operationId`.
pub fn territory_artifact_content(reports: &[Value], quality: Option<&TerritoryQuality>) -> Value {
    let by_operation: BTreeMap<&str, &OperationQuality> =
        quality.map(|q| q.operations.iter().map(|o| (o.operation_id.as_str(), o)).collect()).unwrap_or_default();
    let reports: Vec<Value> = reports
        .iter()
        .map(|report| {
            let found = report["operationId"].as_str().and_then(|id| by_operation.get(id));
            match found {
                None => report.clone(),
                Some(found) => {
                    let mut copy = report.clone();
                    if let Some(map) = copy.as_object_mut() {
                        map.insert("quality".into(), serde_json::to_value(found).unwrap_or(Value::Null));
                    }
                    copy
                }
            }
        })
        .collect();
    let mut content = json!({ "schemaVersion": 1, "reports": reports, "skippedInputs": quality.map_or_else(Vec::new, |q| q.skipped_inputs.clone()) });
    if let Some(report) = quality.and_then(|q| q.report.as_ref()) {
        content["borderQuality"] = serde_json::to_value(report).unwrap_or(Value::Null);
    }
    content
}

/// What `territoryAssignmentContent` reads of a territory report.
#[derive(Clone, Debug, Default)]
pub struct TerritoryReportSummary {
    pub changed: Vec<i64>,
    pub created: Vec<i64>,
    pub removed: Vec<i64>,
    /// `stats.countries[].tag`.
    pub country_tags: Vec<String>,
}

/// `territoryAssignmentContent`: the compact result of the territory operations as
/// `map-territory-assignment.json`: who owns which provinces and which provinces make each new or
/// changed state, without the whole map.
pub fn territory_assignment_content(reports: &[TerritoryReportSummary], final_index: &MapIndex) -> Value {
    let mut touched: std::collections::BTreeSet<i64> = Default::default();
    let mut removed: std::collections::BTreeSet<i64> = Default::default();
    // The report lists are capped, so every state of an assigned country counts as well.
    let mut tags: std::collections::BTreeSet<&str> = Default::default();
    for report in reports {
        touched.extend(report.changed.iter().chain(report.created.iter()).copied());
        removed.extend(report.removed.iter().copied());
        tags.extend(report.country_tags.iter().map(String::as_str));
    }
    for state in &final_index.states {
        if state.owner.as_deref().is_some_and(|owner| tags.contains(owner)) {
            touched.insert(state.id);
        }
    }
    let mut owners: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut states: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut sorted: Vec<&crate::parse::records::StateRecord> = final_index.states.iter().collect();
    sorted.sort_by_key(|state| state.id);
    for state in sorted {
        if !touched.contains(&state.id) {
            continue;
        }
        let mut provinces = state.provinces.clone();
        provinces.sort_unstable();
        states.insert(state.id, provinces.clone());
        owners.entry(state.owner.clone().unwrap_or_default()).or_default().extend(provinces);
    }
    for list in owners.values_mut() {
        list.sort_unstable();
    }
    json!({
        "schemaVersion": 1,
        "owners": owners,
        "states": states.iter().map(|(id, provinces)| (id.to_string(), provinces)).collect::<BTreeMap<_, _>>(),
        "removedStates": removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_replace_only_the_targets_they_name() {
        let overrides = BorderTargets { max_straightness: Some(0.3), ..Default::default() };
        let targets = targets_for("state", Some(&overrides));
        assert_eq!(targets.min_enrichment, Some(1.6));
        assert_eq!(targets.max_straightness, Some(0.3));
        assert_eq!(targets.min_natural_share, None);
        assert_eq!(targets_for("province", None).max_straightness, None);
    }
}
