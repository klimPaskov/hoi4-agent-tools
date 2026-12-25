//! Evidence for an imported reference (ADR 0067): what each registered sheet supplied, the class
//! shares of the interpreted picture and how far the geography model's land agrees with it.
//! Disagreement above the threshold is an error diagnostic, which blocks the write but leaves the
//! preview and its evidence available.
//!
//! Ported from `src/hoi4_agent_tools/map/reference-import.ts` (`buildImportReport`,
//! `renderImportImages`, `buildImportArtifacts`), packet at5-map-refs.
//!
//! Differences that follow from the language, not from the rules:
//!
//! - `PACKAGE_VERSION` is the `tool_version` argument of [`build_import_artifacts`].
//! - `ArtifactWrite` is [`ArtifactWriteSpec`], the fields the TypeScript sets.
//! - The geography model of this crate has no `sites` yet, so the sites the report reads come in
//!   as [`ImportSite`]s (`geography.sites` of the TypeScript, with `onWater`, `lakeId` and `at`).
//! - The registered picture is lanczos3-resized with [`resize_rgb_lanczos3`], the kernel sharp
//!   uses for `fit: 'fill'`. See that function for how it differs from libvips.
//! - The PNGs are written by the `image` crate with filter none and the compression the
//!   TypeScript asks for. The bytes differ from sharp's, the pixels do not.

#![allow(clippy::needless_range_loop, clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::BTreeMap;

use hoi4_core::canonical::{canonical_json, compare_code_units};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::sheets::SheetCoverage;
use super::world::{
    ReferenceWorldRaster, REFERENCE_TERRAIN_NAMES, decode_reference_image, encode_png_rgb, js_round, resize_rgb_lanczos3,
};
use crate::model::MapError;
use crate::relief::geography::{GeoPoint, ResolvedGeography, ResolvedRiverEnd};
use crate::relief::land::{KindRasterOptions, rasterize_geography_kind};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportAgreementThresholds {
    /// Below this land intersection over union the write is blocked.
    pub min_land_iou: f64,
    /// Below this the agreement is reported as a warning.
    pub warn_land_iou: f64,
}

/// Conservative defaults: block only on a gross mismatch, warn on any visible one.
pub const DEFAULT_IMPORT_AGREEMENT: ImportAgreementThresholds =
    ImportAgreementThresholds { min_land_iou: 0.85, warn_land_iou: 0.95 };

const CELL: usize = 128;
const WORST_CELLS: usize = 12;
const FEATURE_LIMIT: usize = 64;
/// A point this many pixels from the drawing's coast still counts as on either side.
const COAST_TOLERANCE_PX: i64 = 3;

/// A grid cell of 128 pixels with disagreeing pixels.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorstCell {
    pub x: usize,
    pub y: usize,
    pub drawing_only: u64,
    pub model_only: u64,
}

