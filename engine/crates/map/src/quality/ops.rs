//! Engine operations of the quality module: `map.border_quality`, `map.natural_lands` and
//! `map.allocate`.
//!
//! They exist for the parity scripts and for callers that hold files, not a [`MapIndex`]: each
//! request carries the same `files` list as `map.validate` (with the bytes in the payload) and
//! answers with a JSON payload (`{format:'json'}` in the header). The tool operations of the map
//! crate call the functions of [`super::inspect`] directly instead.

use hoi4_core::canonical::sha256_hex;
use hoi4_core::ops::OpResponse;
use serde::Deserialize;
use serde_json::{Value, json};

use super::allocation::allocate_map_identifiers;
use super::border::{BorderQualityOptions, BorderTargets};
use super::input::{border_quality_scope_from_value, measure_index_border_naturalness, summarize_border_quality};
use super::lands::{NaturalLandsOptions, natural_lands_from_index, summarize_natural_lands};
use super::paint::paint_border_quality;
use super::territory::{QualityMode, TerritoryQualityRequest, evaluate_territory_quality};
use crate::model::{MapError, MapIndex, SourceRoots};
use crate::{FileEntry, invalid, scanned_files};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QualityRequest {
    files: Vec<FileEntry>,
    #[serde(default)]
    source_roots: Option<SourceRoots>,
    /// `qualityScope`.
    #[serde(default)]
    scope: Option<Value>,
    /// `BorderQualityOptions` of the measurement.
    #[serde(default)]
    options: Option<Value>,
    /// `landOptions`.
    #[serde(default)]
    land_options: Option<Value>,
    /// Allocation requests.
    #[serde(default)]
    requests: Vec<Value>,
    /// Also paint the overlay and report its hash.
    #[serde(default)]
    overlay: bool,
}

fn parse(request: &Value) -> Result<QualityRequest, MapError> {
    let mut request = request.clone();
    if let Some(fields) = request.as_object_mut() {
        for framing in ["id", "op", "payload"] {
            fields.remove(framing);
        }
    }
    serde_json::from_value(request).map_err(|e| invalid(format!("invalid quality request: {e}")))
}

fn index_of(request: &QualityRequest, payload: &[u8]) -> Result<MapIndex, MapError> {
    let (files, _) = scanned_files(&request.files, payload)?;
    MapIndex::build(files, request.source_roots.clone().unwrap_or_default())
}

