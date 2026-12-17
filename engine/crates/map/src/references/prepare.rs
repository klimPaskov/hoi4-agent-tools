//! Reference preparation: bounded, authorized sources in, a `PreparedReferenceWorld` out.
//!
//! Ported from `src/hoi4_agent_tools/map/reference-preparation.ts` (`prepareReferenceWorld`,
//! `loadSheetsDocument`), packet at5-map-refs.
//!
//! Three things the TypeScript takes from other modules come in through small types here, so this
//! file does not depend on packets that are still moving:
//!
//! - Workspace reading (`readReferenceImageSource`, `readWorkspaceJsonSource`, the workspace id,
//!   the principal and the abort signal) is [`ReferenceSourceReader`]. An implementation owns the
//!   resolver, the workspace and the principal, as the TypeScript passes them on every call.
//! - `CreateWorldOperation` is [`CreateWorldReferenceOperation`], the fields this file reads
//!   (`reference`, `width`, `height`, `seed`, `countries`), and `PreparedReferenceWorld` is
//!   [`PreparedReferenceWorld`] with `WorldCountry` as [`ReferenceCountry`] (tag, name, color and
//!   every other field passed through untouched).
//! - Text recognition is an [`OcrEngine`], handed to `extract_reference_labels`.
//!
//! The extraction of the world and the reading of the labels are plain functions in the public
//! entry point. [`prepare_reference_world_with`] takes them as arguments, as the TypeScript test
//! mocks the two modules, so the bridge can be tested with synthetic rasters.

#![allow(clippy::needless_range_loop, clippy::too_many_arguments, clippy::type_complexity, clippy::collapsible_if)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use hoi4_core::files::ScannedFile;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::labels::{OcrEngine, ReferenceLabel, ReferenceLabelResult, extract_reference_labels};
use super::sheets::{
    Affine, Frame, PictureInfo, REFERENCE_SHEETS_SOURCE_MAX_BYTES, ReferenceSheetsDocument, Sampling, SheetCoverage,
    SheetIssue, WarpOptions, WarpPicture, WarpedSheets, parse_reference_sheets_document, register_sheets, sheet_affine,
    sheet_working_size, warp_sheets,
};
use super::world::{
    PaletteMatch, RawReferenceImage, ReferenceAnnotation, ReferenceBounds, ReferenceFit, ReferenceImageInput,
    ReferenceMode, ReferencePaletteEntry, ReferencePoint, ReferenceWorldLayers, ReferenceWorldOptions,
    ReferenceWorldRaster, RgbColor, WORKING_IMAGE_PIXEL_LIMIT, decode_reference_image_limited, encode_png_rgb,
    extract_reference_world, js_round, resize_rgb_lanczos3,
};
use crate::model::MapError;

/// `ReferenceSourceEvidence`, `Omit<ScannedFile, 'bytes'>`: the `bytes` of the file stay empty.
pub type ReferenceSourceEvidence = ScannedFile;

/// How the reader reduces a picture too large for analysis (`ReferenceWorkingSize.kernel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkingKernel {
    Nearest,
    Area,
}

/// `ReferenceWorkingSize`. `size` takes the original width and height and answers the working
/// size; the working copy is never enlarged.
pub struct ReferenceWorkingSize<'a> {
    pub size: &'a dyn Fn(usize, usize) -> (usize, usize),
    pub kernel: WorkingKernel,
}

/// `ReferenceImageSource`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReferenceImageSource {
    /// Identity and hash always describe the original file; it is never buffered in full.
    pub source: ReferenceSourceEvidence,
    /// Bounded working PNG used for analysis and previews.
    pub bytes: Vec<u8>,
    pub original_width: usize,
    pub original_height: usize,
    pub working_width: usize,
    pub working_height: usize,
}

/// The error codes and the label of `readWorkspaceJsonSource`.
#[derive(Clone, Copy, Debug)]
pub struct JsonSourceCodes {
    pub path_invalid: &'static str,
    pub too_large: &'static str,
    pub json_invalid: &'static str,
    pub label: &'static str,
}

/// The result of `readWorkspaceJsonSource`: the parsed value and the evidence of the file.
#[derive(Clone, Debug)]
pub struct JsonSource {
    pub value: Value,
    pub evidence: ReferenceSourceEvidence,
}

/// The authorized reading of workspace sources: the calls of `prepareReferenceWorld` into the
/// resolver. The workspace id, the principal and the abort signal belong to the implementation.
pub trait ReferenceSourceReader {
    /// `readReferenceImageSource(resolver, workspaceId, relativePath, principal, signal, working)`.
    fn read_image(
        &self,
        relative_path: &str,
        working: Option<&ReferenceWorkingSize<'_>>,
    ) -> Result<ReferenceImageSource, MapError>;

    /// `readWorkspaceJsonSource(resolver, workspaceId, relativePath, maxBytes, codes, principal, signal)`.
    fn read_json(&self, relative_path: &str, max_bytes: usize, codes: &JsonSourceCodes) -> Result<JsonSource, MapError>;

    /// `signal?.throwIfAborted()`: an error when the request was cancelled.
    fn check_cancelled(&self) -> Result<(), MapError> {
        Ok(())
    }
}

/// `reference.fit` of the operation: `contain` (default) or `frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceInputFit {
    Contain,
    Frame,
}

/// The `kind` of a reviewed label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceLabelKind {
    State,
    Country,
    City,
    Sea,
    Region,
    Mountain,
    Geography,
}

/// An entry of `reference.labels`: a reviewed label in normalized source coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReferenceLabelInput {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub kind: ReferenceLabelKind,
}

/// An entry of `reference.cities`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceCityInput {
    pub name: String,
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_tag: Option<String>,
}

/// `WorldReferenceInput`: the fields the preparation reads. `agreement` is read by the import
/// report, not here.
#[derive(Clone, Debug)]
pub struct WorldReferenceInput {
    pub image_path: String,
    pub political_image_path: Option<String>,
    pub terrain_image_path: Option<String>,
    pub height_image_path: Option<String>,
    pub mode: Option<ReferenceMode>,
    pub crop: Option<ReferenceBounds>,
    pub ignore_masks: Option<Vec<Vec<ReferencePoint>>>,
    pub annotations: Option<Vec<ReferenceAnnotation>>,
    pub river_annotations: Option<Vec<Vec<ReferencePoint>>>,
    pub palette: Option<Vec<ReferencePaletteEntry>>,
    pub coast_detail: Option<f64>,
    pub palette_match: Option<PaletteMatch>,
    pub sheets: Option<ReferenceSheetsDocument>,
    pub sheets_path: Option<String>,
    pub fit: Option<ReferenceInputFit>,
    pub labels: Option<Vec<ReferenceLabelInput>>,
    pub cities: Option<Vec<ReferenceCityInput>>,
}