/// A model feature the drawing places on the wrong surface.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImportFeatureIssue {
    pub id: String,
    pub kind: String,
    pub issue: String,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportAgreement {
    pub land_iou: f64,
    pub drawing_land_px: u64,
    pub model_land_px: u64,
    pub both_land_px: u64,
    pub drawing_only_land_px: u64,
    pub model_only_land_px: u64,
    pub thresholds: ImportAgreementThresholds,
    /// Grid cells of 128 pixels with the most disagreeing pixels, worst first.
    pub worst_cells: Vec<WorstCell>,
    /// Model features the drawing places on the wrong surface.
    pub features: Vec<ImportFeatureIssue>,
    pub feature_count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRegistrationReport {
    /// The `SheetCoverage` of each registered sheet, as JSON.
    pub sheets: Vec<Value>,
    pub uncovered_px: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportClasses {
    pub sea_px: u64,
    pub lake_px: u64,
    pub land_px: u64,
    pub terrain_px: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub operation_id: String,
    pub width: usize,
    pub height: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<ImportRegistrationReport>,
    pub classes: ImportClasses,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agreement: Option<ImportAgreement>,
}

/// A site of the geography model, as the report reads it (`geography.sites`).
#[derive(Clone, Debug, PartialEq)]
pub struct ImportSite {
    pub id: String,
    pub at: GeoPoint,
    pub on_water: bool,
    pub lake_id: Option<String>,
}

/// The registration of the imported picture: `registration` of the TypeScript input.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportRegistration {
    pub coverage: Vec<SheetCoverage>,
    pub uncovered: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImportThresholdOverrides {
    pub min_land_iou: Option<f64>,
    pub warn_land_iou: Option<f64>,
}

/// The input object of `buildImportReport`.
#[derive(Clone, Copy)]
pub struct ImportReportInput<'a> {
    pub operation_id: &'a str,
    pub surface: &'a ReferenceWorldRaster,
    pub seed: f64,
    pub registration: Option<&'a ImportRegistration>,
    pub geography: Option<&'a ResolvedGeography>,
    /// `geography.sites`; ignored without a geography.
    pub sites: &'a [ImportSite],
    pub thresholds: ImportThresholdOverrides,
}

pub struct ImportReportOutput {
    pub report: ImportReport,
    pub diagnostics: Vec<Diagnostic>,
}

fn surface_at(surface: &ReferenceWorldRaster, x: f64, y: f64) -> Option<u8> {
    let px = (x * surface.width as f64).floor();
    let py = (y * surface.height as f64).floor();
    if px < 0.0 || py < 0.0 || px >= surface.width as f64 || py >= surface.height as f64 {
        return None;
    }
    Some(surface.kind[py as usize * surface.width + px as usize])
}

/// True when some pixel within the coast tolerance of the point has the wanted surface.
fn near_surface(surface: &ReferenceWorldRaster, x: f64, y: f64, wanted: impl Fn(u8) -> bool) -> bool {
    let cx = (x * surface.width as f64).floor() as i64;
    let cy = (y * surface.height as f64).floor() as i64;
    for dy in -COAST_TOLERANCE_PX..=COAST_TOLERANCE_PX {
        for dx in -COAST_TOLERANCE_PX..=COAST_TOLERANCE_PX {
            let px = cx + dx;
            let py = cy + dy;
            if px < 0 || py < 0 || px >= surface.width as i64 || py >= surface.height as i64 {
                continue;
            }
            if wanted(surface.kind[py as usize * surface.width + px as usize]) {
                return true;
            }
        }
    }
    false
}

/// `Number(value.toFixed(4))` for a value of at least 0: JavaScript rounds the exact decimal
/// expansion half up, where Rust's `{:.4}` rounds half to even.
fn fixed_four(value: f64) -> f64 {
    let text = format!("{value:.40}");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, "0000"));
    let digits = fraction.as_bytes();
    let mut scaled: u64 = whole.parse::<u64>().unwrap_or(0) * 10_000 + fraction[..4].parse::<u64>().unwrap_or(0);
    if digits.get(4).is_some_and(|&digit| digit >= b'5') {
        scaled += 1;
    }
    scaled as f64 / 10_000.0
}

/// A number as a JavaScript template string writes it.
fn js_number(value: f64) -> String {
    canonical_json(&json!(value))
}