/// `BorderQualityOptions` from a request object (camelCase keys).
pub fn border_quality_options_from_value(value: &Value) -> BorderQualityOptions {
    let number = |key: &str| value.get(key).and_then(Value::as_f64);
    BorderQualityOptions {
        river_max_index: number("riverMaxIndex"),
        river_radius: number("riverRadius"),
        slope_gradient: number("slopeGradient"),
        slope_radius: number("slopeRadius"),
        lake_radius: number("lakeRadius"),
        terrain_radius: number("terrainRadius"),
        extra_radius: number("extraRadius"),
        sample_stride: number("sampleStride"),
        window_radius: number("windowRadius"),
        straight_rms_px: number("straightRmsPx"),
        min_window_edges: number("minWindowEdges"),
        simplify_tolerance: number("simplifyTolerance"),
        long_run_px: number("longRunPx"),
        worst_run_limit: number("worstRunLimit"),
        min_run_edges: number("minRunEdges"),
        natural_gap_edges: number("naturalGapEdges"),
        min_border_edges: number("minBorderEdges"),
        min_base_rate: number("minBaseRate"),
        max_edges: number("maxEdges"),
        collect_paint: false,
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, MapError> {
    serde_json::to_value(value).map_err(|e| invalid(e.to_string()))
}

/// `map.border_quality`: `{ report, summary, skippedInputs, overlay? }`.
pub fn border_quality_op(request: &Value, payload: &[u8]) -> Result<Value, MapError> {
    let request = parse(request)?;
    let index = index_of(&request, payload)?;
    let options = request.options.as_ref().map(border_quality_options_from_value).unwrap_or_default();
    let scope = request.scope.as_ref().map(border_quality_scope_from_value);
    let (measured, skipped) = measure_index_border_naturalness(&index, &options, scope.as_ref())?;
    let mut answer = json!({
        "report": to_value(&measured.report)?,
        "summary": summarize_border_quality(&measured.report, &skipped),
        "skippedInputs": to_value(&skipped)?,
    });
    if request.overlay {
        answer["overlay"] = overlay_summary(&index)?;
    }
    Ok(answer)
}

/// The overlay painted on a black canvas of the map size: the pixel count and its hash.
fn overlay_summary(index: &MapIndex) -> Result<Value, MapError> {
    let raster = index
        .raster
        .as_ref()
        .ok_or_else(|| MapError::plain("MAP_BORDER_QUALITY_RASTER_MISSING", "Border quality needs a valid province bitmap and definitions"))?;
    let (width, height) = (raster.width() as usize, raster.height() as usize);
    let mut canvas = vec![0u8; width * height * 3];
    let mut painted = 0u64;
    paint_border_quality(index, &mut |x, y, color| {
        if x < width && y < height {
            canvas[(y * width + x) * 3..(y * width + x) * 3 + 3].copy_from_slice(&color);
            painted += 1;
        }
    })?;
    Ok(json!({ "width": width, "height": height, "paintCalls": painted, "sha256": sha256_hex(&canvas) }))
}

/// `map.natural_lands`: `{ result, summary, skippedInputs }`.
pub fn natural_lands_op(request: &Value, payload: &[u8]) -> Result<Value, MapError> {
    let request = parse(request)?;
    let index = index_of(&request, payload)?;
    let options = request.land_options.as_ref().map(NaturalLandsOptions::from_value).unwrap_or_default();
    let (result, skipped) = natural_lands_from_index(&index, &options)?;
    Ok(json!({ "result": to_value(&result)?, "summary": summarize_natural_lands(&result, &skipped), "skippedInputs": to_value(&skipped)? }))
}

/// `map.allocate`: one answer per request, `{ allocation }` or `{ error }`, in request order.
pub fn allocate_op(request: &Value, payload: &[u8]) -> Result<Value, MapError> {
    let request = parse(request)?;
    let index = index_of(&request, payload)?;
    let mut answers = Vec::with_capacity(request.requests.len());
    for asked in &request.requests {
        answers.push(match allocate_map_identifiers(&index, asked) {
            Ok(allocation) => json!({ "allocation": to_value(&allocation)? }),
            Err(error) => json!({ "error": error.to_json() }),
        });
    }
    Ok(json!({ "answers": answers }))
}

/// The answer rides in the payload, so a large report never meets the header limit.
pub fn payload_response(result: Result<Value, MapError>) -> OpResponse {
    match result {
        Ok(answer) => OpResponse::ok_with_payload(json!({ "format": "json" }), serde_json::to_vec(&answer).unwrap_or_default()),
        Err(error) => OpResponse { result: Err(error.to_json()), payload: Vec::new() },
    }
}

/// A territory quality request from a request object: `operationId`, `kind`, `mode` (`report` or
/// `enforce`), `layers`, `enforced`, and optional `overrides` and `scope`.
fn territory_request_from_value(value: &Value) -> Result<TerritoryQualityRequest, MapError> {
    let text = |key: &str| value[key].as_str().map(str::to_string).ok_or_else(|| invalid(format!("a territory quality request needs {key}")));
    let list =
        |key: &str| value[key].as_array().map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
    let mode = match value["mode"].as_str() {
        Some("report") => QualityMode::Report,
        Some("enforce") => QualityMode::Enforce,
        _ => return Err(invalid("a territory quality request's mode is report or enforce")),
    };
    let overrides = value.get("overrides").filter(|o| o.is_object()).map(|o| BorderTargets {
        min_enrichment: o["minEnrichment"].as_f64(),
        max_straightness: o["maxStraightness"].as_f64(),
        min_natural_share: o["minNaturalShare"].as_f64(),
    });
    Ok(TerritoryQualityRequest {
        operation_id: text("operationId")?,
        kind: text("kind")?,
        mode,
        layers: list("layers"),
        overrides,
        enforced: list("enforced"),
        scope: value.get("scope").filter(|s| s.is_object()).map(border_quality_scope_from_value),
    })
}

/// `map.territory_quality`: `{ diagnostics, blockers, operations, report, skippedInputs }`, or
/// `null` when no request asks for a measurement.
pub fn territory_quality_op(request: &Value, payload: &[u8]) -> Result<Value, MapError> {
    let request = parse(request)?;
    let index = index_of(&request, payload)?;
    let asked = request.requests.iter().map(territory_request_from_value).collect::<Result<Vec<_>, _>>()?;
    let Some(quality) = evaluate_territory_quality(&index, &asked)? else { return Ok(Value::Null) };
    Ok(json!({
        "diagnostics": to_value(&quality.diagnostics)?,
        "blockers": to_value(&quality.blockers)?,
        "operations": to_value(&quality.operations)?,
        "report": to_value(&quality.report)?,
        "skippedInputs": to_value(&quality.skipped_inputs)?,
    }))
}