impl WorldReferenceInput {
    /// A reference naming only its picture.
    pub fn new(image_path: impl Into<String>) -> Self {
        Self {
            image_path: image_path.into(),
            political_image_path: None,
            terrain_image_path: None,
            height_image_path: None,
            mode: None,
            crop: None,
            ignore_masks: None,
            annotations: None,
            river_annotations: None,
            palette: None,
            coast_detail: None,
            palette_match: None,
            sheets: None,
            sheets_path: None,
            fit: None,
            labels: None,
            cities: None,
        }
    }
}

/// `WorldCountry`: the tag, the name and the colour this file reads; every other field (adjective,
/// share, ideology) is carried in `extra` and comes out unchanged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReferenceCountry {
    pub tag: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<RgbColor>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `operation.countries`: a list of countries, or the workspace's own countries (placed from
/// their own points, so the picture's colours are unused).
#[derive(Clone, Debug, PartialEq)]
pub enum ReferenceCountries {
    List(Vec<ReferenceCountry>),
    Workspace,
}

/// The fields of `CreateWorldOperation` that `prepareReferenceWorld` reads.
#[derive(Clone, Debug)]
pub struct CreateWorldReferenceOperation {
    pub reference: Option<WorldReferenceInput>,
    pub width: Option<usize>,
    pub height: Option<usize>,
    pub seed: Option<i64>,
    pub countries: Option<ReferenceCountries>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedCity {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub country_tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedLabel {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub kind: ReferenceLabelKind,
}

/// `PreparedReferenceWorld`.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedReferenceWorld {
    pub surface: ReferenceWorldRaster,
    pub countries: Vec<ReferenceCountry>,
    pub cities: Vec<PreparedCity>,
    pub labels: Vec<PreparedLabel>,
    pub diagnostics: Vec<String>,
}

/// `Pick<WarpedSheets, 'coverage' | 'uncovered' | 'width' | 'height'>`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReferenceRegistration {
    pub coverage: Vec<SheetCoverage>,
    pub uncovered: usize,
    pub width: usize,
    pub height: usize,
}

/// `LoadedReferenceWorld`.
#[derive(Clone, Debug)]
pub struct LoadedReferenceWorld {
    pub prepared: PreparedReferenceWorld,
    pub images: Vec<ReferenceImageSource>,
    /// Other source files read for the reference (a sheet document): read dependencies.
    pub documents: Vec<ReferenceSourceEvidence>,
    /// The registered picture in the world frame, reduced for previews (a PNG), when sheets were used.
    pub preview_bytes: Option<Vec<u8>>,
    /// Coverage of each registered sheet, when sheets were used.
    pub registration: Option<ReferenceRegistration>,
}

const PREVIEW_MAX_SIDE: usize = 3_072;

/// `extractReferenceWorld` as the bridge calls it.
pub type ExtractWorldFn<'f> = dyn Fn(ReferenceImageInput<'_>, &ReferenceWorldOptions, &ReferenceWorldLayers<'_>) -> Result<ReferenceWorldRaster, MapError>
    + 'f;
/// `extractReferenceLabels` as the bridge calls it (the OCR engine already bound).
pub type ExtractLabelsFn<'f> = dyn Fn(&[u8]) -> Result<ReferenceLabelResult, MapError> + 'f;

static NAME_EXCLUDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?-u:\b)(?:map|world|sea|ocean|bay|strait|channel|flow|belt|signature|north|south|east|west|compass)(?-u:\b)",
    )
    .expect("the name filter is a valid pattern")
});
static LABEL_EXCLUDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)(?:map|world|signature|compass|north|south|east|west|flow|belt)(?-u:\b)")
        .expect("the label filter is a valid pattern")
});
static SEA_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)(?:sea|ocean|bay|strait|channel)(?-u:\b)").expect("the sea filter is a valid pattern")
});
static MOUNTAIN_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?-u:\b)(?:mountain|mountains|range)(?-u:\b)").expect("the mountain filter is a valid pattern")
});

fn sheets_invalid(issues: &[SheetIssue]) -> MapError {
    let path = |issue: &SheetIssue| issue.path.join(".");
    let summary: Vec<String> = issues
        .iter()
        .take(3)
        .map(|issue| {
            let at = path(issue);
            format!("{}: {}", if at.is_empty() { "(root)" } else { at.as_str() }, issue.message)
        })
        .collect();
    MapError::new(
        "MAP_REFERENCE_SHEETS_INVALID",
        format!("Sheet document does not match reference-sheets version 1: {}", summary.join("; ")),
        json!({
            "issues": issues.iter().take(20).map(|issue| json!({ "path": path(issue), "message": issue.message })).collect::<Vec<_>>(),
        }),
    )
}

fn load_image(
    reader: &dyn ReferenceSourceReader,
    path: &str,
    working: Option<&ReferenceWorkingSize<'_>>,
    images: &mut Vec<ReferenceImageSource>,
) -> Result<usize, MapError> {
    let image = reader.read_image(path, working)?;
    images.push(image);
    Ok(images.len() - 1)
}

/// `(index + 1).toString(36).toUpperCase().padStart(2, '0')` behind an `X`.
fn generated_tag(index: usize) -> String {
    let mut value = index + 1;
    let mut digits: Vec<char> = Vec::new();
    while value > 0 {
        digits.push(char::from_digit((value % 36) as u32, 36).unwrap_or('0').to_ascii_uppercase());
        value /= 36;
    }
    digits.reverse();
    let text: String = digits.into_iter().collect();
    format!("X{text:0>2}")
}

/// The registered picture reduced to at most 3,072 pixels a side, never enlarged, as a PNG:
/// `sharp(raw).resize({ width, height, fit: 'inside', withoutEnlargement: true }).png()`.
fn preview_png(picture: &RawReferenceImage) -> Result<Vec<u8>, MapError> {
    let shrink = f64::max(picture.width as f64 / PREVIEW_MAX_SIDE as f64, picture.height as f64 / PREVIEW_MAX_SIDE as f64);
    if shrink <= 1.0 {
        return encode_png_rgb(&picture.data, picture.width, picture.height, false);
    }
    let width = f64::max(1.0, js_round(picture.width as f64 / shrink)) as usize;
    let height = f64::max(1.0, js_round(picture.height as f64 / shrink)) as usize;
    let data = resize_rgb_lanczos3(&picture.data, picture.width, picture.height, width, height);
    encode_png_rgb(&data, width, height, false)
}

struct NamedPoint {
    name: String,
    x: f64,
    y: f64,
}

struct CityInput {
    name: String,
    x: f64,
    y: f64,
    country_tag: Option<String>,
}

/// Analyze only bounded, authorized sources; the transaction retains the original source hashes.
pub fn prepare_reference_world(
    reader: &dyn ReferenceSourceReader,
    ocr: Arc<dyn OcrEngine>,
    operation: &CreateWorldReferenceOperation,
) -> Result<LoadedReferenceWorld, MapError> {
    let labels_of = move |bytes: &[u8]| extract_reference_labels(bytes, Arc::clone(&ocr));
    prepare_reference_world_with(reader, operation, &extract_reference_world, &labels_of)
}