fn measure_agreement(
    surface: &ReferenceWorldRaster,
    geography: &ResolvedGeography,
    sites: &[ImportSite],
    seed: f64,
    thresholds: ImportAgreementThresholds,
) -> ImportAgreement {
    let (width, height) = (surface.width, surface.height);
    let model = rasterize_geography_kind(geography, &KindRasterOptions { width, height, seed });
    let columns = width.div_ceil(CELL);
    let rows = height.div_ceil(CELL);
    let mut drawing_only_cells = vec![0_u64; columns * rows];
    let mut model_only_cells = vec![0_u64; columns * rows];
    let mut drawing_land = 0_u64;
    let mut model_land = 0_u64;
    let mut both = 0_u64;
    for y in 0..height {
        for x in 0..width {
            let pixel = y * width + x;
            let drawn = surface.kind[pixel] == 1;
            let modelled = model[pixel] == 1;
            if drawn {
                drawing_land += 1;
            }
            if modelled {
                model_land += 1;
            }
            if drawn && modelled {
                both += 1;
            } else if drawn || modelled {
                let cell = (y / CELL) * columns + x / CELL;
                if drawn {
                    drawing_only_cells[cell] += 1;
                } else {
                    model_only_cells[cell] += 1;
                }
            }
        }
    }
    let union = drawing_land + model_land - both;
    let mut worst_cells: Vec<WorstCell> = (0..columns * rows)
        .map(|cell| WorstCell {
            x: (cell % columns) * CELL,
            y: (cell / columns) * CELL,
            drawing_only: drawing_only_cells[cell],
            model_only: model_only_cells[cell],
        })
        .filter(|cell| cell.drawing_only + cell.model_only > 0)
        .collect();
    // Stable, as `Array.prototype.sort` is: the worst first, then top to bottom, left to right.
    worst_cells.sort_by(|left, right| {
        (right.drawing_only + right.model_only)
            .cmp(&(left.drawing_only + left.model_only))
            .then(left.y.cmp(&right.y))
            .then(left.x.cmp(&right.x))
    });
    worst_cells.truncate(WORST_CELLS);
    let mut features: Vec<ImportFeatureIssue> = Vec::new();
    let is_land = |kind: u8| kind == 1;
    let is_water = |kind: u8| kind != 1;
    for site in sites {
        if site.on_water || site.lake_id.is_some() {
            continue;
        }
        if !near_surface(surface, site.at.x, site.at.y, is_land) {
            features.push(ImportFeatureIssue {
                id: site.id.clone(),
                kind: "site".to_string(),
                issue: "in the drawing\u{2019}s water".to_string(),
                x: site.at.x,
                y: site.at.y,
            });
        }
    }
    for volcano in &geography.volcanoes {
        if !near_surface(surface, volcano.at.x, volcano.at.y, is_land) {
            features.push(ImportFeatureIssue {
                id: volcano.id.clone(),
                kind: "volcano".to_string(),
                issue: "in the drawing\u{2019}s water".to_string(),
                x: volcano.at.x,
                y: volcano.at.y,
            });
        }
    }
    for river in &geography.rivers {
        if let ResolvedRiverEnd::Point { x, y } = &river.source {
            if surface_at(surface, *x, *y) != Some(1) {
                features.push(ImportFeatureIssue {
                    id: river.id.clone(),
                    kind: "river".to_string(),
                    issue: "source in the drawing\u{2019}s water".to_string(),
                    x: *x,
                    y: *y,
                });
            }
        }
        if let ResolvedRiverEnd::Point { x, y } = &river.mouth {
            if !near_surface(surface, *x, *y, is_water) {
                features.push(ImportFeatureIssue {
                    id: river.id.clone(),
                    kind: "river".to_string(),
                    issue: "mouth on the drawing\u{2019}s land".to_string(),
                    x: *x,
                    y: *y,
                });
            }
        }
    }
    features.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    let feature_count = features.len();
    features.truncate(FEATURE_LIMIT);
    ImportAgreement {
        land_iou: if union == 0 { 1.0 } else { fixed_four(both as f64 / union as f64) },
        drawing_land_px: drawing_land,
        model_land_px: model_land,
        both_land_px: both,
        drawing_only_land_px: drawing_land - both,
        model_only_land_px: model_land - both,
        thresholds,
        worst_cells,
        features,
        feature_count,
    }
}

fn details_of(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn map_diagnostic(code: &str, severity: Severity, operation_id: &str, message: String, details: Value) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Map, message);
    diagnostic.operation_id = Some(operation_id.to_string());
    diagnostic.details = details_of(details);
    diagnostic
}

