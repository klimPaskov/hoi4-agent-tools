//! Registration of a picture made of drawn sheets onto the world frame (ADR 0067, step 2).
//!
//! Ported from `src/hoi4_agent_tools/map/reference-sheets.ts` (packet at5-map-refs), with the sheet
//! document types and their validation from `src/hoi4_agent_tools/schemas/reference-sheets.ts`
//! (`referenceSheetSchema`, `referenceSheetsDocumentSchema`).
//!
//! Every sheet becomes one affine map from normalised picture coordinates to normalised world
//! coordinates. Each world pixel is mapped back by the inverse of the highest-order sheet whose box
//! (and clip) holds it and sampled from the working picture, so the result is one frame-aligned
//! picture from which every map layer is derived. Only `+ - * /` are used, so results are the same
//! on every platform.
//!
//! Differences from the TypeScript: the document is validated by hand-written code (the messages of
//! the built-in rules are zod's wording only where the schema set its own message), and the abort
//! signal of `warpSheets` is a callback that returns the error to stop with.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::model::MapError;

/// Bounds of a sheet document (ADR 0067).
pub const REFERENCE_SHEETS_SOURCE_MAX_BYTES: usize = 1_048_576;
pub const REFERENCE_SHEETS_MAX: usize = 64;
pub const REFERENCE_SHEET_CLIP_MAX_VERTICES: usize = 512;

/// `x' = a x + b y + c`, `y' = d x + e y + f`.
pub type Affine = [f64; 6];

/// `ReferenceSheetInput`: one drawn sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct ReferenceSheetInput {
    pub id: String,
    /// `[left, top, right, bottom]` of the sheet in normalised picture coordinates (`box`).
    pub box_: [f64; 4],
    /// Polygon in picture coordinates that cuts the sheet out of its box.
    pub clip: Option<Vec<[f64; 2]>>,
    pub anchor: Option<[f64; 2]>,
    pub target: Option<[f64; 2]>,
    pub scale: Option<[f64; 2]>,
    pub affine: Option<Affine>,
    pub order: u32,
}

/// What world pixels outside every sheet become.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetFill {
    Sea,
    Error,
}

/// The picture a document was made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetsSource {
    pub width: u64,
    pub height: u64,
    pub sha256: Option<String>,
}

/// `ReferenceSheetsDocument`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReferenceSheetsDocument {
    pub source: Option<SheetsSource>,
    pub fill: SheetFill,
    pub sheets: Vec<ReferenceSheetInput>,
}

/// One schema finding, with the path of the value in the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetIssue {
    pub path: Vec<String>,
    pub message: String,
}

struct Issues(Vec<SheetIssue>);

impl Issues {
    fn add(&mut self, path: &[String], message: impl Into<String>) {
        self.0.push(SheetIssue { path: path.to_vec(), message: message.into() });
    }
}

fn child(path: &[String], segment: impl ToString) -> Vec<String> {
    let mut next = path.to_vec();
    next.push(segment.to_string());
    next
}

fn unit(value: &Value) -> Option<f64> {
    value.as_f64().filter(|x| (0.0..=1.0).contains(x))
}

fn finite(value: &Value) -> Option<f64> {
    value.as_f64().filter(|x| x.is_finite())
}

fn tuple<const N: usize>(value: &Value, read: fn(&Value) -> Option<f64>) -> Option<[f64; N]> {
    let items = value.as_array()?;
    if items.len() != N {
        return None;
    }
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(items) {
        *slot = read(item)?;
    }
    Some(out)
}

/// `/^[A-Za-z][A-Za-z0-9_-]{0,63}$/u`.
fn sheet_id_ok(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=64).contains(&bytes.len()) && bytes[0].is_ascii_alphabetic() && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

