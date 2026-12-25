//! The quality, lands and allocation parts of `hoi4.map_inspect`.
//!
//! Ported from `src/hoi4_agent_tools/map/tool-operations.ts` (`mapInspect`), commit `b55a8aad`.
//! The inspect tool of the map crate calls these functions where the TypeScript tool calls
//! `measureIndexBorderNaturalness`, `naturalLandsFromIndex` and `allocateMapIdentifiersAsync`: an
//! error that only says "this map cannot be measured" becomes a warning diagnostic, every other
//! error is returned to the caller.

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde_json::{Map, Value, json};

use super::allocation::allocate_map_identifiers;
use super::border::{BorderQualityOptions, border_quality_diagnostics};
use super::input::{SkippedInput, border_quality_scope_from_value, measure_index_border_naturalness, summarize_border_quality};
use super::lands::{NaturalLandsOptions, natural_lands_from_index, summarize_natural_lands};
use crate::model::{MapError, MapIndex};

/// What `hoi4.map_inspect` reports of border quality.
#[derive(Debug, Default)]
pub struct BorderQualityInspect {
    /// The full report, for the artifact; `None` when the map cannot be measured.
    pub report: Option<Value>,
    /// The inline summary.
    pub summary: Option<Value>,
    pub skipped_inputs: Vec<Value>,
    /// The review diagnostics, or one `MAP_BORDER_QUALITY_UNAVAILABLE` warning.
    pub diagnostics: Vec<Diagnostic>,
}

/// What `hoi4.map_inspect` reports of natural lands.
#[derive(Debug, Default)]
pub struct NaturalLandsInspect {
    /// The full result, for the artifact.
    pub result: Option<Value>,
    pub summary: Option<Value>,
    pub skipped_inputs: Vec<Value>,
    /// One `MAP_NATURAL_LANDS_UNAVAILABLE` warning when the lands cannot be computed.
    pub diagnostics: Vec<Diagnostic>,
}

fn unavailable(code: &str, message: String, error: &MapError) -> Diagnostic {
    let mut details = Map::new();
    details.insert("reason".into(), json!(error.code));
    if let Value::Object(extra) = &error.details {
        for (key, value) in extra {
            details.insert(key.clone(), value.clone());
        }
    }
    let mut diagnostic = Diagnostic::new(code, Severity::Warning, Category::Map, message);
    diagnostic.details = Some(details);
    diagnostic
}

fn skipped_values(skipped: &[SkippedInput]) -> Vec<Value> {
    skipped.iter().map(|s| json!(s)).collect()
}

/// The `quality: true` part: measures the borders of the scanned map, optionally within a scope
/// (`qualityScope` of the request).
pub fn inspect_border_quality(index: &MapIndex, scope: Option<&Value>) -> Result<BorderQualityInspect, MapError> {
    let scope = scope.map(border_quality_scope_from_value);
    match measure_index_border_naturalness(index, &BorderQualityOptions::default(), scope.as_ref()) {
        Ok((measured, skipped)) => {
            let report = measured.report;
            let summary = summarize_border_quality(&report, &skipped);
            let diagnostics = border_quality_diagnostics(&report, None);
            Ok(BorderQualityInspect {
                report: Some(serde_json::to_value(&report).map_err(|e| MapError::plain("MAP_ENGINE_REQUEST_INVALID", e.to_string()))?),
                summary: Some(summary),
                skipped_inputs: skipped_values(&skipped),
                diagnostics,
            })
        }
        Err(error) if error.code.starts_with("MAP_BORDER_QUALITY_") => Ok(BorderQualityInspect {
            diagnostics: vec![unavailable("MAP_BORDER_QUALITY_UNAVAILABLE", format!("Border naturalness could not be measured: {}", error.message), &error)],
            ..Default::default()
        }),
        Err(error) => Err(error),
    }
}

/// The `lands: true` part: cuts the land into natural lands (`landOptions` of the request).
pub fn inspect_natural_lands(index: &MapIndex, land_options: Option<&Value>) -> Result<NaturalLandsInspect, MapError> {
    let options = land_options.map(NaturalLandsOptions::from_value).unwrap_or_default();
    match natural_lands_from_index(index, &options) {
        Ok((result, skipped)) => {
            let summary = summarize_natural_lands(&result, &skipped);
            Ok(NaturalLandsInspect {
                result: Some(serde_json::to_value(&result).map_err(|e| MapError::plain("MAP_ENGINE_REQUEST_INVALID", e.to_string()))?),
                summary: Some(summary),
                skipped_inputs: skipped_values(&skipped),
                diagnostics: Vec::new(),
            })
        }
        Err(error)
            if matches!(error.code.as_str(), "MAP_NATURAL_LANDS_RASTER_MISSING" | "MAP_NATURAL_LANDS_INPUT_INVALID" | "MAP_BORDER_QUALITY_RASTER_MISSING") =>
        {
            Ok(NaturalLandsInspect {
                diagnostics: vec![unavailable("MAP_NATURAL_LANDS_UNAVAILABLE", format!("Natural lands could not be computed: {}", error.message), &error)],
                ..Default::default()
            })
        }
        Err(error) => Err(error),
    }
}

/// `allocationPreviews`: one `{ request, allocation }` per request, in request order. The first
/// refused request ends the preview with its error, as in the TypeScript tool.
pub fn allocation_previews(index: &MapIndex, requests: &[Value]) -> Result<Vec<Value>, MapError> {
    let mut previews = Vec::with_capacity(requests.len());
    for request in requests {
        let allocation = allocate_map_identifiers(index, request)?;
        previews.push(json!({ "request": request, "allocation": allocation }));
    }
    Ok(previews)
}

/// `map-border-quality.<revision>.json`: `None` when the map was not measured. `source_hashes` is
/// the complete source hash list of the inspected revision.
pub fn border_quality_artifact(revision: &str, inspect: &BorderQualityInspect, source_hashes: &Value) -> Option<Value> {
    let report = inspect.report.as_ref()?;
    Some(json!({
        "schemaVersion": 1,
        "revision": revision,
        "report": report,
        "skippedInputs": inspect.skipped_inputs,
        "sourceHashes": source_hashes,
    }))
}

/// `map-natural-lands.<revision>.json`: `None` when the lands were not computed.
pub fn natural_lands_artifact(revision: &str, inspect: &NaturalLandsInspect, source_hashes: &Value) -> Option<Value> {
    let result = inspect.result.as_ref()?;
    let mut content = Map::new();
    content.insert("revision".into(), json!(revision));
    if let Value::Object(fields) = result {
        for (key, value) in fields {
            content.insert(key.clone(), value.clone());
        }
    }
    content.insert("skippedInputs".into(), json!(inspect.skipped_inputs));
    content.insert("sourceHashes".into(), source_hashes.clone());
    Some(Value::Object(content))
}