/// [`prepare_reference_world`] with the extraction of the world and the reading of the labels
/// supplied by the caller.
pub fn prepare_reference_world_with(
    reader: &dyn ReferenceSourceReader,
    operation: &CreateWorldReferenceOperation,
    extract: &ExtractWorldFn<'_>,
    labels_of: &ExtractLabelsFn<'_>,
) -> Result<LoadedReferenceWorld, MapError> {
    let reference = operation
        .reference
        .as_ref()
        .ok_or_else(|| MapError::plain("MAP_REFERENCE_REQUIRED", "Reference preparation requires imagePath"))?;

    // loadSheetsDocument: inline sheets, or a workspace file parsed against the schema.
    let mut sheets_evidence: Option<ReferenceSourceEvidence> = None;
    let mut parsed_document: Option<ReferenceSheetsDocument> = None;
    if reference.sheets.is_none() {
        if let Some(path) = &reference.sheets_path {
            let read = reader.read_json(
                path,
                REFERENCE_SHEETS_SOURCE_MAX_BYTES,
                &JsonSourceCodes {
                    path_invalid: "MAP_REFERENCE_SHEETS_PATH_INVALID",
                    too_large: "MAP_REFERENCE_SHEETS_TOO_LARGE",
                    json_invalid: "MAP_REFERENCE_SHEETS_JSON_INVALID",
                    label: "Sheet document",
                },
            )?;
            parsed_document = Some(parse_reference_sheets_document(&read.value).map_err(|issues| sheets_invalid(&issues))?);
            sheets_evidence = Some(read.evidence);
        }
    }
    let sheets_document: Option<&ReferenceSheetsDocument> = reference.sheets.as_ref().or(parsed_document.as_ref());
    let sheeted = sheets_document.is_some();
    let frame = reference.fit == Some(ReferenceInputFit::Frame) || sheeted;
    let exact = reference.palette_match == Some(PaletteMatch::Exact);
    if sheeted
        && (reference.crop.is_some()
            || reference.political_image_path.is_some()
            || reference.terrain_image_path.is_some()
            || reference.height_image_path.is_some())
    {
        return Err(MapError::plain(
            "MAP_REFERENCE_SHEETS_UNSUPPORTED",
            "A registered sheet picture cannot be combined with crop or aligned political, terrain or height pictures yet",
        ));
    }
    if frame && (operation.width.is_none() || operation.height.is_none()) {
        return Err(MapError::plain(
            "MAP_REFERENCE_FRAME_SIZE_REQUIRED",
            "A reference fitted to the frame needs explicit width and height",
        ));
    }
    // A frame-fitted picture keeps the frame's resolution instead of the default 3,072-pixel
    // working copy; an exact palette is never resampled between colours.
    let frame_width = operation.width.unwrap_or(0);
    let frame_height = operation.height.unwrap_or(0);
    let frame_dims = Frame { width: frame_width as u32, height: frame_height as u32 };
    // Each sheet keeps at least one working pixel per world pixel; the maps alone decide the size.
    let affines: Vec<Affine> = sheets_document.map_or_else(Vec::new, |document| document.sheets.iter().map(sheet_affine).collect());
    let sheet_size = move |_original_width: usize, _original_height: usize| -> (usize, usize) {
        let (width, height) = sheet_working_size(&affines, frame_dims);
        (width as usize, height as usize)
    };
    let crop_request = reference.crop;
    let frame_fit_size = move |original_width: usize, original_height: usize| -> (usize, usize) {
        let crop_width = crop_request.map_or(original_width, |crop| crop.width).max(1);
        let crop_height = crop_request.map_or(original_height, |crop| crop.height).max(1);
        ((original_width * frame_width).div_ceil(crop_width), (original_height * frame_height).div_ceil(crop_height))
    };
    let kernel = if exact { WorkingKernel::Nearest } else { WorkingKernel::Area };
    let working: Option<ReferenceWorkingSize<'_>> = if sheeted {
        Some(ReferenceWorkingSize { size: &sheet_size, kernel })
    } else if frame {
        Some(ReferenceWorkingSize { size: &frame_fit_size, kernel })
    } else {
        None
    };
    let mut images: Vec<ReferenceImageSource> = Vec::new();
    let main = load_image(reader, &reference.image_path, working.as_ref(), &mut images)?;
    let original_width = images[main].original_width;
    let original_height = images[main].original_height;
    let working_width = images[main].working_width;
    let working_height = images[main].working_height;
    let mut warped: Option<WarpedSheets> = None;
    let mut picture: Option<RawReferenceImage> = None;
    if let Some(document) = sheets_document {
        let registered = register_sheets(
            document,
            frame_dims,
            PictureInfo { width: original_width as u32, height: original_height as u32, sha256: &images[main].source.sha256 },
        )?;
        let raw = decode_reference_image_limited(&images[main].bytes, WORKING_IMAGE_PIXEL_LIMIT)?;
        reader.check_cancelled()?;
        let check = || reader.check_cancelled();
        let mut result = warp_sheets(
            WarpPicture { data: &raw.data, width: raw.width as u32, height: raw.height as u32 },
            &registered,
            frame_dims,
            &WarpOptions {
                fill: document.fill,
                sampling: if exact { Sampling::Nearest } else { Sampling::Bilinear },
                check_abort: Some(&check as &dyn Fn() -> Result<(), MapError>),
            },
        )?;
        picture = Some(RawReferenceImage {
            data: std::mem::take(&mut result.rgb),
            width: result.width as usize,
            height: result.height as usize,
        });
        warped = Some(result);
    }
    if frame && !sheeted {
        let source_width = reference.crop.map_or(original_width, |crop| crop.width);
        let source_height = reference.crop.map_or(original_height, |crop| crop.height);
        let source_aspect = source_width as f64 / source_height as f64;
        let frame_aspect = frame_width as f64 / frame_height as f64;
        if (source_aspect - frame_aspect).abs() > frame_aspect * 0.01 {
            return Err(MapError::new(
                "MAP_REFERENCE_FRAME_ASPECT",
                format!(
                    "The reference ({source_width} x {source_height}) does not have the frame's shape ({frame_width} x {frame_height}); fitting it would distort the map. Crop or resize the picture, or use the default fit."
                ),
                json!({
                    "sourceWidth": source_width,
                    "sourceHeight": source_height,
                    "width": frame_width,
                    "height": frame_height,
                }),
            ));
        }
    }
    if let Some(crop) = reference.crop {
        if crop.x + crop.width > original_width || crop.y + crop.height > original_height {
            return Err(MapError::plain("MAP_REFERENCE_CROP_BLOCKED", "Reference crop exceeds the original image bounds"));
        }
    }
    let political = match &reference.political_image_path {
        None => None,
        Some(path) => Some(load_image(reader, path, working.as_ref(), &mut images)?),
    };
    let terrain = match &reference.terrain_image_path {
        None => None,
        Some(path) => Some(load_image(reader, path, working.as_ref(), &mut images)?),
    };
    let height_layer = match &reference.height_image_path {
        None => None,
        Some(path) => Some(load_image(reader, path, working.as_ref(), &mut images)?),
    };
    let (ww, wh) = (working_width as f64, working_height as f64);
    let crop: Option<ReferenceBounds> = reference.crop.map(|crop| ReferenceBounds {
        x: (crop.x * working_width) / original_width,
        y: (crop.y * working_height) / original_height,
        width: f64::max(1.0, js_round((crop.width * working_width) as f64 / original_width as f64)) as usize,
        height: f64::max(1.0, js_round((crop.height * working_height) as f64 / original_height as f64)) as usize,
    });
    // The registered picture, reduced, is what previews show and what text recognition reads.
    let preview_bytes: Option<Vec<u8>> = match &picture {
        None => None,
        Some(picture) => Some(preview_png(picture)?),
    };
    // Text recognition masks labels out of heuristic classification; an exact palette has none.
    let text = if exact {
        ReferenceLabelResult::default()
    } else {
        labels_of(preview_bytes.as_deref().unwrap_or(&images[main].bytes))?
    };
    reader.check_cancelled()?;
    let ignore_count = reference.ignore_masks.as_ref().map_or(0, Vec::len);
    let text_masks: Vec<Vec<ReferencePoint>> = text
        .labels
        .iter()
        .take(256_usize.saturating_sub(ignore_count))
        .map(|label| {
            let left = f64::max(0.0, label.x - label.width / 2.0 - 3.0 / ww);
            let right = f64::min(1.0, label.x + label.width / 2.0 + 3.0 / ww);
            let top = f64::max(0.0, label.y - label.height / 2.0 - 3.0 / wh);
            let bottom = f64::min(1.0, label.y + label.height / 2.0 + 3.0 / wh);
            vec![
                ReferencePoint { x: left, y: top },
                ReferencePoint { x: right, y: top },
                ReferencePoint { x: right, y: bottom },
                ReferencePoint { x: left, y: bottom },
            ]
        })
        .collect();
    let uncovered: Option<Vec<u8>> =
        warped.as_ref().map(|warped| warped.owner.iter().map(|&owner| u8::from(owner == 255)).collect());
    let mut ignore_masks: Vec<Vec<ReferencePoint>> = reference.ignore_masks.clone().unwrap_or_default();
    ignore_masks.extend(text_masks.iter().cloned());
    let options = ReferenceWorldOptions {
        width: Some(operation.width.unwrap_or(5_632) as i64),
        height: Some(operation.height.unwrap_or(2_048) as i64),
        seed: operation.seed.unwrap_or(1),
        mode: reference.mode,
        crop,
        ignore_masks: Some(ignore_masks),
        annotations: reference.annotations.clone(),
        river_annotations: reference.river_annotations.clone(),
        palette: reference.palette.clone(),
        coast_detail: reference.coast_detail,
        fit: if frame { Some(ReferenceFit::Stretch) } else { None },
        palette_match: if exact { Some(PaletteMatch::Exact) } else { None },
    };
    let layers = ReferenceWorldLayers {
        uncovered: uncovered.as_deref(),
        political_image: political.map(|index| images[index].bytes.as_slice()),
        terrain_image: terrain.map(|index| images[index].bytes.as_slice()),
        height_image: height_layer.map(|index| images[index].bytes.as_slice()),
    };
    let image_input = match &picture {
        Some(picture) => ReferenceImageInput::Raw(picture),
        None => ReferenceImageInput::Encoded(&images[main].bytes),
    };
    let surface = extract(image_input, &options, &layers)?;
    reader.check_cancelled()?;
    let mut warnings: Vec<String> = surface.diagnostics.clone();
    warnings.extend(text.warnings.iter().cloned());
    warnings.push(
        "Reference interpretation uses visual heuristics. Terrain, borders, labels and generated demographic values are approximations; review the offline previews."
            .to_string(),
    );
    if !text_masks.is_empty() {
        warnings.push(
            "Recognized text bounds are excluded from terrain classification; nearby coastlines may need review."
                .to_string(),
        );
    }
    let reference_bounds = surface.reference_bounds;
    let to_target = |x: f64, y: f64| -> (f64, f64) {
        let (crop_x, crop_y) = crop.map_or((0.0, 0.0), |crop| (crop.x as f64, crop.y as f64));
        let (crop_width, crop_height) = crop.map_or((ww, wh), |crop| (crop.width as f64, crop.height as f64));
        (
            ((x * ww - crop_x) / crop_width) * reference_bounds.width as f64 + reference_bounds.x as f64,
            ((y * wh - crop_y) / crop_height) * reference_bounds.height as f64 + reference_bounds.y as f64,
        )
    };
    let nearest_land = |x: f64, y: f64| -> Option<(i64, i64)> {
        let cx = js_round(x) as i64;
        let cy = js_round(y) as i64;
        let radius = f64::max(2.0, js_round(surface.width.min(surface.height) as f64 * 0.02)) as i64;
        let mut best: Option<(i64, i64, i64)> = None;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let px = cx + dx;
                let py = cy + dy;
                let distance = dx * dx + dy * dy;
                if px < 0
                    || py < 0
                    || px >= surface.width as i64
                    || py >= surface.height as i64
                    || surface.kind[py as usize * surface.width + px as usize] != 1
                {
                    continue;
                }
                if best.is_none_or(|(_, _, current)| distance < current) {
                    best = Some((px, py, distance));
                }
            }
        }
        best.map(|(px, py, _)| (px, py))
    };
    let reviewed_labels: Vec<PreparedLabel> = reference
        .labels
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|label| {
            let (x, y) = to_target(label.x, label.y);
            PreparedLabel { name: label.name.clone(), x, y, kind: label.kind }
        })
        .collect();
    let near_threshold = surface.width.min(surface.height) as f64 * 0.025;
    let near_reviewed = |x: f64, y: f64| reviewed_labels.iter().any(|reviewed| (reviewed.x - x).hypot(reviewed.y - y) < near_threshold);
    // An explicit review is authoritative, including an empty list. OCR still helps mask ink,
    // but must not reintroduce discarded or uncertain names outside the supplied label set.
    // Names are never read from a registered drawing: its labels are the owner's to review.
    let automatic_text: Vec<&ReferenceLabel> =
        if reference.labels.is_none() && !sheeted { text.labels.iter().collect() } else { Vec::new() };
    let labels: Vec<NamedPoint> = automatic_text
        .iter()
        .filter(|label| !NAME_EXCLUDED.is_match(&label.text))
        .take(200)
        .filter_map(|label| {
            let (x, y) = to_target(label.x, label.y);
            nearest_land(x, y).map(|(px, py)| NamedPoint { name: label.text.clone(), x: px as f64, y: py as f64 })
        })
        .collect();
    let reviewed_countries: Vec<&PreparedLabel> =
        reviewed_labels.iter().filter(|label| label.kind == ReferenceLabelKind::Country).collect();
    let mut country_names: Vec<NamedPoint> = reviewed_countries
        .iter()
        .map(|label| NamedPoint { name: label.name.clone(), x: label.x, y: label.y })
        .collect();
    country_names.extend(labels.into_iter().filter(|label| !near_reviewed(label.x, label.y)));
    let defaults = ["Aster", "Brum", "Corvel", "Doran", "Evin", "Faron", "Galen", "Haven"];
    let political_region_at = |x: f64, y: f64| -> Option<u16> {
        let (px, py) = (x.floor(), y.floor());
        if px < 0.0 || py < 0.0 || px >= surface.width as f64 || py >= surface.height as f64 {
            return None;
        }
        let pixel = py as usize * surface.width + px as usize;
        if surface.kind[pixel] != 1 {
            return None;
        }
        let id = surface.country[pixel];
        if id == 0 { None } else { Some(id) }
    };
    let inferred = surface.inferred_countries.len() > 1;
    let mut countries: Vec<ReferenceCountry>;
    match &operation.countries {
        Some(ReferenceCountries::List(list)) => countries = list.clone(),
        // Workspace-owned countries are placed from their own points; the picture's colours are unused.
        Some(ReferenceCountries::Workspace) => countries = Vec::new(),
        None if inferred => {
            countries = surface
                .inferred_countries
                .iter()
                .take(200)
                .enumerate()
                .map(|(index, country)| ReferenceCountry {
                    tag: generated_tag(index),
                    name: country.name.clone(),
                    color: Some(country.color),
                    extra: Map::new(),
                })
                .collect();
            let mut centres: HashMap<u16, (f64, f64, usize)> = HashMap::new();
            for pixel in 0..surface.country.len() {
                let id = surface.country[pixel];
                if id == 0 {
                    continue;
                }
                let centre = centres.entry(id).or_insert((0.0, 0.0, 0));
                centre.0 += (pixel % surface.width) as f64;
                centre.1 += (pixel / surface.width) as f64;
                centre.2 += 1;
            }
            let mut used: HashSet<String> = HashSet::new();
            for index in 0..countries.len() {
                let region_id = surface.inferred_countries[index].id;
                let Some(&(sum_x, sum_y, count)) = centres.get(&region_id) else { continue };
                let (centre_x, centre_y) = (sum_x / count as f64, sum_y / count as f64);
                let label = country_names
                    .iter()
                    .filter(|label| !used.contains(&label.name) && political_region_at(label.x, label.y) == Some(region_id))
                    .min_by(|a, b| (a.x - centre_x).hypot(a.y - centre_y).total_cmp(&(b.x - centre_x).hypot(b.y - centre_y)));
                if let Some(label) = label {
                    countries[index].name = label.name.clone();
                    used.insert(label.name.clone());
                } else {
                    warnings.push(format!(
                        "Political region {region_id} had no reliable name label within its borders; {} was retained.",
                        countries[index].name
                    ));
                }
            }
            warnings.push(
                "Flat political colors define inferred countries; text within each region is an uncertain country-name candidate."
                    .to_string(),
            );
        }
        None => {
            let count = if reviewed_countries.is_empty() {
                usize::max(4, usize::min(8, if country_names.is_empty() { 4 } else { country_names.len() }))
            } else {
                reviewed_countries.len()
            };
            countries = (0..count)
                .map(|index| ReferenceCountry {
                    tag: generated_tag(index),
                    name: country_names
                        .get(index)
                        .map(|label| label.name.clone())
                        .unwrap_or_else(|| defaults.get(index).copied().unwrap_or("").to_string()),
                    color: None,
                    extra: Map::new(),
                })
                .collect();
            warnings.push(
                "Political borders were not reliably encoded; generated countries and ownership use deterministic defaults."
                    .to_string(),
            );
        }
    }
    let automatic_labels: Vec<PreparedLabel> = automatic_text
        .iter()
        .filter(|label| !LABEL_EXCLUDED.is_match(&label.text))
        .map(|label| {
            let (x, y) = to_target(label.x, label.y);
            PreparedLabel {
                name: label.text.clone(),
                x,
                y,
                kind: if SEA_LABEL.is_match(&label.text) {
                    ReferenceLabelKind::Sea
                } else if MOUNTAIN_LABEL.is_match(&label.text) {
                    ReferenceLabelKind::Mountain
                } else {
                    ReferenceLabelKind::City
                },
            }
        })
        .collect();
    let mut geographic_labels: Vec<PreparedLabel> = reviewed_labels.clone();
    geographic_labels.extend(
        automatic_labels
            .into_iter()
            .filter(|label| !reviewed_labels.iter().any(|reviewed| (reviewed.x - label.x).hypot(reviewed.y - label.y) < near_threshold)),
    );
    geographic_labels.truncate(2048);
    let city_inputs: Vec<CityInput> = match &reference.cities {
        None => geographic_labels
            .iter()
            .filter(|label| label.kind == ReferenceLabelKind::City)
            .map(|label| CityInput { name: label.name.clone(), x: label.x, y: label.y, country_tag: None })
            .collect(),
        Some(cities) => cities
            .iter()
            .map(|city| {
                let (x, y) = to_target(city.x, city.y);
                CityInput { name: city.name.clone(), x, y, country_tag: city.country_tag.clone() }
            })
            .collect(),
    };
    let mut cities: Vec<PreparedCity> = Vec::new();
    for city in city_inputs {
        if let Some(tag) = &city.country_tag {
            if !countries.iter().any(|country| &country.tag == tag) {
                return Err(MapError::plain(
                    "MAP_REFERENCE_CITY_COUNTRY_INVALID",
                    "City countryTag must name a generated country",
                ));
            }
        }
        match nearest_land(city.x, city.y) {
            None => warnings.push(format!("City {} is outside nearby land and was omitted.", city.name)),
            Some((x, y)) => cities.push(PreparedCity { name: city.name, x: x as f64, y: y as f64, country_tag: city.country_tag }),
        }
    }
    for (index, country) in countries.iter().enumerate() {
        let mut candidates: Vec<usize> = (0..cities.len()).collect();
        if inferred {
            let regions = &surface.inferred_countries;
            let matches: Vec<(u16, i64)> = match country.color {
                None => Vec::new(),
                Some(color) => {
                    let mut scored: Vec<(u16, i64)> = regions
                        .iter()
                        .map(|region| {
                            let dr = i64::from(region.color.r) - i64::from(color.r);
                            let dg = i64::from(region.color.g) - i64::from(color.g);
                            let db = i64::from(region.color.b) - i64::from(color.b);
                            (region.id, dr * dr + dg * dg + db * db)
                        })
                        .collect();
                    scored.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
                    scored
                }
            };
            let region_id = match (matches.first(), matches.get(1)) {
                (Some(&(id, distance)), second) if distance <= 3 * 24 * 24 && second.is_none_or(|&(_, next)| distance < next) => Some(id),
                _ => None,
            };
            let Some(region_id) = region_id else { continue };
            candidates = (0..cities.len())
                .filter(|&city| cities[city].country_tag.is_none() && political_region_at(cities[city].x, cities[city].y) == Some(region_id))
                .collect();
        }
        let found = candidates
            .iter()
            .copied()
            .find(|&city| cities[city].name == country.name)
            .or_else(|| if inferred { candidates.first().copied() } else { candidates.get(index).copied() });
        if let Some(city) = found {
            if cities[city].country_tag.is_none() {
                cities[city].country_tag = Some(country.tag.clone());
            }
        }
    }
    let mut diagnostics: Vec<String> = Vec::new();
    for warning in warnings {
        if !diagnostics.contains(&warning) {
            diagnostics.push(warning);
        }
    }
    let registration = warped.map(|warped| ReferenceRegistration {
        coverage: warped.coverage,
        uncovered: warped.uncovered,
        width: warped.width as usize,
        height: warped.height as usize,
    });
    Ok(LoadedReferenceWorld {
        prepared: PreparedReferenceWorld { surface, countries, cities, labels: geographic_labels, diagnostics },
        images,
        documents: sheets_evidence.into_iter().collect(),
        preview_bytes,
        registration,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use hoi4_core::canonical::sha256_hex;
    use hoi4_core::files::RootKind;

    use super::*;
    use crate::references::world::{InferredCountry, decode_reference_image};

    /// An in-memory workspace: path to bytes. The working copy is the original (the tests give
    /// pictures that need no reduction), with the size clamped as a working copy never grows.
    struct MemoryReader {
        files: HashMap<String, Vec<u8>>,
    }

    impl ReferenceSourceReader for MemoryReader {
        fn read_image(
            &self,
            relative_path: &str,
            working: Option<&ReferenceWorkingSize<'_>>,
        ) -> Result<ReferenceImageSource, MapError> {
            let bytes = self.files.get(relative_path).ok_or_else(|| MapError::plain("SOURCE_NOT_FOUND", "missing"))?;
            let decoded = decode_reference_image(bytes)?;
            let (working_width, working_height) = match working {
                Some(working) => {
                    let (width, height) = (working.size)(decoded.width, decoded.height);
                    (width.min(decoded.width), height.min(decoded.height))
                }
                None => (decoded.width, decoded.height),
            };
            Ok(ReferenceImageSource {
                source: ScannedFile {
                    absolute_path: String::new(),
                    display_path: format!("mod:{relative_path}"),
                    relative_path: relative_path.to_string(),
                    root_kind: RootKind::Mod,
                    load_order: 0,
                    size: bytes.len() as u64,
                    modified_ms: 0,
                    sha256: sha256_hex(bytes),
                    bytes: Vec::new(),
                    shadowed_by: None,
                },
                bytes: bytes.clone(),
                original_width: decoded.width,
                original_height: decoded.height,
                working_width,
                working_height,
            })
        }

        fn read_json(&self, _: &str, _: usize, codes: &JsonSourceCodes) -> Result<JsonSource, MapError> {
            Err(MapError::plain(codes.path_invalid, "no JSON in this workspace"))
        }
    }

    fn solid_png(width: usize, height: usize, colour: [u8; 3]) -> Vec<u8> {
        let data: Vec<u8> = (0..width * height).flat_map(|_| colour).collect();
        encode_png_rgb(&data, width, height, false).unwrap()
    }

    fn workspace() -> MemoryReader {
        let mut files = HashMap::new();
        files.insert("references/world.png".to_string(), solid_png(32, 64, [0x7f, 0xa3, 0x5a]));
        MemoryReader { files }
    }

    fn synthetic_raster() -> ReferenceWorldRaster {
        let (width, height) = (256_usize, 256_usize);
        let mut kind = vec![0_u8; width * height];
        let mut country = vec![0_u16; width * height];
        for y in 0..height {
            for x in 64..192 {
                kind[y * width + x] = 1;
                country[y * width + x] = if x < 128 { 1 } else { 2 };
            }
        }
        ReferenceWorldRaster {
            width,
            height,
            source_width: 32,
            source_height: 64,
            reference_bounds: ReferenceBounds { x: 64, y: 0, width: 128, height: 256 },
            kind,
            country,
            terrain: vec![0; width * height],
            elevation: vec![0.0; width * height],
            moisture: vec![0.0; width * height],
            rivers: Vec::new(),
            diagnostics: vec!["Synthetic extraction uncertainty.".to_string()],
            inferred_countries: vec![
                InferredCountry { id: 1, name: "Region 1".to_string(), color: RgbColor { r: 150, g: 100, b: 50 } },
                InferredCountry { id: 2, name: "Region 2".to_string(), color: RgbColor { r: 50, g: 150, b: 100 } },
            ],
            impassable: None,
        }
    }

    fn label(text: &str, x: f64, y: f64) -> ReferenceLabel {
        ReferenceLabel { text: text.to_string(), confidence: 95.0, x, y, width: 0.1, height: 0.03 }
    }

    fn default_labels() -> ReferenceLabelResult {
        ReferenceLabelResult {
            warnings: vec!["Synthetic OCR uncertainty.".to_string()],
            labels: vec![label("Aster", 0.25, 0.5), label("Brum", 0.75, 0.5), label("Azure Sea", 0.0, 0.5)],
        }
    }

    /// What the mocked modules saw, in call order.
    #[derive(Default)]
    struct Spy {
        calls: RefCell<Vec<&'static str>>,
        options: RefCell<Vec<ReferenceWorldOptions>>,
    }

    fn operation(reference: WorldReferenceInput) -> CreateWorldReferenceOperation {
        CreateWorldReferenceOperation { reference: Some(reference), width: None, height: None, seed: None, countries: None }
    }

    fn prepare(
        operation: &CreateWorldReferenceOperation,
        labels: ReferenceLabelResult,
        spy: &Spy,
    ) -> Result<LoadedReferenceWorld, MapError> {
        let extract = |_: ReferenceImageInput<'_>, options: &ReferenceWorldOptions, _: &ReferenceWorldLayers<'_>| -> Result<ReferenceWorldRaster, MapError> {
            spy.calls.borrow_mut().push("world");
            spy.options.borrow_mut().push(options.clone());
            Ok(synthetic_raster())
        };
        let read_labels = |_: &[u8]| -> Result<ReferenceLabelResult, MapError> {
            spy.calls.borrow_mut().push("labels");
            Ok(labels.clone())
        };
        prepare_reference_world_with(&workspace(), operation, &extract, &read_labels)
    }

    fn country(tag: &str, name: &str, color: Option<RgbColor>) -> ReferenceCountry {
        ReferenceCountry { tag: tag.to_string(), name: name.to_string(), color, extra: Map::new() }
    }

    fn city(name: &str, x: f64, y: f64, tag: Option<&str>) -> PreparedCity {
        PreparedCity { name: name.to_string(), x, y, country_tag: tag.map(str::to_string) }
    }

    fn reference() -> WorldReferenceInput {
        WorldReferenceInput::new("references/world.png")
    }

    #[test]
    fn supplies_image_only_world_defaults_inferred_countries_and_preserved_sea_names() {
        let spy = Spy::default();
        let loaded = prepare(&operation(reference()), default_labels(), &spy).unwrap();
        let options = spy.options.borrow();
        assert_eq!((options[0].width, options[0].height, options[0].seed), (Some(5632), Some(2048), 1));
        assert_eq!(options[0].ignore_masks.as_ref().unwrap().len(), 3);
        // The labels are read before the world is extracted.
        assert_eq!(*spy.calls.borrow(), vec!["labels", "world"]);
        let countries: Vec<(&str, &str)> =
            loaded.prepared.countries.iter().map(|c| (c.tag.as_str(), c.name.as_str())).collect();
        assert_eq!(countries, vec![("X01", "Aster"), ("X02", "Brum")]);
        assert_eq!(
            loaded.prepared.cities,
            vec![city("Aster", 96.0, 128.0, Some("X01")), city("Brum", 160.0, 128.0, Some("X02"))]
        );
        assert!(loaded.prepared.labels.contains(&PreparedLabel {
            name: "Azure Sea".to_string(),
            x: 64.0,
            y: 128.0,
            kind: ReferenceLabelKind::Sea
        }));
        assert!(loaded.prepared.diagnostics.contains(&"Synthetic OCR uncertainty.".to_string()));
        assert_eq!(loaded.images.len(), 1);
        assert!(loaded.documents.is_empty());
        assert!(loaded.preview_bytes.is_none());
        assert!(loaded.registration.is_none());
    }

    #[test]
    fn uses_reviewed_labels_and_maps_normalized_positions_through_aspect_preserving_bounds() {
        let spy = Spy::default();
        let mut input = reference();
        input.cities = Some(vec![ReferenceCityInput { name: "Port".to_string(), x: 0.5, y: 0.5, country_tag: Some("AAA".to_string()) }]);
        input.labels =
            Some(vec![ReferenceLabelInput { name: "Reviewed State".to_string(), x: 0.25, y: 0.5, kind: ReferenceLabelKind::State }]);
        let mut op = operation(input);
        op.countries = Some(ReferenceCountries::List(vec![country("AAA", "Aster", None), country("BBB", "Brum", None)]));
        let loaded = prepare(&op, default_labels(), &spy).unwrap();
        assert_eq!(loaded.prepared.cities, vec![city("Port", 128.0, 128.0, Some("AAA"))]);
        assert!(loaded.prepared.labels.contains(&PreparedLabel {
            name: "Reviewed State".to_string(),
            x: 96.0,
            y: 128.0,
            kind: ReferenceLabelKind::State
        }));
        assert!(!loaded.prepared.labels.iter().any(|label| label.name == "Aster"));
        assert_eq!(loaded.prepared.labels.len(), 1);
        assert!(!loaded.prepared.labels.iter().any(|label| label.name == "Brum" || label.name == "Azure Sea"));
    }

    #[test]
    fn treats_an_empty_reviewed_label_set_as_explicit_exclusion_of_ocr_names() {
        let spy = Spy::default();
        let mut input = reference();
        input.labels = Some(Vec::new());
        let loaded = prepare(&operation(input), default_labels(), &spy).unwrap();
        assert!(loaded.prepared.labels.is_empty());
        assert!(loaded.prepared.cities.is_empty());
        let names: Vec<&str> = loaded.prepared.countries.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Region 1", "Region 2"]);
        assert_eq!(spy.options.borrow()[0].ignore_masks.as_ref().unwrap().len(), 3);
    }

    #[test]
    fn retains_an_unnamed_political_region_rather_than_borrowing_a_neighboring_country_label() {
        let spy = Spy::default();
        let labels = ReferenceLabelResult { warnings: Vec::new(), labels: vec![label("Corvel", 0.75, 0.5)] };
        let loaded = prepare(&operation(reference()), labels, &spy).unwrap();
        assert_eq!(
            loaded.prepared.countries,
            vec![
                country("X01", "Region 1", Some(RgbColor { r: 150, g: 100, b: 50 })),
                country("X02", "Corvel", Some(RgbColor { r: 50, g: 150, b: 100 })),
            ]
        );
        assert_eq!(loaded.prepared.cities, vec![city("Corvel", 160.0, 128.0, Some("X02"))]);
        assert!(loaded.prepared.diagnostics.contains(
            &"Political region 1 had no reliable name label within its borders; Region 1 was retained.".to_string()
        ));
    }

    #[test]
    fn promotes_automatic_capital_anchors_only_inside_their_matching_political_color_region() {
        let spy = Spy::default();
        let mut op = operation(reference());
        op.countries = Some(ReferenceCountries::List(vec![
            country("AAA", "Aster", Some(RgbColor { r: 50, g: 150, b: 100 })),
            country("BBB", "Brum", Some(RgbColor { r: 150, g: 100, b: 50 })),
        ]));
        let loaded = prepare(&op, default_labels(), &spy).unwrap();
        assert_eq!(
            loaded.prepared.cities,
            vec![city("Aster", 96.0, 128.0, Some("BBB")), city("Brum", 160.0, 128.0, Some("AAA"))]
        );
    }

    #[test]
    fn keeps_explicit_city_tags_intact_for_downstream_political_conflict_validation() {
        let spy = Spy::default();
        let mut input = reference();
        input.cities =
            Some(vec![ReferenceCityInput { name: "Contradictory anchor".to_string(), x: 0.75, y: 0.5, country_tag: Some("AAA".to_string()) }]);
        let mut op = operation(input);
        op.countries = Some(ReferenceCountries::List(vec![
            country("AAA", "Aster", Some(RgbColor { r: 150, g: 100, b: 50 })),
            country("BBB", "Brum", Some(RgbColor { r: 50, g: 150, b: 100 })),
        ]));
        let loaded = prepare(&op, default_labels(), &spy).unwrap();
        assert_eq!(loaded.prepared.cities, vec![city("Contradictory anchor", 160.0, 128.0, Some("AAA"))]);
    }

    #[test]
    fn does_not_infer_political_capital_tags_for_countries_without_a_matching_color() {
        let spy = Spy::default();
        let mut op = operation(reference());
        op.countries = Some(ReferenceCountries::List(vec![
            country("AAA", "Aster", None),
            country("BBB", "Brum", Some(RgbColor { r: 255, g: 255, b: 255 })),
        ]));
        let loaded = prepare(&op, default_labels(), &spy).unwrap();
        assert_eq!(loaded.prepared.cities, vec![city("Aster", 96.0, 128.0, None), city("Brum", 160.0, 128.0, None)]);
    }

    #[test]
    fn rejects_city_country_tags_outside_the_generated_country_list() {
        let spy = Spy::default();
        let mut input = reference();
        input.cities = Some(vec![ReferenceCityInput { name: "Port".to_string(), x: 0.5, y: 0.5, country_tag: Some("BBB".to_string()) }]);
        let mut op = operation(input);
        op.countries = Some(ReferenceCountries::List(vec![country("AAA", "Aster", None)]));
        let failure = prepare(&op, default_labels(), &spy).err().unwrap();
        assert_eq!(failure.code, "MAP_REFERENCE_CITY_COUNTRY_INVALID");
    }

    #[test]
    fn rejects_crop_coordinates_outside_the_original_image_before_resampling() {
        let spy = Spy::default();
        let mut input = reference();
        input.crop = Some(ReferenceBounds { x: 30, y: 0, width: 4, height: 64 });
        let failure = prepare(&operation(input), default_labels(), &spy).err().unwrap();
        assert_eq!(failure.code, "MAP_REFERENCE_CROP_BLOCKED");
        assert!(spy.calls.borrow().is_empty());
    }

    #[test]
    fn uses_reviewed_country_names_and_prevents_reviewed_state_labels_from_becoming_cities() {
        let spy = Spy::default();
        let mut input = reference();
        input.labels = Some(vec![
            ReferenceLabelInput { name: "Reviewed Country".to_string(), kind: ReferenceLabelKind::Country, x: 0.25, y: 0.5 },
            ReferenceLabelInput { name: "Reviewed State".to_string(), kind: ReferenceLabelKind::State, x: 0.75, y: 0.5 },
        ]);
        let loaded = prepare(&operation(input), default_labels(), &spy).unwrap();
        assert_eq!(loaded.prepared.countries[0].name, "Reviewed Country");
        assert!(loaded.prepared.cities.is_empty());
        assert!(loaded.prepared.labels.contains(&PreparedLabel {
            name: "Reviewed State".to_string(),
            kind: ReferenceLabelKind::State,
            x: 160.0,
            y: 128.0
        }));
    }

    #[test]
    fn requires_a_reference_and_a_frame_size_for_a_frame_fit() {
        let spy = Spy::default();
        let mut op = operation(reference());
        op.reference = None;
        assert_eq!(prepare(&op, default_labels(), &spy).err().unwrap().code, "MAP_REFERENCE_REQUIRED");
        let mut input = reference();
        input.fit = Some(ReferenceInputFit::Frame);
        assert_eq!(
            prepare(&operation(input), default_labels(), &spy).err().unwrap().code,
            "MAP_REFERENCE_FRAME_SIZE_REQUIRED"
        );
    }

    // ---- map-reference-exact.test.ts: "imports an exact layout at the frame size ..." ----

    fn exact_layout_png(width: usize, height: usize) -> Vec<u8> {
        let unit = width as f64 / 64.0;
        let data: Vec<u8> = (0..width * height)
            .flat_map(|pixel| {
                let (x, y) = (pixel % width, pixel / width);
                let (u, v) = (x as f64 / unit, y as f64 / unit);
                if u < 8.0 || u >= 56.0 || v < 4.0 || v >= 28.0 {
                    [20, 60, 200]
                } else if u >= 20.0 && u < 26.0 && v >= 10.0 && v < 16.0 {
                    [40, 170, 240]
                } else if u < 32.0 {
                    [130, 205, 60]
                } else {
                    [20, 120, 40]
                }
            })
            .collect();
        encode_png_rgb(&data, width, height, false).unwrap()
    }

    #[test]
    fn imports_an_exact_layout_at_the_frame_size_and_refuses_a_picture_of_another_shape() {
        let mut files = HashMap::new();
        files.insert("reference/layout.png".to_string(), exact_layout_png(512, 256));
        files.insert("reference/square.png".to_string(), solid_png(256, 256, [20, 60, 200]));
        let reader = MemoryReader { files };
        let palette = vec![
            ReferencePaletteEntry { kind: super::super::world::ReferenceSemantic::Sea, color: RgbColor { r: 20, g: 60, b: 200 } },
            ReferencePaletteEntry { kind: super::super::world::ReferenceSemantic::Plains, color: RgbColor { r: 130, g: 205, b: 60 } },
            ReferencePaletteEntry { kind: super::super::world::ReferenceSemantic::Forest, color: RgbColor { r: 20, g: 120, b: 40 } },
            ReferencePaletteEntry { kind: super::super::world::ReferenceSemantic::Lake, color: RgbColor { r: 40, g: 170, b: 240 } },
        ];
        let framed = |path: &str| {
            let mut input = WorldReferenceInput::new(path);
            input.palette = Some(palette.clone());
            input.palette_match = Some(PaletteMatch::Exact);
            input.fit = Some(ReferenceInputFit::Frame);
            CreateWorldReferenceOperation {
                reference: Some(input),
                width: Some(512),
                height: Some(256),
                seed: None,
                countries: None,
            }
        };
        let labels = |_: &[u8]| -> Result<ReferenceLabelResult, MapError> { panic!("an exact palette reads no text") };
        let loaded = prepare_reference_world_with(&reader, &framed("reference/layout.png"), &extract_reference_world, &labels).unwrap();
        let surface = &loaded.prepared.surface;
        assert_eq!((surface.width, surface.height), (512, 256));
        assert_eq!(surface.reference_bounds, ReferenceBounds { x: 0, y: 0, width: 512, height: 256 });
        assert_eq!(surface.kind[40 * 512 + 120], 1);
        let failure =
            prepare_reference_world_with(&reader, &framed("reference/square.png"), &extract_reference_world, &labels).err().unwrap();
        assert_eq!(failure.code, "MAP_REFERENCE_FRAME_ASPECT");
        assert_eq!(failure.details["sourceWidth"], json!(256));
        assert_eq!(failure.details["width"], json!(512));
    }

    #[test]
    fn generated_tags_are_base_36_padded_to_two_characters() {
        assert_eq!(generated_tag(0), "X01");
        assert_eq!(generated_tag(8), "X09");
        assert_eq!(generated_tag(9), "X0A");
        assert_eq!(generated_tag(34), "X0Z");
        assert_eq!(generated_tag(35), "X10");
    }

    #[test]
    fn the_preview_is_reduced_to_the_side_limit_and_never_enlarged() {
        let small = RawReferenceImage { data: vec![9; 8 * 4 * 3], width: 8, height: 4 };
        let png = preview_png(&small).unwrap();
        let decoded = decode_reference_image(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (8, 4));
        assert_eq!(decoded.data, small.data);
        let wide = RawReferenceImage { data: vec![9; 6144 * 2 * 3], width: 6144, height: 2 };
        let decoded = decode_reference_image(&preview_png(&wide).unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (3072, 1));
    }
}