pub fn build_import_report(input: &ImportReportInput<'_>) -> ImportReportOutput {
    let surface = input.surface;
    let operation_id = input.operation_id;
    let mut terrain_px: BTreeMap<String, u64> = BTreeMap::new();
    let mut sea = 0_u64;
    let mut lake = 0_u64;
    let mut land = 0_u64;
    for pixel in 0..surface.kind.len() {
        match surface.kind[pixel] {
            0 => sea += 1,
            2 => lake += 1,
            _ => {
                land += 1;
                let name = REFERENCE_TERRAIN_NAMES.get(usize::from(surface.terrain[pixel])).copied().unwrap_or("other");
                *terrain_px.entry(name.to_string()).or_insert(0) += 1;
            }
        }
    }
    let thresholds = ImportAgreementThresholds {
        min_land_iou: input.thresholds.min_land_iou.unwrap_or(DEFAULT_IMPORT_AGREEMENT.min_land_iou),
        warn_land_iou: input.thresholds.warn_land_iou.unwrap_or(DEFAULT_IMPORT_AGREEMENT.warn_land_iou),
    };
    let report = ImportReport {
        operation_id: operation_id.to_string(),
        width: surface.width,
        height: surface.height,
        registration: input.registration.map(|registration| ImportRegistrationReport {
            sheets: registration.coverage.iter().map(|sheet| serde_json::to_value(sheet).unwrap_or(Value::Null)).collect(),
            uncovered_px: registration.uncovered,
        }),
        classes: ImportClasses { sea_px: sea, lake_px: lake, land_px: land, terrain_px },
        agreement: input
            .geography
            .map(|geography| measure_agreement(surface, geography, input.sites, input.seed, thresholds)),
    };
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if let Some(registration) = input.registration {
        for sheet in &registration.coverage {
            if sheet.pixels == 0 {
                diagnostics.push(map_diagnostic(
                    "MAP_REFERENCE_SHEET_HIDDEN",
                    Severity::Warning,
                    operation_id,
                    format!(
                        "Sheet {} supplies no world pixel: higher-order sheets cover it or it lies outside the frame",
                        sheet.id
                    ),
                    json!({ "sheetId": sheet.id, "hiddenPx": sheet.hidden }),
                ));
            }
        }
    }
    if let Some(agreement) = &report.agreement {
        let severity = if agreement.land_iou < thresholds.min_land_iou {
            Severity::Error
        } else if agreement.land_iou < thresholds.warn_land_iou {
            Severity::Warning
        } else {
            Severity::Info
        };
        diagnostics.push(map_diagnostic(
            if severity == Severity::Error { "MAP_IMPORT_SOURCES_DISAGREE" } else { "MAP_IMPORT_SOURCES_AGREEMENT" },
            severity,
            operation_id,
            format!(
                "The geography model's land and the reference's land overlap with intersection over union {} (block below {}, warn below {}); {} pixels are land only in the reference and {} only in the model. map-import-report.json lists the worst areas and map-import-alignment.png draws both coasts.",
                js_number(agreement.land_iou),
                js_number(thresholds.min_land_iou),
                js_number(thresholds.warn_land_iou),
                agreement.drawing_only_land_px,
                agreement.model_only_land_px
            ),
            json!({
                "landIou": agreement.land_iou,
                "drawingOnlyLandPx": agreement.drawing_only_land_px,
                "modelOnlyLandPx": agreement.model_only_land_px,
                "worstCells": agreement.worst_cells.iter().take(3).collect::<Vec<_>>(),
            }),
        ));
        if agreement.feature_count > 0 {
            diagnostics.push(map_diagnostic(
                "MAP_IMPORT_FEATURE_SURFACE",
                Severity::Warning,
                operation_id,
                format!(
                    "{} model features lie on the wrong surface of the reference (a site or volcano in its water, a river source in water or mouth on land); see map-import-report.json",
                    agreement.feature_count
                ),
                json!({ "features": agreement.features.iter().take(8).collect::<Vec<_>>() }),
            ));
        }
    }
    ImportReportOutput { report, diagnostics }
}

const CLASS_COLOURS: [[u8; 3]; 9] = [
    [150, 200, 90],
    [40, 120, 50],
    [220, 205, 120],
    [140, 120, 110],
    [235, 240, 245],
    [150, 40, 30],
    [150, 120, 70],
    [80, 130, 110],
    [30, 90, 40],
];