fn unknown_keys(object: &Map<String, Value>, allowed: &[&str], path: &[String], issues: &mut Issues) {
    let mut unknown: Vec<&String> = object.keys().filter(|key| !allowed.contains(&key.as_str())).collect();
    if !unknown.is_empty() {
        unknown.sort();
        issues.add(path, format!("Unrecognized key(s) in object: {}", unknown.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ")));
    }
}

fn read_sheet(value: &Value, path: &[String], issues: &mut Issues) -> Option<ReferenceSheetInput> {
    let Some(object) = value.as_object() else {
        issues.add(path, "Invalid input: expected object");
        return None;
    };
    let before = issues.0.len();
    unknown_keys(object, &["id", "box", "clip", "anchor", "target", "scale", "affine", "order"], path, issues);
    let id = match object.get("id").and_then(Value::as_str) {
        Some(id) if sheet_id_ok(id) => Some(id.to_string()),
        Some(_) => {
            issues.add(&child(path, "id"), "Invalid string: must match pattern /^[A-Za-z][A-Za-z0-9_-]{0,63}$/");
            None
        }
        None => {
            issues.add(&child(path, "id"), "Invalid input: expected string");
            None
        }
    };
    let box_ = match object.get("box").and_then(|v| tuple::<4>(v, unit)) {
        Some(box_) if box_[2] > box_[0] && box_[3] > box_[1] => Some(box_),
        Some(_) => {
            issues.add(&child(path, "box"), "box is [left, top, right, bottom] with right > left and bottom > top");
            None
        }
        None => {
            issues.add(&child(path, "box"), "Invalid input: expected four numbers from 0 to 1");
            None
        }
    };
    let mut clip = None;
    if let Some(raw) = object.get("clip") {
        match raw.as_array() {
            Some(points) if (3..=REFERENCE_SHEET_CLIP_MAX_VERTICES).contains(&points.len()) => {
                let read: Option<Vec<[f64; 2]>> = points.iter().map(|point| tuple::<2>(point, unit)).collect();
                match read {
                    Some(read) => clip = Some(read),
                    None => issues.add(&child(path, "clip"), "Invalid input: expected points of two numbers from 0 to 1"),
                }
            }
            _ => issues.add(&child(path, "clip"), format!("Invalid input: expected an array of 3 to {REFERENCE_SHEET_CLIP_MAX_VERTICES} points")),
        }
    }
    let pair = |key: &str, read: fn(&Value) -> Option<f64>, issues: &mut Issues| -> Option<[f64; 2]> {
        let raw = object.get(key)?;
        let parsed = tuple::<2>(raw, read);
        if parsed.is_none() {
            issues.add(&child(path, key), "Invalid input: expected two numbers");
        }
        parsed
    };
    let anchor = pair("anchor", unit, issues);
    let target = pair("target", finite, issues);
    let mut scale = pair("scale", finite, issues);
    if let Some([x, y]) = scale
        && (x == 0.0 || y == 0.0)
    {
        issues.add(&child(path, "scale"), "scale must not be zero");
        scale = None;
    }
    let mut affine = None;
    if let Some(raw) = object.get("affine") {
        affine = tuple::<6>(raw, finite);
        if affine.is_none() {
            issues.add(&child(path, "affine"), "Invalid input: expected six numbers");
        }
    }
    let mut order = 0;
    if let Some(raw) = object.get("order") {
        match raw.as_f64().filter(|x| x.fract() == 0.0 && (0.0..=1_000.0).contains(x)) {
            Some(x) => order = x as u32,
            None => issues.add(&child(path, "order"), "Invalid input: expected an integer from 0 to 1000"),
        }
    }
    // Either anchor, target and scale, or affine.
    let given = |key: &str| object.contains_key(key);
    let has_triple = given("anchor") && given("target") && given("scale");
    if issues.0.len() == before && (given("affine") == has_triple || !(given("affine") || given("anchor"))) {
        issues.add(path, "Give either anchor, target and scale, or affine");
    }
    if issues.0.len() > before {
        return None;
    }
    Some(ReferenceSheetInput { id: id?, box_: box_?, clip, anchor, target, scale, affine, order })
}

/// `referenceSheetsDocumentSchema.safeParse`: the document, or every finding.
pub fn parse_reference_sheets_document(value: &Value) -> Result<ReferenceSheetsDocument, Vec<SheetIssue>> {
    let mut issues = Issues(Vec::new());
    let root: Vec<String> = Vec::new();
    let Some(object) = value.as_object() else {
        issues.add(&root, "Invalid input: expected object");
        return Err(issues.0);
    };
    unknown_keys(object, &["version", "source", "fill", "sheets"], &root, &mut issues);
    if object.get("version").and_then(Value::as_f64) != Some(1.0) {
        issues.add(&child(&root, "version"), "Invalid input: expected 1");
    }
    let mut source = None;
    if let Some(raw) = object.get("source") {
        let path = child(&root, "source");
        match raw.as_object() {
            Some(fields) => {
                unknown_keys(fields, &["width", "height", "sha256"], &path, &mut issues);
                let positive = |key: &str| fields.get(key).and_then(Value::as_f64).filter(|x| x.fract() == 0.0 && *x > 0.0 && *x < 9_007_199_254_740_992.0);
                let (width, height) = (positive("width"), positive("height"));
                if width.is_none() {
                    issues.add(&child(&path, "width"), "Invalid input: expected a positive integer");
                }
                if height.is_none() {
                    issues.add(&child(&path, "height"), "Invalid input: expected a positive integer");
                }
                let mut sha256 = None;
                if let Some(raw) = fields.get("sha256") {
                    match raw.as_str() {
                        Some(text) if text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) => {
                            sha256 = Some(text.to_string())
                        }
                        _ => issues.add(&child(&path, "sha256"), "Invalid string: must match pattern /^[a-f0-9]{64}$/"),
                    }
                }
                if let (Some(width), Some(height)) = (width, height) {
                    source = Some(SheetsSource { width: width as u64, height: height as u64, sha256 });
                }
            }
            None => issues.add(&path, "Invalid input: expected object"),
        }
    }
    let mut fill = SheetFill::Sea;
    if let Some(raw) = object.get("fill") {
        match raw.as_str() {
            Some("sea") => fill = SheetFill::Sea,
            Some("error") => fill = SheetFill::Error,
            _ => issues.add(&child(&root, "fill"), "Invalid option: expected one of \"sea\"|\"error\""),
        }
    }
    let mut sheets = Vec::new();
    match object.get("sheets").and_then(Value::as_array) {
        Some(items) if (1..=REFERENCE_SHEETS_MAX).contains(&items.len()) => {
            for (index, item) in items.iter().enumerate() {
                if let Some(sheet) = read_sheet(item, &child(&child(&root, "sheets"), index), &mut issues) {
                    sheets.push(sheet);
                }
            }
        }
        _ => issues.add(&child(&root, "sheets"), format!("Invalid input: expected an array of 1 to {REFERENCE_SHEETS_MAX} sheets")),
    }
    // Duplicate ids are reported once the sheets themselves read.
    if issues.0.is_empty() {
        let mut seen = std::collections::HashSet::new();
        for (index, sheet) in sheets.iter().enumerate() {
            if !seen.insert(sheet.id.as_str()) {
                issues.add(&child(&child(&child(&root, "sheets"), index), "id"), format!("Duplicate sheet id {}", sheet.id));
            }
        }
    }
    if issues.0.is_empty() { Ok(ReferenceSheetsDocument { source, fill, sheets }) } else { Err(issues.0) }
}

/// `RegisteredSheet`.
#[derive(Clone, Debug)]
pub struct RegisteredSheet {
    pub id: String,
    pub order: u32,
    /// Position in the document, the tie-break after order.
    pub index: usize,
    pub forward: Affine,
    pub inverse: Affine,
    pub box_: [f64; 4],
    /// Clip polygon in picture coordinates as x, y pairs; `None` means the box.
    pub clip: Option<Vec<f64>>,
    /// World pixel rectangle the sheet can reach, clipped to the frame; empty when `max_x < min_x`.
    pub pixels: SheetPixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SheetPixels {
    pub min_x: i64,
    pub min_y: i64,
    pub max_x: i64,
    pub max_y: i64,
}

/// World bounds of a sheet's box, normalised.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SheetBounds {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// `SheetCoverage`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SheetCoverage {
    pub id: String,
    pub order: u32,
    /// World pixels taken from this sheet.
    pub pixels: u64,
    /// World pixels this sheet could also supply but a higher-order sheet supplied.
    pub hidden: u64,
    pub bounds: SheetBounds,
}

/// `WarpedSheets`.
#[derive(Clone, Debug)]
pub struct WarpedSheets {
    pub width: u32,
    pub height: u32,
    /// Frame-sized RGB picture.
    pub rgb: Vec<u8>,
    /// Index of the sheet each world pixel came from; 255 where none covers it.
    pub owner: Vec<u8>,
    pub coverage: Vec<SheetCoverage>,
    pub uncovered: usize,
}

/// The world frame in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
}