/// The input object of `renderImportImages`.
#[derive(Clone, Copy)]
pub struct RenderImportInput<'a> {
    pub surface: &'a ReferenceWorldRaster,
    /// The registered picture, a PNG.
    pub registered: Option<&'a [u8]>,
    pub geography: Option<&'a ResolvedGeography>,
    pub seed: f64,
    pub max_side: usize,
}

/// The two PNG drawings: the classes, and the registered picture with both coasts.
pub struct ImportImages {
    pub classes: Vec<u8>,
    pub alignment: Vec<u8>,
}

fn land_at(kind: &[u8], width: usize, height: usize, x: usize, y: usize) -> bool {
    kind[y.min(height - 1) * width + x.min(width - 1)] == 1
}

fn coast_at(kind: &[u8], width: usize, height: usize, x: usize, y: usize, step: usize) -> bool {
    land_at(kind, width, height, x, y) != land_at(kind, width, height, x + step, y)
        || land_at(kind, width, height, x, y) != land_at(kind, width, height, x, y + step)
}

/// Offline review drawings of the import, at most `max_side` pixels per side: the classes, and the
/// registered picture with the reference coast in red and the model coast in yellow. They are
/// drawings of the tool's interpretation, never game images.
pub fn render_import_images(input: &RenderImportInput<'_>) -> Result<ImportImages, MapError> {
    let surface = input.surface;
    let (width, height) = (surface.width, surface.height);
    let scale = f64::min(1.0, input.max_side as f64 / width.max(height) as f64);
    let out_width = f64::max(1.0, js_round(width as f64 * scale)) as usize;
    let out_height = f64::max(1.0, js_round(height as f64 * scale)) as usize;
    let mut classes = vec![0_u8; out_width * out_height * 3];
    let mut alignment = vec![0_u8; out_width * out_height * 3];
    let registered: Option<Vec<u8>> = match input.registered {
        None => None,
        Some(bytes) => {
            // `sharp(png).resize(outWidth, outHeight, { fit: 'fill' }).removeAlpha().raw()`.
            let picture = decode_reference_image(bytes).map_err(|_| {
                MapError::plain("MAP_REFERENCE_IMAGE_BLOCKED", "The registered reference picture cannot be decoded")
            })?;
            Some(resize_rgb_lanczos3(&picture.data, picture.width, picture.height, out_width, out_height))
        }
    };
    let model: Option<Vec<u8>> =
        input.geography.map(|geography| rasterize_geography_kind(geography, &KindRasterOptions { width, height, seed: input.seed }));
    let step = f64::max(1.0, (1.0 / scale).ceil()) as usize;
    for oy in 0..out_height {
        for ox in 0..out_width {
            let x = (width - 1).min((ox as f64 / scale).floor() as usize);
            let y = (height - 1).min((oy as f64 / scale).floor() as usize);
            let pixel = y * width + x;
            let target = (oy * out_width + ox) * 3;
            let kind = surface.kind[pixel];
            let colour: [u8; 3] = match kind {
                0 => [30, 70, 160],
                2 => [70, 170, 230],
                _ => CLASS_COLOURS[usize::from(surface.terrain[pixel]).min(CLASS_COLOURS.len() - 1)],
            };
            classes[target..target + 3].copy_from_slice(&colour);
            let base: [u8; 3] = match &registered {
                Some(picture) => [picture[target], picture[target + 1], picture[target + 2]],
                None => colour,
            };
            for channel in 0..3 {
                alignment[target + channel] = js_round(f64::from(base[channel]) * 0.6) as u8;
            }
            if let Some(model) = &model {
                if coast_at(model, width, height, x, y, step) {
                    alignment[target..target + 3].copy_from_slice(&[255, 220, 0]);
                }
            }
            if coast_at(&surface.kind, width, height, x, y, step) {
                alignment[target..target + 3].copy_from_slice(&[255, 40, 40]);
            }
        }
    }
    Ok(ImportImages {
        classes: encode_png_rgb(&classes, out_width, out_height, true)?,
        alignment: encode_png_rgb(&alignment, out_width, out_height, true)?,
    })
}