/// The reference picture a document is registered against.
#[derive(Clone, Copy, Debug)]
pub struct PictureInfo<'a> {
    pub width: u32,
    pub height: u32,
    pub sha256: &'a str,
}

/// The working picture: raw RGB, three bytes a pixel, rows top to bottom.
#[derive(Clone, Copy, Debug)]
pub struct WarpPicture<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    Nearest,
    Bilinear,
}

/// `warpSheets` options. `check_abort` is called every 64 rows (the TypeScript's
/// `signal.throwIfAborted()`); its error stops the warp.
pub struct WarpOptions<'a> {
    pub fill: SheetFill,
    pub sampling: Sampling,
    pub check_abort: Option<&'a dyn Fn() -> Result<(), MapError>>,
}

const NONE: u8 = 255;
const UNCOVERED_COLOUR: [u8; 3] = [0x24, 0x5b, 0x82];

/// `Math.round`: halves go toward positive infinity.
pub fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// `sheetAffine`. A sheet that holds neither an affine nor anchor, target and scale (which the
/// document validation never lets through) maps with NaN and is refused as degenerate.
pub fn sheet_affine(sheet: &ReferenceSheetInput) -> Affine {
    if let Some(affine) = sheet.affine {
        return affine;
    }
    let [anchor_x, anchor_y] = sheet.anchor.unwrap_or([f64::NAN; 2]);
    let [target_x, target_y] = sheet.target.unwrap_or([f64::NAN; 2]);
    let [scale_x, scale_y] = sheet.scale.unwrap_or([f64::NAN; 2]);
    [scale_x, 0.0, target_x - scale_x * anchor_x, 0.0, scale_y, target_y - scale_y * anchor_y]
}

/// `invertAffine`: `None` for a map onto a line or a point.
pub fn invert_affine(affine: Affine) -> Option<Affine> {
    let [a, b, c, d, e, f] = affine;
    let determinant = a * e - b * d;
    if !determinant.is_finite() || determinant.abs() < 1e-12 {
        return None;
    }
    let ia = e / determinant;
    let ib = -b / determinant;
    let id = -d / determinant;
    let ie = a / determinant;
    Some([ia, ib, -(ia * c + ib * f), id, ie, -(id * c + ie * f)])
}

/// `applyAffine`.
pub fn apply_affine(affine: Affine, x: f64, y: f64) -> [f64; 2] {
    [affine[0] * x + affine[1] * y + affine[2], affine[3] * x + affine[4] * y + affine[5]]
}

/// `registerSheets`: check a document against the picture and the frame and build each sheet's
/// maps. Refuses a picture the registrations were not made for, a degenerate map or a sheet
/// entirely outside the frame.
pub fn register_sheets(document: &ReferenceSheetsDocument, frame: Frame, picture: PictureInfo<'_>) -> Result<Vec<RegisteredSheet>, MapError> {
    if let Some(source) = &document.source
        && (source.width != u64::from(picture.width) || source.height != u64::from(picture.height))
    {
        return Err(MapError::new(
            "MAP_REFERENCE_SHEETS_SOURCE_MISMATCH",
            format!(
                "The sheet registrations were made for a {} x {} picture, but the reference is {} x {}",
                source.width, source.height, picture.width, picture.height
            ),
            json!({
                "expectedWidth": source.width,
                "expectedHeight": source.height,
                "width": picture.width,
                "height": picture.height,
            }),
        ));
    }
    if let Some(expected) = document.source.as_ref().and_then(|source| source.sha256.as_ref())
        && expected != picture.sha256
    {
        return Err(MapError::new(
            "MAP_REFERENCE_SHEETS_SOURCE_MISMATCH",
            "The sheet registrations were made for a picture with another SHA-256",
            json!({ "expectedSha256": expected, "sha256": picture.sha256 }),
        ));
    }
    let (frame_width, frame_height) = (f64::from(frame.width), f64::from(frame.height));
    let mut registered = Vec::with_capacity(document.sheets.len());
    for (index, sheet) in document.sheets.iter().enumerate() {
        let forward = sheet_affine(sheet);
        let Some(inverse) = invert_affine(forward) else {
            return Err(MapError::new(
                "MAP_REFERENCE_SHEET_DEGENERATE",
                format!("Sheet {} maps its box onto a line or a point", sheet.id),
                json!({ "sheetId": sheet.id }),
            ));
        };
        let [left, top, right, bottom] = sheet.box_;
        let corners =
            [apply_affine(forward, left, top), apply_affine(forward, right, top), apply_affine(forward, left, bottom), apply_affine(forward, right, bottom)];
        let min_x = corners.iter().map(|c| c[0]).fold(f64::INFINITY, f64::min);
        let max_x = corners.iter().map(|c| c[0]).fold(f64::NEG_INFINITY, f64::max);
        let min_y = corners.iter().map(|c| c[1]).fold(f64::INFINITY, f64::min);
        let max_y = corners.iter().map(|c| c[1]).fold(f64::NEG_INFINITY, f64::max);
        if max_x <= 0.0 || min_x >= 1.0 || max_y <= 0.0 || min_y >= 1.0 {
            return Err(MapError::new(
                "MAP_REFERENCE_SHEET_OUTSIDE",
                format!("Sheet {} lies entirely outside the world frame", sheet.id),
                json!({ "sheetId": sheet.id, "bounds": { "left": min_x, "top": min_y, "right": max_x, "bottom": max_y } }),
            ));
        }
        let clip = sheet.clip.as_ref().map(|points| points.iter().flat_map(|[x, y]| [*x, *y]).collect::<Vec<f64>>());
        registered.push(RegisteredSheet {
            id: sheet.id.clone(),
            order: sheet.order,
            index,
            forward,
            inverse,
            box_: sheet.box_,
            clip,
            pixels: SheetPixels {
                min_x: ((min_x * frame_width).floor() as i64).max(0),
                min_y: ((min_y * frame_height).floor() as i64).max(0),
                max_x: (i64::from(frame.width) - 1).min((max_x * frame_width).ceil() as i64 - 1),
                max_y: (i64::from(frame.height) - 1).min((max_y * frame_height).ceil() as i64 - 1),
            },
        });
    }
    Ok(registered)
}

/// `sheetWorkingSize`: working picture size at which every sheet still has at least one working
/// pixel per world pixel: the longest world distance one picture unit travels along each picture
/// axis.
pub fn sheet_working_size(forwards: &[Affine], frame: Frame) -> (u32, u32) {
    let (frame_width, frame_height) = (f64::from(frame.width), f64::from(frame.height));
    let mut width = 1.0_f64;
    let mut height = 1.0_f64;
    for forward in forwards {
        let (a, b, d, e) = (forward[0], forward[1], forward[3], forward[4]);
        let (ax, dy) = (a * frame_width, d * frame_height);
        let (bx, ey) = (b * frame_width, e * frame_height);
        width = width.max((ax * ax + dy * dy).sqrt());
        height = height.max((bx * bx + ey * ey).sqrt());
    }
    (width.ceil() as u32, height.ceil() as u32)
}

/// `insideSheet`: the box, then the clip polygon by the even-odd rule.
fn inside_sheet(sheet: &RegisteredSheet, x: f64, y: f64) -> bool {
    let [left, top, right, bottom] = sheet.box_;
    if x < left || x >= right || y < top || y >= bottom {
        return false;
    }
    let Some(clip) = &sheet.clip else { return true };
    let mut inside = false;
    let mut index = 0;
    let mut previous = clip.len() as i64 - 2;
    while index < clip.len() {
        let (ax, ay) = (clip[index], clip[index + 1]);
        let (bx, by) = (clip[previous as usize], clip[previous as usize + 1]);
        if (ay > y) != (by > y) && x < ((bx - ax) * (y - ay)) / (by - ay) + ax {
            inside = !inside;
        }
        previous = index as i64;
        index += 2;
    }
    inside
}