/// One imported reference, prepared for its evidence artifacts.
#[derive(Clone, Debug)]
pub struct PreparedImport {
    pub report: ImportReport,
    pub surface: ReferenceWorldRaster,
    /// The registered picture, a PNG.
    pub registered: Option<Vec<u8>>,
    pub geography: Option<ResolvedGeography>,
    pub seed: f64,
    pub source_hashes: BTreeMap<String, String>,
}

const IMPORT_IMAGE_MAX_SIDE: usize = 2_048;

/// The fields of the TypeScript `ArtifactWrite` that the import sets (no `description`).
#[derive(Clone, Debug, PartialEq)]
pub struct ArtifactWriteSpec {
    pub name: String,
    pub mime_type: String,
    pub content: Vec<u8>,
    pub provenance: Value,
}

pub fn build_import_artifacts(
    prepared: &PreparedImport,
    ordinal: usize,
    tool_version: &str,
) -> Result<Vec<ArtifactWriteSpec>, MapError> {
    let suffix = if ordinal == 0 { String::new() } else { format!("-{}", ordinal + 1) };
    let images = render_import_images(&RenderImportInput {
        surface: &prepared.surface,
        registered: prepared.registered.as_deref(),
        geography: prepared.geography.as_ref(),
        seed: prepared.seed,
        max_side: IMPORT_IMAGE_MAX_SIDE,
    })?;
    let provenance = json!({
        "kind": "map-import",
        "toolVersion": tool_version,
        "schemaVersion": "map-import.v1",
        "sourceHashes": prepared.source_hashes,
        "renderProfile": { "offline": true, "maxSide": IMPORT_IMAGE_MAX_SIDE },
        "metadata": {
            "operationId": prepared.report.operation_id,
            "binding": "offline drawing of the interpreted reference and the geography model; not a game screenshot",
        },
    });
    let report = serde_json::to_value(&prepared.report)
        .map_err(|error| MapError::plain("MAP_IMPORT_REPORT_INVALID", format!("The import report cannot be written: {error}")))?;
    let mut writes = vec![
        ArtifactWriteSpec {
            name: format!("map-import-report{suffix}.json"),
            mime_type: "application/json".to_string(),
            content: format!("{}\n", canonical_json(&report)).into_bytes(),
            provenance: provenance.clone(),
        },
        ArtifactWriteSpec {
            name: format!("map-import-classes{suffix}.png"),
            mime_type: "image/png".to_string(),
            content: images.classes,
            provenance: provenance.clone(),
        },
        ArtifactWriteSpec {
            name: format!("map-import-alignment{suffix}.png"),
            mime_type: "image/png".to_string(),
            content: images.alignment,
            provenance: provenance.clone(),
        },
    ];
    if let Some(registered) = &prepared.registered {
        writes.push(ArtifactWriteSpec {
            name: format!("map-import-registration{suffix}.png"),
            mime_type: "image/png".to_string(),
            content: registered.clone(),
            provenance,
        });
    }
    Ok(writes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::references::world::{InferredCountry, ReferenceBounds};
    use crate::relief::geography::{GeographyFrame, ResolvedVolcano};

    /// A raster of 256 x 128 whose left half is land with plains and whose right half is sea.
    fn surface(width: usize, height: usize) -> ReferenceWorldRaster {
        let mut kind = vec![0_u8; width * height];
        for y in 0..height {
            for x in 0..width / 2 {
                kind[y * width + x] = 1;
            }
        }
        ReferenceWorldRaster {
            width,
            height,
            source_width: width,
            source_height: height,
            reference_bounds: ReferenceBounds { x: 0, y: 0, width, height },
            terrain: vec![0; width * height],
            elevation: vec![0.0; width * height],
            moisture: vec![0.0; width * height],
            rivers: Vec::new(),
            country: vec![0; width * height],
            inferred_countries: Vec::<InferredCountry>::new(),
            impassable: None,
            diagnostics: Vec::new(),
            kind,
        }
    }

    fn empty_geography(width: usize, height: usize) -> ResolvedGeography {
        ResolvedGeography::empty(GeographyFrame { width, height })
    }

    fn volcano(id: &str, x: f64, y: f64) -> ResolvedVolcano {
        serde_json::from_value(json!({
            "id": id, "kind": "volcano", "tags": [], "at": { "x": x, "y": y },
            "radius": 0.02, "peak": 0.5, "crater": 0.3, "active": true,
        }))
        .expect("a volcano of the model")
    }

    fn input<'a>(
        surface: &'a ReferenceWorldRaster,
        geography: Option<&'a ResolvedGeography>,
        sites: &'a [ImportSite],
        thresholds: ImportThresholdOverrides,
    ) -> ImportReportInput<'a> {
        ImportReportInput { operation_id: "world", surface, seed: 1.0, registration: None, geography, sites, thresholds }
    }

    #[test]
    fn counts_classes_and_leaves_agreement_out_without_a_geography() {
        let surface = surface(256, 128);
        let built = build_import_report(&input(&surface, None, &[], ImportThresholdOverrides::default()));
        assert!(built.diagnostics.is_empty());
        assert!(built.report.agreement.is_none());
        assert!(built.report.registration.is_none());
        assert_eq!(built.report.classes.sea_px, 128 * 128);
        assert_eq!(built.report.classes.land_px, 128 * 128);
        assert_eq!(built.report.classes.lake_px, 0);
        assert_eq!(built.report.classes.terrain_px.get("plains"), Some(&(128 * 128)));
    }

    #[test]
    fn blocks_below_the_threshold_and_names_features_on_the_wrong_surface() {
        let surface = surface(256, 128);
        // The model has no land at all: every drawn land pixel is land only in the drawing.
        let mut geography = empty_geography(256, 128);
        geography.volcanoes.push(volcano("crater", 0.9, 0.5));
        let sites = [
            ImportSite { id: "drowned".to_string(), at: GeoPoint { x: 0.9, y: 0.1 }, on_water: false, lake_id: None },
            ImportSite { id: "harbour".to_string(), at: GeoPoint { x: 0.9, y: 0.2 }, on_water: true, lake_id: None },
            ImportSite { id: "lakeside".to_string(), at: GeoPoint { x: 0.9, y: 0.3 }, on_water: false, lake_id: Some("l".to_string()) },
            ImportSite { id: "inland".to_string(), at: GeoPoint { x: 0.2, y: 0.5 }, on_water: false, lake_id: None },
        ];
        let built = build_import_report(&input(&surface, Some(&geography), &sites, ImportThresholdOverrides::default()));
        let agreement = built.report.agreement.as_ref().unwrap();
        assert_eq!(agreement.land_iou, 0.0);
        assert_eq!(agreement.drawing_land_px, 128 * 128);
        assert_eq!(agreement.model_land_px, 0);
        assert_eq!(agreement.drawing_only_land_px, 128 * 128);
        assert_eq!(agreement.worst_cells.len(), 1);
        assert_eq!(agreement.worst_cells[0], WorstCell { x: 0, y: 0, drawing_only: 128 * 128, model_only: 0 });
        let ids: Vec<&str> = agreement.features.iter().map(|feature| feature.id.as_str()).collect();
        assert_eq!(ids, vec!["crater", "drowned"]);
        assert_eq!(agreement.feature_count, 2);
        let summary: Vec<(&str, Severity)> = built.diagnostics.iter().map(|d| (d.code.as_str(), d.severity)).collect();
        assert_eq!(
            summary,
            vec![("MAP_IMPORT_SOURCES_DISAGREE", Severity::Error), ("MAP_IMPORT_FEATURE_SURFACE", Severity::Warning)]
        );
        assert!(built.diagnostics[0].message.contains("intersection over union 0 (block below 0.85, warn below 0.95)"));
        assert_eq!(built.diagnostics[0].operation_id.as_deref(), Some("world"));
    }

    #[test]
    fn lenient_thresholds_report_an_agreement_note() {
        let surface = surface(256, 128);
        let geography = empty_geography(256, 128);
        let built = build_import_report(&input(
            &surface,
            Some(&geography),
            &[],
            ImportThresholdOverrides { min_land_iou: Some(0.0), warn_land_iou: Some(0.0) },
        ));
        assert_eq!(built.diagnostics[0].code, "MAP_IMPORT_SOURCES_AGREEMENT");
        assert_eq!(built.diagnostics[0].severity, Severity::Info);
        assert_eq!(built.diagnostics.len(), 1);
    }

    #[test]
    fn rounds_the_overlap_like_to_fixed() {
        assert_eq!(fixed_four(0.03125), 0.0313);
        assert_eq!(fixed_four(0.5), 0.5);
        assert_eq!(fixed_four(1.0), 1.0);
        assert_eq!(fixed_four(1.0 / 3.0), 0.3333);
        assert_eq!(fixed_four(2.0 / 3.0), 0.6667);
        assert_eq!(js_number(0.85), "0.85");
        assert_eq!(js_number(1.0), "1");
    }

    #[test]
    fn renders_two_pngs_no_larger_than_the_side_limit_and_writes_the_artifacts() {
        let surface = surface(256, 128);
        let geography = empty_geography(256, 128);
        let registered = encode_png_rgb(&vec![100_u8; 256 * 128 * 3], 256, 128, false).unwrap();
        let images = render_import_images(&RenderImportInput {
            surface: &surface,
            registered: Some(&registered),
            geography: Some(&geography),
            seed: 1.0,
            max_side: 64,
        })
        .unwrap();
        let classes = decode_reference_image(&images.classes).unwrap();
        let alignment = decode_reference_image(&images.alignment).unwrap();
        assert_eq!((classes.width, classes.height), (64, 32));
        assert_eq!((alignment.width, alignment.height), (64, 32));
        // Sea is the class colour, plains the first class colour.
        assert_eq!(&classes.data[(5 * 64 + 60) * 3..(5 * 64 + 60) * 3 + 3], &[30, 70, 160]);
        assert_eq!(&classes.data[(5 * 64 + 5) * 3..(5 * 64 + 5) * 3 + 3], &[150, 200, 90]);
        // Away from a coast the registered grey is darkened to 60 percent; the reference coast is red.
        assert_eq!(&alignment.data[(5 * 64 + 5) * 3..(5 * 64 + 5) * 3 + 3], &[60, 60, 60]);
        assert_eq!(&alignment.data[(5 * 64 + 31) * 3..(5 * 64 + 31) * 3 + 3], &[255, 40, 40]);

        let mut report_surface = surface;
        report_surface.diagnostics.clear();
        let built = build_import_report(&input(&report_surface, Some(&geography), &[], ImportThresholdOverrides::default()));
        let mut hashes = BTreeMap::new();
        hashes.insert("reference/map.png".to_string(), "ab".repeat(32));
        let prepared = PreparedImport {
            report: built.report,
            surface: report_surface,
            registered: Some(registered),
            geography: Some(geography),
            seed: 1.0,
            source_hashes: hashes,
        };
        let writes = build_import_artifacts(&prepared, 0, "5.0.0").unwrap();
        let names: Vec<&str> = writes.iter().map(|write| write.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "map-import-report.json",
                "map-import-classes.png",
                "map-import-alignment.png",
                "map-import-registration.png"
            ]
        );
        assert_eq!(writes[0].mime_type, "application/json");
        assert_eq!(writes[1].mime_type, "image/png");
        let text = String::from_utf8(writes[0].content.clone()).unwrap();
        assert!(text.ends_with("}\n"));
        assert!(text.starts_with("{\"agreement\":"));
        assert_eq!(writes[0].provenance["kind"], json!("map-import"));
        assert_eq!(writes[0].provenance["toolVersion"], json!("5.0.0"));
        assert_eq!(writes[0].provenance["schemaVersion"], json!("map-import.v1"));
        assert_eq!(writes[0].provenance["renderProfile"], json!({ "offline": true, "maxSide": 2048 }));
        let second = build_import_artifacts(&prepared, 1, "5.0.0").unwrap();
        assert_eq!(second[0].name, "map-import-report-2.json");
        assert_eq!(second[3].name, "map-import-registration-2.png");
    }
}