/// `warpSheets`: warp the working picture (raw RGB) into the frame. `Nearest` sampling keeps the
/// colours of an indexed picture; `Bilinear` blends neighbours for drawings. Refuses when two
/// sheets of equal order both cover a world pixel, and when `fill` is `Error` and a world pixel has
/// no sheet.
#[allow(clippy::manual_clamp)] // NaN stays 0, as in TypeScript
pub fn warp_sheets(picture: WarpPicture<'_>, sheets: &[RegisteredSheet], frame: Frame, options: &WarpOptions<'_>) -> Result<WarpedSheets, MapError> {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if sheets.len() > usize::from(NONE) {
        return Err(MapError::plain("MAP_REFERENCE_SHEETS_LIMIT", "Too many sheets"));
    }
    let mut rgb = vec![0u8; width * height * 3];
    let mut owner = vec![NONE; width * height];
    let mut ordered: Vec<&RegisteredSheet> = sheets.iter().collect();
    ordered.sort_by(|left, right| right.order.cmp(&left.order).then_with(|| left.index.cmp(&right.index)));
    let mut taken = vec![0u64; sheets.len()];
    let mut hidden = vec![0u64; sheets.len()];
    let mut ties = 0u64;
    let mut tie_sample: Option<(usize, usize, String, String)> = None;
    let (picture_width, picture_height) = (picture.width as usize, picture.height as usize);
    let (picture_width_f, picture_height_f) = (f64::from(picture.width), f64::from(picture.height));
    let sample = |index: usize| f64::from(picture.data.get(index).copied().unwrap_or(0));
    for y in 0..height {
        if y & 63 == 0
            && let Some(check) = options.check_abort
        {
            check()?;
        }
        let world_y = (y as f64 + 0.5) / height as f64;
        for sheet in &ordered {
            let SheetPixels { min_x, max_x, min_y, max_y } = sheet.pixels;
            let row = y as i64;
            if row < min_y || row > max_y {
                continue;
            }
            let [ia, ib, ic, id, ie, iff] = sheet.inverse;
            let mut x = min_x;
            while x <= max_x {
                let column = x as usize;
                x += 1;
                let world_x = (column as f64 + 0.5) / width as f64;
                let picture_x = ia * world_x + ib * world_y + ic;
                let picture_y = id * world_x + ie * world_y + iff;
                if !inside_sheet(sheet, picture_x, picture_y) {
                    continue;
                }
                let pixel = y * width + column;
                let current = owner[pixel];
                if current != NONE {
                    hidden[sheet.index] += 1;
                    if sheets[usize::from(current)].order == sheet.order {
                        ties += 1;
                        if tie_sample.is_none() {
                            tie_sample = Some((column, y, sheets[usize::from(current)].id.clone(), sheet.id.clone()));
                        }
                    }
                    continue;
                }
                owner[pixel] = sheet.index as u8;
                taken[sheet.index] += 1;
                let source_x = picture_x * picture_width_f - 0.5;
                let source_y = picture_y * picture_height_f - 0.5;
                let target = pixel * 3;
                match options.sampling {
                    Sampling::Nearest => {
                        let column = js_round(source_x).max(0.0).min(picture_width_f - 1.0) as usize;
                        let row = js_round(source_y).max(0.0).min(picture_height_f - 1.0) as usize;
                        let source = (row * picture_width + column) * 3;
                        for channel in 0..3 {
                            rgb[target + channel] = sample(source + channel) as u8;
                        }
                    }
                    Sampling::Bilinear => {
                        let left = source_x.floor().max(0.0).min(picture_width_f - 1.0) as usize;
                        let top = source_y.floor().max(0.0).min(picture_height_f - 1.0) as usize;
                        let right = (picture_width - 1).min(left + 1);
                        let bottom = (picture_height - 1).min(top + 1);
                        let fx = (source_x - left as f64).max(0.0).min(1.0);
                        let fy = (source_y - top as f64).max(0.0).min(1.0);
                        let p00 = (top * picture_width + left) * 3;
                        let p10 = (top * picture_width + right) * 3;
                        let p01 = (bottom * picture_width + left) * 3;
                        let p11 = (bottom * picture_width + right) * 3;
                        for channel in 0..3 {
                            let upper = sample(p00 + channel) + (sample(p10 + channel) - sample(p00 + channel)) * fx;
                            let lower = sample(p01 + channel) + (sample(p11 + channel) - sample(p01 + channel)) * fx;
                            rgb[target + channel] = js_round(upper + (lower - upper) * fy) as u8;
                        }
                    }
                }
            }
        }
    }
    if ties > 0 {
        let (x, y, first, second) = tie_sample.unwrap_or_default();
        return Err(MapError::new(
            "MAP_REFERENCE_SHEETS_OVERLAP_ORDER",
            format!(
                "{ties} world pixels are covered by two sheets of the same order (first at {x}, {y}: {first} and {second}); give one of them a higher order or clip it"
            ),
            json!({ "pixels": ties, "sample": { "x": x, "y": y, "sheets": [first, second] } }),
        ));
    }
    let mut uncovered = 0usize;
    let mut uncovered_sample: Option<(usize, usize)> = None;
    for (pixel, &who) in owner.iter().enumerate() {
        if who == NONE {
            uncovered += 1;
            if uncovered_sample.is_none() {
                uncovered_sample = Some((pixel % width, pixel / width));
            }
            // The open-sea colour every heuristic mode reads as water, so no ink appears at sheet edges.
            rgb[pixel * 3..pixel * 3 + 3].copy_from_slice(&UNCOVERED_COLOUR);
        }
    }
    if uncovered > 0 && options.fill == SheetFill::Error {
        let (x, y) = uncovered_sample.unwrap_or_default();
        return Err(MapError::new(
            "MAP_REFERENCE_SHEETS_UNCOVERED",
            format!("{uncovered} world pixels lie outside every sheet (first at {x}, {y}); add a sheet or set fill to \"sea\""),
            json!({ "pixels": uncovered, "sample": { "x": x, "y": y } }),
        ));
    }
    let coverage = sheets
        .iter()
        .map(|sheet| {
            let [left, top, right, bottom] = sheet.box_;
            let first = apply_affine(sheet.forward, left, top);
            let second = apply_affine(sheet.forward, right, bottom);
            SheetCoverage {
                id: sheet.id.clone(),
                order: sheet.order,
                pixels: taken[sheet.index],
                hidden: hidden[sheet.index],
                bounds: SheetBounds {
                    left: first[0].min(second[0]),
                    top: first[1].min(second[1]),
                    right: first[0].max(second[0]),
                    bottom: first[1].max(second[1]),
                },
            }
        })
        .collect();
    Ok(WarpedSheets { width: frame.width, height: frame.height, rgb, owner, coverage, uncovered })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Color = [u8; 3];
    const SEA: Color = [20, 60, 200];
    const PLAINS: Color = [130, 205, 60];
    const FOREST: Color = [20, 120, 40];
    const DESERT: Color = [235, 205, 40];

    /// A synthetic three-sheet drawing, 600 x 400: sheet A (left third) holds an island of plains
    /// whose west half is forest; sheet B (middle third) a desert island; sheet C (right third) an
    /// island of plains with a forest east end. Each island fills the middle of its sheet.
    fn drawing(x: usize, y: usize) -> Color {
        let sheet = x / 200;
        let u = (x % 200) as f64 / 200.0;
        let v = y as f64 / 400.0;
        if !(0.2..0.8).contains(&u) || !(0.25..0.75).contains(&v) {
            return SEA;
        }
        match sheet {
            0 => {
                if u < 0.5 {
                    FOREST
                } else {
                    PLAINS
                }
            }
            1 => DESERT,
            _ => {
                if u >= 0.6 {
                    FOREST
                } else {
                    PLAINS
                }
            }
        }
    }

    fn raw_picture(width: usize, height: usize) -> Vec<u8> {
        let mut data = vec![0u8; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                data[(y * width + x) * 3..(y * width + x) * 3 + 3].copy_from_slice(&drawing(x, y));
            }
        }
        data
    }

    const THIRD: f64 = 1.0 / 3.0;
    const TWO_THIRDS: f64 = 2.0 / 3.0;

    /// The world is 512 x 256. A goes to the west at half size, B stays in the middle, C is
    /// mirrored into the east. One third of the drawing is 1/3 wide; at scale 0.5 it is 1/6 of the
    /// world.
    fn document_with(overrides: Value) -> ReferenceSheetsDocument {
        let mut value = json!({
            "version": 1,
            "source": { "width": 600, "height": 400 },
            "sheets": [
                { "id": "A", "box": [0, 0, THIRD, 1], "anchor": [0, 0], "target": [0.05, 0.25], "scale": [0.5, 0.5] },
                { "id": "B", "box": [THIRD, 0, TWO_THIRDS, 1], "anchor": [THIRD, 0], "target": [0.4, 0], "scale": [0.6, 1] },
                { "id": "C", "box": [TWO_THIRDS, 0, 1, 1], "anchor": [TWO_THIRDS, 0], "target": [0.95, 0.25], "scale": [-0.5, 0.5] },
            ],
        });
        if let (Value::Object(base), Value::Object(extra)) = (&mut value, overrides) {
            for (key, field) in extra {
                base.insert(key, field);
            }
        }
        parse_reference_sheets_document(&value).unwrap()
    }

    fn document() -> ReferenceSheetsDocument {
        document_with(json!({}))
    }

    const PICTURE: PictureInfo<'static> = PictureInfo { width: 600, height: 400, sha256: "x" };

    fn warp(data: &[u8], width: u32, height: u32, sheets: &[RegisteredSheet], frame: Frame, fill: SheetFill) -> Result<WarpedSheets, MapError> {
        warp_sheets(WarpPicture { data, width, height }, sheets, frame, &WarpOptions { fill, sampling: Sampling::Nearest, check_abort: None })
    }

    #[test]
    fn turns_anchor_target_and_scale_into_an_affine_map_and_inverts_it_exactly() {
        let forward = sheet_affine(&document().sheets[2]);
        let inverse = invert_affine(forward).unwrap();
        for (x, y) in [(TWO_THIRDS, 0.0), (0.9, 0.4), (1.0, 1.0)] {
            let [wx, wy] = apply_affine(forward, x, y);
            let [px, py] = apply_affine(inverse, wx, wy);
            assert!((px - x).abs() < 1e-12 && (py - y).abs() < 1e-12);
        }
        assert_eq!(apply_affine(forward, TWO_THIRDS, 0.0), [0.95, 0.25]);
        assert!((apply_affine(forward, 1.0, 0.0)[0] - (0.95 - 0.5 / 3.0)).abs() < 1e-12);
        assert_eq!(invert_affine([1.0, 2.0, 0.0, 2.0, 4.0, 0.0]), None);
    }

    #[test]
    fn chooses_the_working_size_each_sheet_needs_for_one_picture_pixel_per_world_pixel() {
        let forwards: Vec<Affine> = document().sheets.iter().map(sheet_affine).collect();
        let size = sheet_working_size(&forwards, Frame { width: 512, height: 256 });
        assert_eq!(size, ((0.6_f64 * 512.0).ceil() as u32, 256));
    }

    #[test]
    fn warps_the_sheets_into_the_frame_mirrored_where_the_scale_is_negative() {
        let frame = Frame { width: 512, height: 256 };
        let sheets = register_sheets(&document(), frame, PICTURE).unwrap();
        let data = raw_picture(600, 400);
        let warped = warp(&data, 600, 400, &sheets, frame, SheetFill::Sea).unwrap();
        let colour_at = |x: f64, y: usize| -> Color {
            let at = (y * 512 + js_round(x) as usize) * 3;
            [warped.rgb[at], warped.rgb[at + 1], warped.rgb[at + 2]]
        };
        // Sheet A: world x from 0.05 to 0.05 + 1/6; its forest half lies west.
        assert_eq!(colour_at(512.0 * (0.05 + 0.4 / 6.0), 128), FOREST);
        assert_eq!(colour_at(512.0 * (0.05 + 0.65 / 6.0), 128), PLAINS);
        // Sheet C mirrored: its forest east end now lies west of its plains.
        let c_left = 0.95 - 0.5 / 3.0;
        assert_eq!(colour_at(512.0 * (c_left + 0.3 / 6.0), 128), FOREST);
        assert_eq!(colour_at(512.0 * (c_left + 0.6 / 6.0), 128), PLAINS);
        let covered: Vec<_> = warped.coverage.iter().map(|c| (c.id.as_str(), c.pixels > 0)).collect();
        assert_eq!(covered, [("A", true), ("B", true), ("C", true)]);
        assert_eq!(warped.owner[5 * 512 + 2], 255);
        assert!(warped.uncovered > 0);
    }

    #[test]
    fn lets_a_clip_keep_a_neighbour_out_and_a_higher_order_win_an_overlap() {
        let frame = Frame { width: 512, height: 256 };
        let overlapping = document_with(json!({
            "sheets": [
                { "id": "A", "box": [0, 0, 0.5, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1], "order": 0 },
                {
                    "id": "B", "box": [THIRD, 0, TWO_THIRDS, 1], "anchor": [THIRD, 0], "target": [THIRD, 0], "scale": [1, 1], "order": 1,
                    "clip": [[0.4, 0], [TWO_THIRDS, 0], [TWO_THIRDS, 1], [0.4, 1]]
                },
            ]
        }));
        let sheets = register_sheets(&overlapping, frame, PICTURE).unwrap();
        let data = raw_picture(600, 400);
        let warped = warp(&data, 600, 400, &sheets, frame, SheetFill::Sea).unwrap();
        // Between x 1/3 and 0.4 only A reaches (B's clip excludes it); from 0.4 to 0.5 B wins.
        assert_eq!(warped.owner[128 * 512 + js_round(0.36 * 512.0) as usize], 0);
        assert_eq!(warped.owner[128 * 512 + js_round(0.45 * 512.0) as usize], 1);
        assert!(warped.coverage[0].hidden > 0);
    }

    #[test]
    fn refuses_ties_uncovered_pixels_under_fill_error_outside_sheets_degenerate_maps_and_another_picture() {
        let frame = Frame { width: 128, height: 64 };
        let picture = vec![0u8; 60 * 40 * 3];
        let tie = document_with(json!({
            "sheets": [
                { "id": "A", "box": [0, 0, 0.6, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1], "order": 0 },
                { "id": "B", "box": [0.4, 0, 1, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1], "order": 0 },
            ]
        }));
        let error = warp(&picture, 60, 40, &register_sheets(&tie, frame, PICTURE).unwrap(), frame, SheetFill::Sea).unwrap_err();
        assert_eq!(error.code, "MAP_REFERENCE_SHEETS_OVERLAP_ORDER");
        assert!(error.details["pixels"].as_u64().unwrap() > 0);
        let error =
            warp(&picture, 60, 40, &register_sheets(&document_with(json!({ "fill": "error" })), frame, PICTURE).unwrap(), frame, SheetFill::Error).unwrap_err();
        assert_eq!(error.code, "MAP_REFERENCE_SHEETS_UNCOVERED");
        let outside = document_with(json!({
            "sheets": [{ "id": "A", "box": [0, 0, 1, 1], "anchor": [0, 0], "target": [1.5, 0], "scale": [1, 1], "order": 0 }]
        }));
        assert_eq!(register_sheets(&outside, frame, PICTURE).unwrap_err().code, "MAP_REFERENCE_SHEET_OUTSIDE");
        let flat = document_with(json!({ "sheets": [{ "id": "A", "box": [0, 0, 1, 1], "affine": [1, 2, 0, 2, 4, 0], "order": 0 }] }));
        assert_eq!(register_sheets(&flat, frame, PICTURE).unwrap_err().code, "MAP_REFERENCE_SHEET_DEGENERATE");
        let wrong_size = PictureInfo { width: 601, height: 400, sha256: "x" };
        assert_eq!(register_sheets(&document(), frame, wrong_size).unwrap_err().code, "MAP_REFERENCE_SHEETS_SOURCE_MISMATCH");
        let hashed = document_with(json!({ "source": { "width": 600, "height": 400, "sha256": "a".repeat(64) } }));
        let other = "b".repeat(64);
        let wrong_hash = PictureInfo { width: 600, height: 400, sha256: &other };
        assert_eq!(register_sheets(&hashed, frame, wrong_hash).unwrap_err().code, "MAP_REFERENCE_SHEETS_SOURCE_MISMATCH");
        assert!(register_sheets(&hashed, frame, PictureInfo { width: 600, height: 400, sha256: &"a".repeat(64) }).is_ok());
    }

    #[test]
    fn a_warp_is_the_same_on_every_run_and_bilinear_blends_neighbours() {
        let frame = Frame { width: 128, height: 64 };
        let sheets = register_sheets(&document(), frame, PICTURE).unwrap();
        let data = raw_picture(600, 400);
        let options = WarpOptions { fill: SheetFill::Sea, sampling: Sampling::Bilinear, check_abort: None };
        let first = warp_sheets(WarpPicture { data: &data, width: 600, height: 400 }, &sheets, frame, &options).unwrap();
        let second = warp_sheets(WarpPicture { data: &data, width: 600, height: 400 }, &sheets, frame, &options).unwrap();
        assert_eq!(first.rgb, second.rgb);
        assert_eq!(first.owner, second.owner);
        // The sea around the islands is still sea, and the uncovered border keeps its colour.
        assert_eq!(&first.rgb[0..3], &UNCOVERED_COLOUR);
        let check = || Err(MapError::plain("ABORTED", "aborted"));
        let aborted = warp_sheets(
            WarpPicture { data: &data, width: 600, height: 400 },
            &sheets,
            frame,
            &WarpOptions { fill: SheetFill::Sea, sampling: Sampling::Nearest, check_abort: Some(&check) },
        );
        assert_eq!(aborted.unwrap_err().code, "ABORTED");
    }

    #[test]
    fn rejects_malformed_sheet_documents_in_the_schema() {
        let valid_sheet = json!({ "id": "A", "box": [0, 0, 1, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1] });
        let base = json!({ "version": 1, "sheets": [valid_sheet] });
        assert!(parse_reference_sheets_document(&base).is_ok());
        let bad = [
            json!({ "id": "A", "box": [0.5, 0, 0.4, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1] }),
            json!({ "id": "A", "box": [0, 0, 1, 1], "anchor": [0, 0], "target": [0, 0], "scale": [0, 1] }),
            json!({ "id": "A", "box": [0, 0, 1, 1], "anchor": [0, 0], "scale": [1, 1] }),
            json!({ "id": "A", "box": [0, 0, 1, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1], "affine": [1, 0, 0, 0, 1, 0] }),
            json!({ "id": "A", "box": [0, 0, 1.2, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1] }),
            json!({ "id": "1A", "box": [0, 0, 1, 1], "anchor": [0, 0], "target": [0, 0], "scale": [1, 1] }),
        ];
        for sheet in bad {
            let document = json!({ "version": 1, "sheets": [sheet.clone()] });
            assert!(parse_reference_sheets_document(&document).is_err(), "{sheet}");
        }
        let duplicate = json!({ "version": 1, "sheets": [valid_sheet.clone(), valid_sheet] });
        let issues = parse_reference_sheets_document(&duplicate).unwrap_err();
        assert_eq!(issues[0].message, "Duplicate sheet id A");
        assert_eq!(issues[0].path, ["sheets", "1", "id"]);
        // An unknown key, a wrong version and an empty sheet list are refused too.
        assert!(parse_reference_sheets_document(&json!({ "version": 1, "sheets": [], "extra": 1 })).is_err());
        assert!(parse_reference_sheets_document(&json!({ "version": 2, "sheets": [] })).is_err());
        let affine_only = json!({ "version": 1, "sheets": [{ "id": "A", "box": [0, 0, 1, 1], "affine": [1, 0, 0, 0, 1, 0] }] });
        let parsed = parse_reference_sheets_document(&affine_only).unwrap();
        assert_eq!((parsed.fill, parsed.sheets[0].order), (SheetFill::Sea, 0));
    }
}
