//! The border-naturalness metric (ADR 0059).
//!
//! Ported from `src/hoi4_agent_tools/map/border-quality.ts`, commit `b55a8aad`.
//!
//! A border is natural where it runs along something a person would draw a border along: a
//! river, a steep height gradient or ridge, a lake shore, or a change between obstacle terrain
//! classes. The metric is computed on the land-to-land pixel edges between two provinces, states,
//! strategic regions or countries, in one streamed pass over the province raster, and is
//! deterministic. Floating-point operations follow the TypeScript order so the numbers agree to
//! the last bit (`Math.hypot` and `Math.round` are reproduced in `quality/mod.rs`).

use std::borrow::Cow;
use std::rc::Rc;

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{js_hypot, round};
use crate::model::MapError;
use crate::parse::bmp::{BmpImage, check_render_dimensions};

/// Feature bits stored per border edge; an edge carries the union of its two pixels' bits.
pub const FEATURE_RIVER: u8 = 1;
pub const FEATURE_SLOPE: u8 = 2;
pub const FEATURE_LAKE_SHORE: u8 = 4;
pub const FEATURE_TERRAIN_CHANGE: u8 = 8;
pub const FEATURE_EXTRA: u8 = 16;

/// Barrier set: the plan's measurement (rivers, steep gradients) plus lake shores and extras.
pub const BORDER_BARRIER_MASK: u8 = 1 | 2 | 4 | 16;
/// Natural set: the barrier set plus terrain-class changes.
pub const BORDER_NATURAL_MASK: u8 = 31;

/// Province kinds used by the metric. Only land provinces have land borders.
pub const KIND_UNKNOWN: u8 = 0;
pub const KIND_LAND: u8 = 1;
pub const KIND_SEA: u8 = 2;
pub const KIND_LAKE: u8 = 3;

/// The natural features, in the order `BORDER_FEATURES` lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderFeature {
    River,
    Slope,
    LakeShore,
    TerrainChange,
    Extra,
}

pub const BORDER_FEATURES: [BorderFeature; 5] =
    [BorderFeature::River, BorderFeature::Slope, BorderFeature::LakeShore, BorderFeature::TerrainChange, BorderFeature::Extra];

impl BorderFeature {
    pub const fn bit(self) -> u8 {
        match self {
            Self::River => FEATURE_RIVER,
            Self::Slope => FEATURE_SLOPE,
            Self::LakeShore => FEATURE_LAKE_SHORE,
            Self::TerrainChange => FEATURE_TERRAIN_CHANGE,
            Self::Extra => FEATURE_EXTRA,
        }
    }

    const fn at(self) -> usize {
        self as usize
    }
}

/// Targets for an engineered world: the design's thresholds, measured against vanilla.
pub struct BorderQualityTargets;

impl BorderQualityTargets {
    /// Enrichment over chance at least this (vanilla 1.35 to 1.46).
    pub const MIN_ENRICHMENT: f64 = 1.6;
    /// Locally straight sample fraction at most this (vanilla country borders 0.11).
    pub const MAX_STRAIGHTNESS: f64 = 0.12;
}

/// `BORDER_QUALITY_TARGETS`.
pub const BORDER_QUALITY_TARGETS: BorderQualityTargets = BorderQualityTargets;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderTargets {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_enrichment: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_straightness: Option<f64>,
    /// Minimum plain natural share of border length, for example 0.85 for states, 0.7 for countries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_natural_share: Option<f64>,
}

/// `borderTargetsForLayer`: province borders are shorter than the straightness window, so no
/// straightness target applies to them; state borders are straighter in vanilla (0.20).
pub fn border_targets_for_layer(layer: &str) -> BorderTargets {
    let enrichment = Some(BorderQualityTargets::MIN_ENRICHMENT);
    match layer {
        "province" => BorderTargets { min_enrichment: enrichment, ..Default::default() },
        "state" => BorderTargets { min_enrichment: enrichment, max_straightness: Some(0.25), min_natural_share: None },
        "region" | "country" => {
            BorderTargets { min_enrichment: enrichment, max_straightness: Some(BorderQualityTargets::MAX_STRAIGHTNESS), min_natural_share: None }
        }
        _ => BorderTargets { min_enrichment: enrichment, ..Default::default() },
    }
}

/// `BorderQualityOptions`: every field optional, the TypeScript defaults apply. A value outside
/// its range is refused with `MAP_BORDER_QUALITY_OPTION_INVALID`.
#[derive(Clone, Debug, Default)]
pub struct BorderQualityOptions {
    pub river_max_index: Option<f64>,
    pub river_radius: Option<f64>,
    pub slope_gradient: Option<f64>,
    pub slope_radius: Option<f64>,
    pub lake_radius: Option<f64>,
    pub terrain_radius: Option<f64>,
    pub extra_radius: Option<f64>,
    pub sample_stride: Option<f64>,
    pub window_radius: Option<f64>,
    pub straight_rms_px: Option<f64>,
    pub min_window_edges: Option<f64>,
    pub simplify_tolerance: Option<f64>,
    pub long_run_px: Option<f64>,
    pub worst_run_limit: Option<f64>,
    pub min_run_edges: Option<f64>,
    pub natural_gap_edges: Option<f64>,
    pub min_border_edges: Option<f64>,
    pub min_base_rate: Option<f64>,
    pub max_edges: Option<f64>,
    pub collect_paint: bool,
}

/// `ResolvedOptions`.
#[derive(Clone, Debug)]
pub struct ResolvedOptions {
    pub river_max_index: u32,
    pub river_radius: usize,
    pub slope_gradient: u32,
    pub slope_radius: usize,
    pub lake_radius: usize,
    pub terrain_radius: usize,
    pub extra_radius: usize,
    pub sample_stride: usize,
    pub window_radius: usize,
    pub straight_rms_px: f64,
    pub min_window_edges: usize,
    pub simplify_tolerance: f64,
    pub long_run_px: f64,
    pub worst_run_limit: usize,
    pub min_run_edges: usize,
    pub natural_gap_edges: usize,
    pub min_border_edges: usize,
    pub min_base_rate: f64,
    pub max_edges: usize,
    pub collect_paint: bool,
}

const DEFAULT_MAX_EDGES: f64 = 8_000_000.0;
const MAX_RUN_LIMIT: f64 = 100.0;
const MAX_LAYERS: usize = 8;

fn option_invalid(message: String, name: &str, value: f64) -> MapError {
    MapError::new("MAP_BORDER_QUALITY_OPTION_INVALID", message, json!({ "option": name, "value": value }))
}

impl BorderQualityOptions {
    /// `resolveOptions`.
    pub fn resolve(&self) -> Result<ResolvedOptions, MapError> {
        let integer = |name: &str, value: Option<f64>, fallback: f64, minimum: f64, maximum: f64| -> Result<usize, MapError> {
            let value = value.unwrap_or(fallback);
            if value.fract() != 0.0 || !value.is_finite() || value < minimum || value > maximum {
                return Err(option_invalid(format!("Border quality option {name} must be an integer from {minimum} to {maximum}"), name, value));
            }
            Ok(value as usize)
        };
        let positive = |name: &str, value: Option<f64>, fallback: f64| -> Result<f64, MapError> {
            let value = value.unwrap_or(fallback);
            if !value.is_finite() || value <= 0.0 || value > 1_000.0 {
                return Err(option_invalid(format!("Border quality option {name} must be a positive finite number"), name, value));
            }
            Ok(value)
        };
        // The same order as the TypeScript validation, so the first refusal is the same.
        let river_max_index = integer("riverMaxIndex", self.river_max_index, 11.0, 0.0, 255.0)?;
        let river_radius = integer("riverRadius", self.river_radius, 2.0, 0.0, 8.0)?;
        let slope_gradient = integer("slopeGradient", self.slope_gradient, 2.0, 1.0, 255.0)?;
        let slope_radius = integer("slopeRadius", self.slope_radius, 1.0, 0.0, 8.0)?;
        let lake_radius = integer("lakeRadius", self.lake_radius, 1.0, 0.0, 8.0)?;
        let terrain_radius = integer("terrainRadius", self.terrain_radius, 1.0, 0.0, 8.0)?;
        let extra_radius = integer("extraRadius", self.extra_radius, 1.0, 0.0, 8.0)?;
        let sample_stride = integer("sampleStride", self.sample_stride, 7.0, 1.0, 1_000.0)?;
        let window_radius = integer("windowRadius", self.window_radius, 24.0, 4.0, 256.0)?;
        let min_window_edges = integer("minWindowEdges", self.min_window_edges, 12.0, 3.0, 10_000.0)?;
        let long_run_px = integer("longRunPx", self.long_run_px, 60.0, 4.0, 100_000.0)?;
        let worst_run_limit = integer("worstRunLimit", self.worst_run_limit, 20.0, 0.0, MAX_RUN_LIMIT)?;
        let min_run_edges = integer("minRunEdges", self.min_run_edges, 12.0, 1.0, 1_000_000.0)?;
        let natural_gap_edges = integer("naturalGapEdges", self.natural_gap_edges, 3.0, 0.0, 1_000.0)?;
        let min_border_edges = integer("minBorderEdges", self.min_border_edges, 24.0, 1.0, 100_000_000.0)?;
        let max_edges = integer("maxEdges", self.max_edges, DEFAULT_MAX_EDGES, 1.0, 50_000_000.0)?;
        let straight_rms_px = positive("straightRmsPx", self.straight_rms_px, 0.9)?;
        let simplify_tolerance = positive("simplifyTolerance", self.simplify_tolerance, 3.0)?;
        let min_base_rate = positive("minBaseRate", self.min_base_rate, 0.02)?;
        Ok(ResolvedOptions {
            river_max_index: river_max_index as u32,
            river_radius,
            slope_gradient: slope_gradient as u32,
            slope_radius,
            lake_radius,
            terrain_radius,
            extra_radius,
            sample_stride,
            window_radius,
            straight_rms_px,
            min_window_edges,
            simplify_tolerance,
            long_run_px: long_run_px as f64,
            worst_run_limit,
            min_run_edges,
            natural_gap_edges,
            min_border_edges,
            min_base_rate,
            max_edges,
            collect_paint: self.collect_paint,
        })
    }
}

/// One 8-bit plane of the map size, read a row at a time so large maps are never copied.
#[derive(Debug)]
pub enum BorderPlane<'a> {
    Bytes {
        width: usize,
        height: usize,
        bytes: Cow<'a, [u8]>,
    },
    /// An 8-bit indexed BMP read in place; the palette index is the plane value.
    Bmp(BmpImage),
}

impl<'a> BorderPlane<'a> {
    /// `borderPlaneFromBytes`.
    pub fn from_bytes(width: usize, height: usize, bytes: impl Into<Cow<'a, [u8]>>) -> Result<Self, MapError> {
        let bytes = bytes.into();
        if bytes.len() != width * height {
            return Err(MapError::new(
                "MAP_BORDER_PLANE_INVALID",
                "Border quality plane byte length does not match its dimensions",
                json!({ "width": width, "height": height, "bytes": bytes.len() }),
            ));
        }
        Ok(Self::Bytes { width, height, bytes })
    }

    /// `borderPlaneFromBmp`.
    pub fn from_bmp(image: BmpImage) -> Result<Self, MapError> {
        if image.bits_per_pixel != 8 {
            return Err(MapError::new(
                "MAP_BORDER_PLANE_INVALID",
                "Border quality planes need an 8-bit indexed bitmap",
                json!({ "bitsPerPixel": image.bits_per_pixel }),
            ));
        }
        Ok(Self::Bmp(image))
    }

    pub fn width(&self) -> usize {
        match self {
            Self::Bytes { width, .. } => *width,
            Self::Bmp(image) => image.width as usize,
        }
    }

    pub fn height(&self) -> usize {
        match self {
            Self::Bytes { height, .. } => *height,
            Self::Bmp(image) => image.height as usize,
        }
    }

    /// Copy row `y` (top-left origin) into `target`, which holds `width` bytes.
    pub fn read_row(&self, y: usize, target: &mut [u8]) {
        match self {
            Self::Bytes { width, bytes, .. } => target.copy_from_slice(&bytes[y * width..(y + 1) * width]),
            Self::Bmp(image) => {
                let stored = if image.top_down { y } else { image.height as usize - 1 - y };
                let start = image.pixel_offset + stored * image.row_stride;
                target.copy_from_slice(&image.bytes[start..start + image.width as usize]);
            }
        }
    }
}

/// Terrain bitmap plus the class of each of its 256 indices.
#[derive(Debug)]
pub struct BorderTerrainPlane<'a> {
    pub plane: BorderPlane<'a>,
    /// Class per bitmap index: 0 is open ground, 1 to 254 an obstacle class, 255 ignore (water).
    pub classes: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct BorderFeaturePlanes<'a> {
    pub heights: Option<BorderPlane<'a>>,
    pub rivers: Option<BorderPlane<'a>>,
    pub terrain: Option<BorderTerrainPlane<'a>>,
    /// Any non-zero pixel is an extra barrier (for example a geography wall range).
    pub extra: Option<BorderPlane<'a>>,
}

/// How a layer names a label in reports: by number, or by a table (a country tag).
#[derive(Clone, Debug, Default)]
pub enum LabelNames {
    #[default]
    Number,
    Names(Vec<String>),
}

impl LabelNames {
    fn describe(&self, label: i64) -> String {
        match self {
            Self::Number => label.to_string(),
            Self::Names(names) => usize::try_from(label).ok().and_then(|at| names.get(at)).cloned().unwrap_or_else(|| label.to_string()),
        }
    }
}

/// A grouping of provinces whose borders are measured.
#[derive(Clone, Debug)]
pub struct BorderLayerInput {
    pub name: String,
    /// Group label per province id (index = province id); negative excludes the province.
    pub labels: Vec<i32>,
    /// Name shown for a label in reports, for example a country tag. Defaults to the number.
    pub names: LabelNames,
}

#[derive(Debug)]
pub struct BorderQualityInput<'a> {
    pub width: usize,
    pub height: usize,
    /// Province id per pixel, row-major from the top left; negative where unknown.
    pub province_ids: &'a [i32],
    /// Kind per province id, `KIND_*`.
    pub province_kinds: Vec<u8>,
    pub layers: Vec<BorderLayerInput>,
    pub features: BorderFeaturePlanes<'a>,
    /// 1 for each pixel inside the measured area, row-major. A border edge and a chance pair
    /// count when either of their two pixels is inside. `None` measures the whole map.
    pub scope: Option<Vec<u8>>,
}

/// Every land-to-land pixel edge between two provinces, with the natural features it lies on.
#[derive(Debug)]
pub struct BorderEdgeTable<'a> {
    pub width: usize,
    pub height: usize,
    pub edge_count: usize,
    /// Edge key `pixelIndex * 2 + direction`, ascending (raster order). Direction 0 joins the
    /// pixel to its east neighbour (wrapping at the seam), direction 1 to its south neighbour.
    pub keys: Vec<i32>,
    pub province_a: Vec<i32>,
    pub province_b: Vec<i32>,
    /// Union of both pixels' feature bits, masked to the natural set.
    pub features: Vec<u8>,
    pub province_ids: &'a [i32],
    pub province_kinds: Vec<u8>,
    pub land_pixels: u64,
    /// Land pixel pairs (horizontal and vertical neighbours), the chance baseline.
    pub land_pairs: u64,
    pub barrier_pairs: u64,
    pub natural_pairs: u64,
    pub pairs_by_feature: [u64; 5],
    /// Land-to-water edges per province id (coast, excluded from land-border shares).
    pub coast_edges_by_province: Vec<u32>,
    pub inputs: BorderInputs,
    pub options: ResolvedOptions,
    /// Pixels inside the measured scope, or `None` when the whole map was measured.
    pub scope_pixels: Option<u64>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct BorderInputs {
    pub heights: bool,
    pub rivers: bool,
    pub terrain: bool,
    pub extra: bool,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Point {
    pub x: i64,
    pub y: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BorderRun {
    /// Names of the two groups on either side.
    pub sides: [String; 2],
    pub labels: [i64; 2],
    pub from: Point,
    pub to: Point,
    /// Length in pixel edges, including bridged short natural stretches.
    pub edges: usize,
    /// Straight-line distance between the ends, in pixels.
    pub chord: f64,
    /// Chord over length: 1 is dead straight.
    pub straight_ratio: f64,
    /// Share of the run's edges that lie on a natural feature.
    pub natural_share: f64,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum BorderLayerStatus {
    Ok,
    NotMeaningful,
    TooShort,
    NoBorders,
}

impl BorderLayerStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotMeaningful => "not-meaningful",
            Self::TooShort => "too-short",
            Self::NoBorders => "no-borders",
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BarrierReport {
    pub aligned_edges: usize,
    /// Aligned share of border length.
    pub alignment: Option<f64>,
    /// Share of all land pixel pairs on the same features: what chance would give.
    pub base_rate: f64,
    /// Alignment over base rate, or null when the base rate is too low to mean anything.
    pub enrichment: Option<f64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeatureShares {
    pub river: Option<f64>,
    pub slope: Option<f64>,
    pub lake_shore: Option<f64>,
    pub terrain_change: Option<f64>,
    pub extra: Option<f64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NaturalReport {
    pub aligned_edges: usize,
    /// Plain share of border length on any natural feature.
    pub share: Option<f64>,
    pub base_rate: f64,
    pub enrichment: Option<f64>,
    /// Share of border length on each feature (features can overlap).
    pub by_feature: FeatureShares,
    /// The same share when the coast counts as a natural line.
    pub share_with_coast: Option<f64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StraightnessReport {
    pub samples: usize,
    pub straight: usize,
    pub skipped_short_windows: usize,
    /// Locally straight fraction of samples.
    pub fraction: Option<f64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LongRunsReport {
    pub segments: usize,
    pub edges: usize,
    /// Share of border length in simplified segments longer than `longRunPx`.
    pub share: Option<f64>,
    /// The same, counting only segments that are mostly not on a natural feature.
    pub artificial_share: Option<f64>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArtificialRunsReport {
    pub count: usize,
    pub edges: usize,
    pub longest_edges: usize,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BorderLayerReport {
    pub layer: String,
    pub status: BorderLayerStatus,
    pub groups: usize,
    /// Land-to-land border length in pixel edges between different groups.
    pub border_edges: usize,
    /// Edges next to a province with no group (for example wasteland without a state).
    pub unlabelled_edges: usize,
    /// Land-to-water edges of grouped land: the coast, not counted in any share below.
    pub coast_edges: u64,
    pub barrier: BarrierReport,
    pub natural: NaturalReport,
    pub straightness: StraightnessReport,
    pub long_runs: LongRunsReport,
    pub artificial_runs: ArtificialRunsReport,
    pub worst_runs: Vec<BorderRun>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReportParameters {
    pub river_radius: usize,
    pub slope_gradient: u32,
    pub slope_radius: usize,
    pub sample_stride: usize,
    pub window_radius: usize,
    pub straight_rms_px: f64,
    pub simplify_tolerance: f64,
    pub long_run_px: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BorderQualityReport {
    pub schema_version: u32,
    pub width: usize,
    pub height: usize,
    pub land_pixels: u64,
    /// Pixels inside the measured scope, when the measurement was limited to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_pixels: Option<u64>,
    pub inputs: BorderInputs,
    pub parameters: ReportParameters,
    /// Review targets applied to each reported layer.
    pub targets: Map<String, Value>,
    pub layers: Vec<BorderLayerReport>,
}

/// Pixels of the reported runs, for the overlay: layer name to one key list per run.
pub type BorderRunPaint = Vec<(String, Vec<Vec<i32>>)>;

pub struct BorderQualityResult<'a> {
    pub report: BorderQualityReport,
    pub table: BorderEdgeTable<'a>,
    pub paint: Option<BorderRunPaint>,
}

fn share(count: f64, total: f64) -> Option<f64> {
    if total == 0.0 { None } else { Some(round(count / total, 4)) }
}

fn modulo(value: i64, size: i64) -> i64 {
    ((value % size) + size) % size
}

// ---------------------------------------------------------------------------------------------
// Feature rows

struct RowRing {
    rows: Vec<Vec<u8>>,
    tags: Vec<i64>,
}

impl RowRing {
    fn new(count: usize, width: usize) -> Self {
        Self { rows: vec![vec![0; width]; count], tags: vec![-(1i64 << 30); count] }
    }

    fn slot(&self, y: i64) -> usize {
        y.rem_euclid(self.rows.len() as i64) as usize
    }
}

/// Horizontal OR over [x - radius, x + radius] with wrap at the seam.
fn dilate_row(source: &[u8], target: &mut [u8], radius: usize) {
    let width = source.len();
    if radius == 0 {
        target.copy_from_slice(source);
        return;
    }
    let r = radius as i64;
    let w = width as i64;
    let at = |k: i64| source[(k + w * 16).rem_euclid(w) as usize] as i64;
    let mut count = 0i64;
    for k in -r..=r {
        count += at(k);
    }
    for x in 0..w {
        target[x as usize] = u8::from(count > 0);
        count += at(x + r + 1) - at(x - r);
    }
}

/// Per-row feature flags computed on the fly from the source planes. Every feature keeps only
/// the few rows its radius needs, so memory is a handful of rows and never a second raster.
struct FeatureRows<'i, 'a> {
    input: &'i BorderQualityInput<'a>,
    options: &'i ResolvedOptions,
    active: [bool; 5],
    radius: [usize; 5],
    width: usize,
    height: usize,
    height_rows: Option<RowRing>,
    terrain_rows: Option<RowRing>,
    scratch: Vec<u8>,
    base: Vec<u8>,
    base_ring: [Option<RowRing>; 5],
}

impl<'i, 'a> FeatureRows<'i, 'a> {
    fn new(input: &'i BorderQualityInput<'a>, options: &'i ResolvedOptions) -> Self {
        let planes = &input.features;
        let active =
            [planes.rivers.is_some(), planes.heights.is_some(), input.province_kinds.contains(&KIND_LAKE), planes.terrain.is_some(), planes.extra.is_some()];
        let radius = [options.river_radius, options.slope_radius, options.lake_radius, options.terrain_radius, options.extra_radius];
        let width = input.width;
        let ring = |feature: usize| active[feature].then(|| RowRing::new(2 * radius[feature] + 3, width));
        Self {
            input,
            options,
            active,
            radius,
            width,
            height: input.height,
            height_rows: active[BorderFeature::Slope.at()].then(|| RowRing::new(4, width)),
            terrain_rows: active[BorderFeature::TerrainChange.at()].then(|| RowRing::new(4, width)),
            scratch: vec![0; width],
            base: vec![0; width],
            base_ring: [ring(0), ring(1), ring(2), ring(3), ring(4)],
        }
    }

    fn ensure_height(&mut self, y: i64) {
        let ring = self.height_rows.as_mut().expect("the slope feature is active");
        let slot = ring.slot(y);
        if ring.tags[slot] != y {
            self.input.features.heights.as_ref().expect("heights plane").read_row(y as usize, &mut ring.rows[slot]);
            ring.tags[slot] = y;
        }
    }

    fn ensure_terrain(&mut self, y: i64) {
        let ring = self.terrain_rows.as_mut().expect("the terrain feature is active");
        let slot = ring.slot(y);
        if ring.tags[slot] != y {
            self.input.features.terrain.as_ref().expect("terrain plane").plane.read_row(y as usize, &mut ring.rows[slot]);
            ring.tags[slot] = y;
        }
    }

    /// Fills the dilated (horizontally only) feature indicator of row `y`; zeros outside the map.
    fn ensure_dilated(&mut self, feature: BorderFeature, y: i64) {
        let f = feature.at();
        let ring = self.base_ring[f].as_mut().expect("the feature is active");
        let slot = ring.slot(y);
        if ring.tags[slot] == y {
            return;
        }
        let mut target = std::mem::take(&mut ring.rows[slot]);
        if y < 0 || y >= self.height as i64 {
            target.fill(0);
        } else {
            self.compute_base(feature, y);
            dilate_row(&self.base, &mut target, self.radius[f]);
        }
        let ring = self.base_ring[f].as_mut().expect("the feature is active");
        ring.rows[slot] = target;
        ring.tags[slot] = y;
    }

    /// The undilated indicator of `feature` on row `y` into `self.base`.
    fn compute_base(&mut self, feature: BorderFeature, y: i64) {
        let width = self.width;
        let row_offset = y as usize * width;
        match feature {
            BorderFeature::River => {
                self.input.features.rivers.as_ref().expect("rivers plane").read_row(y as usize, &mut self.scratch);
                let limit = self.options.river_max_index;
                for x in 0..width {
                    self.base[x] = u8::from(u32::from(self.scratch[x]) <= limit);
                }
            }
            BorderFeature::Extra => {
                self.input.features.extra.as_ref().expect("extra plane").read_row(y as usize, &mut self.scratch);
                for x in 0..width {
                    self.base[x] = u8::from(self.scratch[x] != 0);
                }
            }
            BorderFeature::LakeShore => {
                let ids = self.input.province_ids;
                let kinds = &self.input.province_kinds;
                for x in 0..width {
                    let id = ids[row_offset + x];
                    self.base[x] = u8::from(id >= 0 && kinds[id as usize] == KIND_LAKE);
                }
            }
            BorderFeature::Slope => {
                self.ensure_height(y);
                if y > 0 {
                    self.ensure_height(y - 1);
                }
                if y < self.height as i64 - 1 {
                    self.ensure_height(y + 1);
                }
                let ring = self.height_rows.as_ref().expect("height rows");
                let here = &ring.rows[ring.slot(y)];
                let above = if y > 0 { &ring.rows[ring.slot(y - 1)] } else { here };
                let below = if y < self.height as i64 - 1 { &ring.rows[ring.slot(y + 1)] } else { here };
                // The central-difference gradient magnitude per pixel, compared as a square.
                let doubled = f64::from(2 * self.options.slope_gradient);
                let limit = doubled * doubled;
                let ids = self.input.province_ids;
                let kinds = &self.input.province_kinds;
                for x in 0..width {
                    let id = ids[row_offset + x];
                    if !(id >= 0 && kinds[id as usize] == KIND_LAND) {
                        self.base[x] = 0;
                        continue;
                    }
                    let left = if x == 0 { width - 1 } else { x - 1 };
                    let right = if x == width - 1 { 0 } else { x + 1 };
                    let dx = f64::from(here[right]) - f64::from(here[left]);
                    let dy = f64::from(below[x]) - f64::from(above[x]);
                    self.base[x] = u8::from(dx * dx + dy * dy >= limit);
                }
            }
            BorderFeature::TerrainChange => {
                self.ensure_terrain(y);
                if y > 0 {
                    self.ensure_terrain(y - 1);
                }
                if y < self.height as i64 - 1 {
                    self.ensure_terrain(y + 1);
                }
                let ring = self.terrain_rows.as_ref().expect("terrain rows");
                let here = &ring.rows[ring.slot(y)];
                let above = (y > 0).then(|| &ring.rows[ring.slot(y - 1)]);
                let below = (y < self.height as i64 - 1).then(|| &ring.rows[ring.slot(y + 1)]);
                let classes = &self.input.features.terrain.as_ref().expect("terrain plane").classes;
                let ids = self.input.province_ids;
                let kinds = &self.input.province_kinds;
                let class_of = |row: &[u8], row_start: usize, x: usize| -> u8 {
                    let id = ids[row_start + x];
                    if id >= 0 && kinds[id as usize] == KIND_LAND { classes[row[x] as usize] } else { 255 }
                };
                for x in 0..width {
                    let own = class_of(here, row_offset, x);
                    if own == 255 {
                        self.base[x] = 0;
                        continue;
                    }
                    let left = if x == 0 { width - 1 } else { x - 1 };
                    let right = if x == width - 1 { 0 } else { x + 1 };
                    let mut changed = false;
                    let others = [
                        class_of(here, row_offset, left),
                        class_of(here, row_offset, right),
                        above.map_or(255, |row| class_of(row, row_offset - width, x)),
                        below.map_or(255, |row| class_of(row, row_offset + width, x)),
                    ];
                    for other in others {
                        if other != 255 && other != own {
                            changed = true;
                        }
                    }
                    self.base[x] = u8::from(changed);
                }
            }
        }
    }

    /// Feature bits of row `y` (all zero outside the map).
    fn row_flags(&mut self, y: i64, out: &mut [u8]) {
        out.fill(0);
        if y < 0 || y >= self.height as i64 {
            return;
        }
        let width = self.width;
        for feature in BORDER_FEATURES {
            let f = feature.at();
            if !self.active[f] {
                continue;
            }
            let bit = feature.bit();
            let radius = self.radius[f] as i64;
            for dy in -radius..=radius {
                self.ensure_dilated(feature, y + dy);
                let ring = self.base_ring[f].as_ref().expect("the feature is active");
                let row = &ring.rows[ring.slot(y + dy)];
                for x in 0..width {
                    if row[x] != 0 {
                        out[x] |= bit;
                    }
                }
            }
        }
    }
}

fn validate_input(input: &BorderQualityInput) -> Result<(), MapError> {
    check_render_dimensions(input.width as i64, input.height as i64, "border quality raster", Some(13_238_272))?;
    if input.province_ids.len() != input.width * input.height {
        return Err(MapError::new(
            "MAP_BORDER_QUALITY_INPUT_INVALID",
            "Border quality province raster does not match its dimensions",
            json!({ "width": input.width, "height": input.height, "length": input.province_ids.len() }),
        ));
    }
    if let Some(scope) = &input.scope
        && scope.len() != input.width * input.height
    {
        return Err(MapError::new(
            "MAP_BORDER_QUALITY_INPUT_INVALID",
            "Border quality scope does not match the raster dimensions",
            json!({ "width": input.width, "height": input.height, "length": scope.len() }),
        ));
    }
    if input.layers.len() > MAX_LAYERS {
        return Err(MapError::new(
            "MAP_BORDER_QUALITY_INPUT_INVALID",
            "Too many border layers",
            json!({ "layers": input.layers.len(), "maximum": MAX_LAYERS }),
        ));
    }
    let mut names = std::collections::HashSet::new();
    for layer in &input.layers {
        if !names.insert(layer.name.as_str()) {
            return Err(MapError::new("MAP_BORDER_QUALITY_INPUT_INVALID", "Border layer names must be unique", json!({ "layer": layer.name })));
        }
        if layer.labels.len() < input.province_kinds.len() {
            return Err(MapError::new(
                "MAP_BORDER_QUALITY_INPUT_INVALID",
                "A border layer needs one label per province id",
                json!({ "layer": layer.name, "labels": layer.labels.len(), "provinces": input.province_kinds.len() }),
            ));
        }
    }
    let planes = &input.features;
    let check = |name: &str, plane: Option<&BorderPlane>| -> Result<(), MapError> {
        if let Some(plane) = plane
            && (plane.width() != input.width || plane.height() != input.height)
        {
            return Err(MapError::new(
                "MAP_BORDER_QUALITY_INPUT_INVALID",
                format!("The {name} plane must match the province raster size"),
                json!({ "plane": name, "width": plane.width(), "height": plane.height() }),
            ));
        }
        Ok(())
    };
    check("heights", planes.heights.as_ref())?;
    check("rivers", planes.rivers.as_ref())?;
    check("terrain", planes.terrain.as_ref().map(|t| &t.plane))?;
    check("extra", planes.extra.as_ref())?;
    if let Some(terrain) = &planes.terrain
        && terrain.classes.len() != 256
    {
        return Err(MapError::plain("MAP_BORDER_QUALITY_INPUT_INVALID", "The terrain class table needs 256 entries"));
    }
    Ok(())
}

/// `buildBorderEdgeTable`: one streamed pass over the raster collects every land border edge and
/// the chance baseline.
pub fn build_border_edge_table<'a>(input: &BorderQualityInput<'a>, options: &BorderQualityOptions) -> Result<BorderEdgeTable<'a>, MapError> {
    let resolved = options.resolve()?;
    validate_input(input)?;
    let (width, height) = (input.width, input.height);
    let province_ids = input.province_ids;
    let province_kinds = &input.province_kinds;
    let mut rows = FeatureRows::new(input, &resolved);
    let max_edges = resolved.max_edges;
    let mut keys: Vec<i32> = Vec::with_capacity(65_536.min(max_edges));
    let mut province_a: Vec<i32> = Vec::with_capacity(65_536.min(max_edges));
    let mut province_b: Vec<i32> = Vec::with_capacity(65_536.min(max_edges));
    let mut features: Vec<u8> = Vec::with_capacity(65_536.min(max_edges));
    let mut coast_edges_by_province = vec![0u32; province_kinds.len()];
    let mut pairs_by_feature = [0u64; 5];
    let (mut land_pixels, mut land_pairs, mut barrier_pairs, mut natural_pairs) = (0u64, 0u64, 0u64, 0u64);
    let mut current = vec![0u8; width];
    let mut next = vec![0u8; width];
    rows.row_flags(0, &mut current);
    let kind_of = |id: i32| -> Option<u8> { (id >= 0 && (id as usize) < province_kinds.len()).then(|| province_kinds[id as usize]) };
    let is_land = |id: i32| kind_of(id) == Some(KIND_LAND);
    let is_water = |id: i32| matches!(kind_of(id), Some(KIND_SEA | KIND_LAKE));
    let scope = input.scope.as_deref();
    for y in 0..height {
        if y + 1 < height {
            rows.row_flags(y as i64 + 1, &mut next);
        }
        let row_start = y * width;
        for x in 0..width {
            let pixel = row_start + x;
            let id = province_ids[pixel];
            if !is_land(id) {
                // A water pixel's land neighbours are counted from the land side below.
                continue;
            }
            if scope.is_none_or(|s| s[pixel] == 1) {
                land_pixels += 1;
            }
            let east = if x == width - 1 { 0 } else { x + 1 };
            let mut visit = |b: i32, key: i32, bits: u8, neighbour: usize| -> Result<(), MapError> {
                if let Some(scope) = scope
                    && scope[pixel] != 1
                    && scope[neighbour] != 1
                {
                    return Ok(());
                }
                if is_land(b) {
                    land_pairs += 1;
                    if bits & BORDER_BARRIER_MASK != 0 {
                        barrier_pairs += 1;
                    }
                    if bits & BORDER_NATURAL_MASK != 0 {
                        natural_pairs += 1;
                    }
                    for feature in BORDER_FEATURES {
                        if bits & feature.bit() != 0 {
                            pairs_by_feature[feature.at()] += 1;
                        }
                    }
                    if id != b {
                        if keys.len() == max_edges {
                            return Err(MapError::new(
                                "MAP_BORDER_QUALITY_BUDGET_EXCEEDED",
                                "The map has more land border edges than the fixed border quality budget allows",
                                json!({ "maximumEdges": max_edges }),
                            ));
                        }
                        keys.push(key);
                        province_a.push(id);
                        province_b.push(b);
                        features.push(bits & BORDER_NATURAL_MASK);
                    }
                } else if is_water(b) {
                    coast_edges_by_province[id as usize] += 1;
                }
                Ok(())
            };
            visit(province_ids[row_start + east], (pixel * 2) as i32, current[x] | current[east], row_start + east)?;
            if y + 1 < height {
                visit(province_ids[pixel + width], (pixel * 2 + 1) as i32, current[x] | next[x], pixel + width)?;
            }
        }
        // Coast edges to the north and west of land come from water pixels looking at land.
        for x in 0..width {
            let id = province_ids[row_start + x];
            if !is_water(id) {
                continue;
            }
            let inside = |other: usize| scope.is_none_or(|s| s[row_start + x] == 1 || s[other] == 1);
            let east = if x == width - 1 { 0 } else { x + 1 };
            let east_id = province_ids[row_start + east];
            if is_land(east_id) && inside(row_start + east) {
                coast_edges_by_province[east_id as usize] += 1;
            }
            if y + 1 < height {
                let south_id = province_ids[row_start + width + x];
                if is_land(south_id) && inside(row_start + width + x) {
                    coast_edges_by_province[south_id as usize] += 1;
                }
            }
        }
        std::mem::swap(&mut current, &mut next);
    }
    keys.shrink_to_fit();
    province_a.shrink_to_fit();
    province_b.shrink_to_fit();
    features.shrink_to_fit();
    Ok(BorderEdgeTable {
        width,
        height,
        edge_count: keys.len(),
        keys,
        province_a,
        province_b,
        features,
        province_ids,
        province_kinds: province_kinds.clone(),
        land_pixels,
        land_pairs,
        barrier_pairs,
        natural_pairs,
        pairs_by_feature,
        coast_edges_by_province,
        inputs: BorderInputs {
            heights: input.features.heights.is_some(),
            rivers: input.features.rivers.is_some(),
            terrain: input.features.terrain.is_some(),
            extra: input.features.extra.is_some(),
        },
        options: resolved,
        scope_pixels: scope.map(|s| s.iter().map(|&v| u64::from(v)).sum()),
    })
}

/// Labels with every non-land province excluded, as an array indexed by province id.
fn effective_labels(table: &BorderEdgeTable, labels: &[i32]) -> Vec<i32> {
    (0..table.province_kinds.len()).map(|id| if table.province_kinds[id] == KIND_LAND { labels[id] } else { -1 }).collect()
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BorderScore {
    pub border_edges: usize,
    pub barrier_edges: usize,
    pub natural_edges: usize,
    pub unlabelled_edges: usize,
    /// Aligned share of border length (the plan's alignment).
    pub alignment: Option<f64>,
    pub enrichment: Option<f64>,
    /// Plain share of border length on a natural feature.
    pub natural_share: Option<f64>,
    pub base_rate: f64,
}

/// `scoreBorderAssignment`: scores one grouping of provinces against a prebuilt edge table in
/// one pass over its edges, with no raster access.
pub fn score_border_assignment(table: &BorderEdgeTable, labels: &[i32]) -> BorderScore {
    let effective = effective_labels(table, labels);
    let (mut border_edges, mut barrier_edges, mut natural_edges, mut unlabelled_edges) = (0usize, 0usize, 0usize, 0usize);
    for index in 0..table.edge_count {
        let left = effective[table.province_a[index] as usize];
        let right = effective[table.province_b[index] as usize];
        if left < 0 || right < 0 {
            unlabelled_edges += 1;
            continue;
        }
        if left == right {
            continue;
        }
        border_edges += 1;
        let bits = table.features[index];
        if bits & BORDER_BARRIER_MASK != 0 {
            barrier_edges += 1;
        }
        if bits & BORDER_NATURAL_MASK != 0 {
            natural_edges += 1;
        }
    }
    let base_rate = if table.land_pairs == 0 { 0.0 } else { table.barrier_pairs as f64 / table.land_pairs as f64 };
    let alignment = if border_edges == 0 { None } else { Some(barrier_edges as f64 / border_edges as f64) };
    BorderScore {
        border_edges,
        barrier_edges,
        natural_edges,
        unlabelled_edges,
        alignment: alignment.map(|a| round(a, 4)),
        enrichment: match alignment {
            Some(a) if base_rate >= table.options.min_base_rate => Some(round(a / base_rate, 4)),
            _ => None,
        },
        natural_share: share(natural_edges as f64, border_edges as f64),
        base_rate: round(base_rate, 4),
    }
}

struct SelectedEdges {
    /// Table indices of the layer's border edges, in raster order.
    indices: Vec<u32>,
    unlabelled: usize,
    labels: Vec<i32>,
    label_bound: i64,
}

impl SelectedEdges {
    fn count(&self) -> usize {
        self.indices.len()
    }
}

fn select_edges(table: &BorderEdgeTable, labels: &[i32]) -> SelectedEdges {
    let effective = effective_labels(table, labels);
    let mut label_bound = 0i64;
    for &value in &effective {
        if i64::from(value) >= label_bound {
            label_bound = i64::from(value) + 1;
        }
    }
    let mut indices = Vec::new();
    let mut unlabelled = 0usize;
    for index in 0..table.edge_count {
        let left = effective[table.province_a[index] as usize];
        let right = effective[table.province_b[index] as usize];
        if left < 0 || right < 0 {
            unlabelled += 1;
        } else if left != right {
            indices.push(index as u32);
        }
    }
    SelectedEdges { indices, unlabelled, labels: effective, label_bound }
}

/// Pair key of the two groups on either side of an edge (ordered), or -1 if not a border.
fn pair_key_of(table: &BorderEdgeTable, selection: &SelectedEdges, pixel: usize, direction: i32) -> i64 {
    let width = table.width;
    let x = pixel % width;
    let other = if direction == 0 { if x == width - 1 { pixel - (width - 1) } else { pixel + 1 } } else { pixel + width };
    if other >= table.province_ids.len() {
        return -1;
    }
    let a = table.province_ids[pixel];
    let b = table.province_ids[other];
    if a < 0 || b < 0 || a as usize >= selection.labels.len() || b as usize >= selection.labels.len() {
        return -1;
    }
    let left = i64::from(selection.labels[a as usize]);
    let right = i64::from(selection.labels[b as usize]);
    if left < 0 || right < 0 || left == right {
        return -1;
    }
    if left < right { left * selection.label_bound + right } else { right * selection.label_bound + left }
}

struct StraightnessResult {
    samples: usize,
    straight: usize,
    skipped: usize,
}

fn measure_straightness(table: &BorderEdgeTable, selection: &SelectedEdges) -> StraightnessResult {
    let (width, height) = (table.width as i64, table.height as i64);
    let options = &table.options;
    let count = selection.count();
    let radius = options.window_radius as i64;
    let doubled_width = width * 2;
    let mut mid_x = vec![0i32; count];
    let mut mid_y = vec![0i32; count];
    let mut pair_key = vec![0i64; count];
    for n in 0..count {
        let key = table.keys[selection.indices[n] as usize];
        let pixel = (key >> 1) as i64;
        let x = pixel % width;
        let y = (pixel - x) / width;
        if key & 1 == 0 {
            mid_x[n] = ((2 * (x + 1)) % doubled_width) as i32;
            mid_y[n] = (2 * y + 1) as i32;
        } else {
            mid_x[n] = (2 * x + 1) as i32;
            mid_y[n] = (2 * (y + 1)) as i32;
        }
        pair_key[n] = pair_key_of(table, selection, pixel as usize, key & 1);
    }
    let cells_x = (width as f64 / radius as f64).ceil() as i64;
    let cells_y = (height as f64 / radius as f64).ceil() as i64;
    let mut cell_start = vec![0i32; (cells_x * cells_y + 1) as usize];
    let mut cell_of = vec![0i32; count];
    let radius_f = radius as f64;
    for n in 0..count {
        let cell_row = (cells_y - 1).min((f64::from(mid_y[n]) / 2.0 / radius_f).floor() as i64);
        let cell_col = (cells_x - 1).min((f64::from(mid_x[n]) / 2.0 / radius_f).floor() as i64);
        let cell = cell_row * cells_x + cell_col;
        cell_of[n] = cell as i32;
        cell_start[cell as usize + 1] += 1;
    }
    for cell in 0..(cells_x * cells_y) as usize {
        cell_start[cell + 1] += cell_start[cell];
    }
    let mut fill: Vec<i32> = cell_start[..(cells_x * cells_y) as usize].to_vec();
    let mut cell_edges = vec![0i32; count];
    for (n, &cell) in cell_of[..count].iter().enumerate() {
        let cell = cell as usize;
        cell_edges[fill[cell] as usize] = n as i32;
        fill[cell] += 1;
    }
    let window_squared = ((2 * radius) as f64).powi(2);
    let rms_limit = options.straight_rms_px;
    let (mut samples, mut straight, mut skipped) = (0usize, 0usize, 0usize);
    let mut columns: Vec<i64> = Vec::with_capacity(3);
    let mut n = 0usize;
    while n < count {
        let cell = i64::from(cell_of[n]);
        let cell_x = cell % cells_x;
        let cell_y = (cell - cell_x) / cells_x;
        columns.clear();
        for dx in [-1i64, 0, 1] {
            let column = modulo(cell_x + dx, cells_x);
            if !columns.contains(&column) {
                columns.push(column);
            }
        }
        let key = pair_key[n];
        let origin_x = i64::from(mid_x[n]);
        let origin_y = i64::from(mid_y[n]);
        let mut points = 0usize;
        let (mut sum_x, mut sum_y, mut sum_xx, mut sum_yy, mut sum_xy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for row in 0.max(cell_y - 1)..=(cells_y - 1).min(cell_y + 1) {
            for &column in &columns {
                let slot = (row * cells_x + column) as usize;
                for at in cell_start[slot]..cell_start[slot + 1] {
                    let other = cell_edges[at as usize] as usize;
                    if pair_key[other] != key {
                        continue;
                    }
                    let mut dx = i64::from(mid_x[other]) - origin_x;
                    if dx > width {
                        dx -= doubled_width;
                    } else if dx < -width {
                        dx += doubled_width;
                    }
                    let dy = i64::from(mid_y[other]) - origin_y;
                    if (dx * dx + dy * dy) as f64 > window_squared {
                        continue;
                    }
                    let px = dx as f64 / 2.0;
                    let py = dy as f64 / 2.0;
                    points += 1;
                    sum_x += px;
                    sum_y += py;
                    sum_xx += px * px;
                    sum_yy += py * py;
                    sum_xy += px * py;
                }
            }
        }
        n += options.sample_stride;
        if points < options.min_window_edges {
            skipped += 1;
            continue;
        }
        let points = points as f64;
        let mean_x = sum_x / points;
        let mean_y = sum_y / points;
        let variance_x = sum_xx / points - mean_x * mean_x;
        let variance_y = sum_yy / points - mean_y * mean_y;
        let covariance = sum_xy / points - mean_x * mean_y;
        let difference = variance_x - variance_y;
        let smallest = (variance_x + variance_y - (difference * difference + 4.0 * covariance * covariance).sqrt()) / 2.0;
        samples += 1;
        if smallest.max(0.0).sqrt() < rms_limit {
            straight += 1;
        }
    }
    StraightnessResult { samples, straight, skipped }
}

/// Indices (ascending) of the vertices Douglas-Peucker keeps at the given tolerance.
fn simplify_polyline(xs: &[i64], ys: &[i64], tolerance: f64) -> Vec<usize> {
    let count = xs.len();
    if count <= 2 {
        return (0..count).collect();
    }
    let mut keep = vec![false; count];
    keep[0] = true;
    keep[count - 1] = true;
    let mut stack: Vec<usize> = vec![0, count - 1];
    while let Some(last) = stack.pop() {
        let first = stack.pop().expect("the stack holds pairs");
        if last <= first + 1 {
            continue;
        }
        let ax = xs[first] as f64;
        let ay = ys[first] as f64;
        let dx = xs[last] as f64 - ax;
        let dy = ys[last] as f64 - ay;
        let length = js_hypot(dx, dy);
        let mut farthest: Option<usize> = None;
        let mut farthest_distance = tolerance;
        for at in first + 1..last {
            let px = xs[at] as f64 - ax;
            let py = ys[at] as f64 - ay;
            let distance = if length == 0.0 { js_hypot(px, py) } else { (px * dy - py * dx).abs() / length };
            if distance > farthest_distance {
                farthest_distance = distance;
                farthest = Some(at);
            }
        }
        let Some(farthest) = farthest else { continue };
        keep[farthest] = true;
        stack.extend([first, farthest, farthest, last]);
    }
    (0..count).filter(|&at| keep[at]).collect()
}

struct Chain {
    xs: Vec<i64>,
    ys: Vec<i64>,
    /// Edge keys along the chain, one fewer than the vertices.
    keys: Vec<i32>,
    pair_key: i64,
}

/// The part of a chain a reported artificial run needs.
struct RunCandidate {
    chain: Rc<Chain>,
    first: usize,
    last: usize,
    edges: usize,
    natural: usize,
}

#[derive(Default)]
struct LayerAccumulators {
    long_segments: usize,
    long_edges: usize,
    long_artificial_edges: usize,
    total_chain_edges: usize,
    run_count: usize,
    run_edges: usize,
    longest_run: usize,
    runs: Vec<RunCandidate>,
}

/// Find the edge-table index of an edge key by binary search.
fn index_of_key(table: &BorderEdgeTable, key: i32) -> Option<usize> {
    let (mut low, mut high) = (0i64, table.edge_count as i64 - 1);
    while low <= high {
        let middle = (low + high) >> 1;
        let value = table.keys[middle as usize];
        if value == key {
            return Some(middle as usize);
        }
        if value < key {
            low = middle + 1;
        } else {
            high = middle - 1;
        }
    }
    None
}

/// Walk every border of the layer as chains of unit segments on the pixel-corner lattice. A
/// chain stops at a junction (a corner where the same pair of groups continues in more than one
/// way) and at the end of the border. Coordinates are unwrapped across the east-west seam.
fn trace_chains(table: &BorderEdgeTable, selection: &SelectedEdges, visit: &mut dyn FnMut(Chain)) {
    let (width, height) = (table.width as i64, table.height as i64);
    let mut visited = vec![0u8; (2 * table.width * table.height).div_ceil(8)];
    let is_visited = |visited: &[u8], key: i64| visited[(key >> 3) as usize] & (1 << (key & 7)) != 0;
    let mark = |visited: &mut [u8], key: i64| visited[(key >> 3) as usize] |= 1 << (key & 7);
    let extend = |visited: &mut Vec<u8>, start_x: i64, start_y: i64, pair_key: i64| -> (Vec<i64>, Vec<i64>, Vec<i32>) {
        let (mut xs, mut ys, mut keys) = (Vec::new(), Vec::new(), Vec::new());
        let mut ux = start_x;
        let mut cy = start_y;
        loop {
            let nx = modulo(ux, width);
            let west = if nx == 0 { width - 1 } else { nx - 1 };
            let mut found = 0;
            let (mut found_key, mut found_x, mut found_y) = (0i64, 0i64, 0i64);
            // up, down, left, right incident segments of the corner (nx, cy)
            let candidates = [
                (cy >= 1, ((cy - 1) * width + west) * 2, ux, cy - 1),
                (cy < height, (cy * width + west) * 2, ux, cy + 1),
                (cy >= 1 && cy < height, ((cy - 1) * width + west) * 2 + 1, ux - 1, cy),
                (cy >= 1 && cy < height, ((cy - 1) * width + nx) * 2 + 1, ux + 1, cy),
            ];
            for (valid, key, candidate_x, candidate_y) in candidates {
                if !valid || is_visited(visited, key) {
                    continue;
                }
                if pair_key_of(table, selection, (key >> 1) as usize, (key & 1) as i32) != pair_key {
                    continue;
                }
                found += 1;
                found_key = key;
                found_x = candidate_x;
                found_y = candidate_y;
            }
            if found != 1 {
                break;
            }
            mark(visited, found_key);
            keys.push(found_key as i32);
            xs.push(found_x);
            ys.push(found_y);
            ux = found_x;
            cy = found_y;
        }
        (xs, ys, keys)
    };
    for n in 0..selection.count() {
        let start_key = i64::from(table.keys[selection.indices[n] as usize]);
        if is_visited(&visited, start_key) {
            continue;
        }
        mark(&mut visited, start_key);
        let pixel = start_key >> 1;
        let x = pixel % width;
        let y = (pixel - x) / width;
        let pair_key = pair_key_of(table, selection, pixel as usize, (start_key & 1) as i32);
        let vertical = start_key & 1 == 0;
        let ax = if vertical { x + 1 } else { x };
        let ay = if vertical { y } else { y + 1 };
        let bx = x + 1;
        let by = y + 1;
        let (fxs, fys, fkeys) = extend(&mut visited, bx, by, pair_key);
        let (mut bxs, mut bys, mut bkeys) = extend(&mut visited, ax, ay, pair_key);
        bxs.reverse();
        bys.reverse();
        bkeys.reverse();
        let mut xs = bxs;
        xs.extend([ax, bx]);
        xs.extend(fxs);
        let mut ys = bys;
        ys.extend([ay, by]);
        ys.extend(fys);
        let mut keys = bkeys;
        keys.push(start_key as i32);
        keys.extend(fkeys);
        visit(Chain { xs, ys, keys, pair_key });
    }
}

fn run_order(left: &RunCandidate, right: &RunCandidate) -> std::cmp::Ordering {
    right.edges.cmp(&left.edges).then_with(|| left.chain.keys[left.first].cmp(&right.chain.keys[right.first])).then_with(|| left.last.cmp(&right.last))
}

fn trim_runs(accumulators: &mut LayerAccumulators, keep: usize) {
    accumulators.runs.sort_by(run_order);
    accumulators.runs.truncate(keep);
}

fn analyse_chain(table: &BorderEdgeTable, chain: Chain, accumulators: &mut LayerAccumulators, run_limit: usize) {
    let options = &table.options;
    let segments = chain.keys.len();
    let natural: Vec<u8> =
        (0..segments).map(|at| u8::from(index_of_key(table, chain.keys[at]).is_some_and(|index| table.features[index] & BORDER_NATURAL_MASK != 0))).collect();
    accumulators.total_chain_edges += segments;
    let kept = simplify_polyline(&chain.xs, &chain.ys, options.simplify_tolerance);
    for at in 1..kept.len() {
        let from = kept[at - 1];
        let to = kept[at];
        let chord = js_hypot((chain.xs[to] - chain.xs[from]) as f64, (chain.ys[to] - chain.ys[from]) as f64);
        if chord <= options.long_run_px {
            continue;
        }
        let on_feature: usize = natural[from..to].iter().map(|&v| usize::from(v)).sum();
        accumulators.long_segments += 1;
        accumulators.long_edges += to - from;
        if on_feature * 2 < to - from {
            accumulators.long_artificial_edges += to - from;
        }
    }
    let chain = Rc::new(chain);
    // Artificial runs: maximal stretches of edges on no feature, bridging short natural gaps.
    let mut start: Option<usize> = None;
    let mut end = 0usize;
    let mut gap = 0usize;
    let flush = |start: &mut Option<usize>, end: usize, accumulators: &mut LayerAccumulators| {
        let Some(first) = start.take() else { return };
        let edges = end - first + 1;
        if edges >= options.min_run_edges {
            let on_feature: usize = natural[first..=end].iter().map(|&v| usize::from(v)).sum();
            accumulators.run_count += 1;
            accumulators.run_edges += edges;
            if edges > accumulators.longest_run {
                accumulators.longest_run = edges;
            }
            if run_limit > 0 {
                accumulators.runs.push(RunCandidate { chain: Rc::clone(&chain), first, last: end, edges, natural: on_feature });
                if accumulators.runs.len() > run_limit * 8 {
                    trim_runs(accumulators, run_limit * 2);
                }
            }
        }
    };
    for (at, &flag) in natural[..segments].iter().enumerate() {
        if flag == 0 {
            if start.is_none() {
                start = Some(at);
            }
            end = at;
            gap = 0;
        } else if start.is_some() {
            gap += 1;
            if gap > options.natural_gap_edges {
                flush(&mut start, end, accumulators);
            }
        }
    }
    flush(&mut start, end, accumulators);
}

fn format_run(table: &BorderEdgeTable, candidate: &RunCandidate, label_bound: i64, names: &LabelNames) -> BorderRun {
    let RunCandidate { chain, first, last, edges, natural } = candidate;
    let width = table.width as i64;
    let (start_x, start_y) = (chain.xs[*first], chain.ys[*first]);
    let (end_x, end_y) = (chain.xs[*last + 1], chain.ys[*last + 1]);
    let chord = js_hypot((end_x - start_x) as f64, (end_y - start_y) as f64);
    let low = (chain.pair_key as f64 / label_bound as f64).floor() as i64;
    let high = chain.pair_key - low * label_bound;
    let edges_f = *edges as f64;
    BorderRun {
        sides: [names.describe(low), names.describe(high)],
        labels: [low, high],
        from: Point { x: modulo(start_x, width), y: start_y },
        to: Point { x: modulo(end_x, width), y: end_y },
        edges: *edges,
        chord: round(chord, 2),
        straight_ratio: round((chord / edges_f).min(1.0), 4),
        natural_share: round(*natural as f64 / edges_f, 4),
    }
}

fn evaluate_layer(table: &BorderEdgeTable, layer: &BorderLayerInput, paint: &mut Option<BorderRunPaint>) -> BorderLayerReport {
    let options = &table.options;
    let selection = select_edges(table, &layer.labels);
    let mut groups = std::collections::HashSet::new();
    let mut coast_edges = 0u64;
    for (id, &label) in selection.labels.iter().enumerate() {
        if label >= 0 {
            groups.insert(label);
            coast_edges += u64::from(table.coast_edges_by_province[id]);
        }
    }
    let (mut barrier_edges, mut natural_edges) = (0usize, 0usize);
    let mut feature_edges = [0usize; 5];
    for &index in &selection.indices {
        let bits = table.features[index as usize];
        if bits & BORDER_BARRIER_MASK != 0 {
            barrier_edges += 1;
        }
        if bits & BORDER_NATURAL_MASK != 0 {
            natural_edges += 1;
        }
        for feature in BORDER_FEATURES {
            if bits & feature.bit() != 0 {
                feature_edges[feature.at()] += 1;
            }
        }
    }
    let border_edges = selection.count();
    let barrier_base = if table.land_pairs == 0 { 0.0 } else { table.barrier_pairs as f64 / table.land_pairs as f64 };
    let natural_base = if table.land_pairs == 0 { 0.0 } else { table.natural_pairs as f64 / table.land_pairs as f64 };
    let no_features = !table.inputs.heights
        && !table.inputs.rivers
        && !table.inputs.terrain
        && !table.inputs.extra
        && table.pairs_by_feature[BorderFeature::LakeShore.at()] == 0;
    let status = if border_edges == 0 {
        BorderLayerStatus::NoBorders
    } else if border_edges < options.min_border_edges {
        BorderLayerStatus::TooShort
    } else if no_features || barrier_base < options.min_base_rate {
        BorderLayerStatus::NotMeaningful
    } else {
        BorderLayerStatus::Ok
    };
    let mut accumulators = LayerAccumulators::default();
    let mut straightness = StraightnessResult { samples: 0, straight: 0, skipped: 0 };
    if border_edges > 0 {
        straightness = measure_straightness(table, &selection);
        let run_limit = options.worst_run_limit;
        trace_chains(table, &selection, &mut |chain| analyse_chain(table, chain, &mut accumulators, run_limit));
    }
    trim_runs(&mut accumulators, options.worst_run_limit);
    let alignment = if border_edges == 0 { None } else { Some(barrier_edges as f64 / border_edges as f64) };
    let natural_share = if border_edges == 0 { None } else { Some(natural_edges as f64 / border_edges as f64) };
    let worst_runs: Vec<BorderRun> = accumulators.runs.iter().map(|run| format_run(table, run, selection.label_bound, &layer.names)).collect();
    if let Some(paint) = paint {
        paint.push((layer.name.clone(), accumulators.runs.iter().map(|run| run.chain.keys[run.first..=run.last].to_vec()).collect()));
    }
    let by = |feature: BorderFeature| share(feature_edges[feature.at()] as f64, border_edges as f64);
    BorderLayerReport {
        layer: layer.name.clone(),
        status,
        groups: groups.len(),
        border_edges,
        unlabelled_edges: selection.unlabelled,
        coast_edges,
        barrier: BarrierReport {
            aligned_edges: barrier_edges,
            alignment: alignment.map(|a| round(a, 4)),
            base_rate: round(barrier_base, 4),
            enrichment: match alignment {
                Some(a) if barrier_base >= options.min_base_rate => Some(round(a / barrier_base, 4)),
                _ => None,
            },
        },
        natural: NaturalReport {
            aligned_edges: natural_edges,
            share: natural_share.map(|s| round(s, 4)),
            base_rate: round(natural_base, 4),
            enrichment: match natural_share {
                Some(s) if natural_base >= options.min_base_rate => Some(round(s / natural_base, 4)),
                _ => None,
            },
            by_feature: FeatureShares {
                river: by(BorderFeature::River),
                slope: by(BorderFeature::Slope),
                lake_shore: by(BorderFeature::LakeShore),
                terrain_change: by(BorderFeature::TerrainChange),
                extra: by(BorderFeature::Extra),
            },
            share_with_coast: share((natural_edges as u64 + coast_edges) as f64, (border_edges as u64 + coast_edges) as f64),
        },
        straightness: StraightnessReport {
            samples: straightness.samples,
            straight: straightness.straight,
            skipped_short_windows: straightness.skipped,
            fraction: share(straightness.straight as f64, straightness.samples as f64),
        },
        long_runs: LongRunsReport {
            segments: accumulators.long_segments,
            edges: accumulators.long_edges,
            share: share(accumulators.long_edges as f64, accumulators.total_chain_edges as f64),
            artificial_share: share(accumulators.long_artificial_edges as f64, accumulators.total_chain_edges as f64),
        },
        artificial_runs: ArtificialRunsReport { count: accumulators.run_count, edges: accumulators.run_edges, longest_edges: accumulators.longest_run },
        worst_runs,
    }
}

/// `measureBorderNaturalness`: how natural the borders of every requested layer are.
/// Deterministic and bounded.
pub fn measure_border_naturalness<'a>(input: &BorderQualityInput<'a>, options: &BorderQualityOptions) -> Result<BorderQualityResult<'a>, MapError> {
    let table = build_border_edge_table(input, options)?;
    let mut paint = table.options.collect_paint.then(Vec::new);
    let layers: Vec<BorderLayerReport> = input.layers.iter().map(|layer| evaluate_layer(&table, layer, &mut paint)).collect();
    let mut targets = Map::new();
    for layer in &layers {
        targets.insert(layer.layer.clone(), serde_json::to_value(border_targets_for_layer(&layer.layer)).unwrap_or(Value::Null));
    }
    let report = BorderQualityReport {
        schema_version: 1,
        width: table.width,
        height: table.height,
        land_pixels: table.land_pixels,
        scope_pixels: table.scope_pixels,
        inputs: table.inputs,
        parameters: ReportParameters {
            river_radius: table.options.river_radius,
            slope_gradient: table.options.slope_gradient,
            slope_radius: table.options.slope_radius,
            sample_stride: table.options.sample_stride,
            window_radius: table.options.window_radius,
            straight_rms_px: table.options.straight_rms_px,
            simplify_tolerance: table.options.simplify_tolerance,
            long_run_px: table.options.long_run_px,
        },
        targets,
        layers,
    };
    Ok(BorderQualityResult { report, table, paint })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetMetric {
    Enrichment,
    Straightness,
    NaturalShare,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TargetFailure {
    pub metric: TargetMetric,
    pub value: Option<f64>,
    pub target: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BorderTargetCheck {
    pub layer: String,
    pub passed: bool,
    pub failures: Vec<TargetFailure>,
}

/// `checkBorderTargets`: compares a layer with targets; a metric that cannot be judged is not a
/// failure.
pub fn check_border_targets(layer: &BorderLayerReport, targets: &BorderTargets) -> BorderTargetCheck {
    let mut failures = Vec::new();
    if let (Some(minimum), Some(value)) = (targets.min_enrichment, layer.barrier.enrichment)
        && value < minimum
    {
        failures.push(TargetFailure { metric: TargetMetric::Enrichment, value: Some(value), target: minimum });
    }
    if let (Some(maximum), Some(value)) = (targets.max_straightness, layer.straightness.fraction)
        && value > maximum
    {
        failures.push(TargetFailure { metric: TargetMetric::Straightness, value: Some(value), target: maximum });
    }
    if let (Some(minimum), Some(value)) = (targets.min_natural_share, layer.natural.share)
        && value < minimum
    {
        failures.push(TargetFailure { metric: TargetMetric::NaturalShare, value: Some(value), target: minimum });
    }
    BorderTargetCheck { layer: layer.layer.clone(), passed: failures.is_empty(), failures }
}

/// A JavaScript `String(number | null)`.
pub fn js_string(value: Option<f64>) -> String {
    value.map_or_else(|| "null".to_string(), |v| v.to_string())
}

/// The failures of a layer as the review message names them.
pub fn describe_failures(check: &BorderTargetCheck) -> String {
    check
        .failures
        .iter()
        .map(|TargetFailure { metric, value, target }| match metric {
            TargetMetric::Enrichment => format!("enrichment {} is below {}", js_string(*value), target),
            TargetMetric::Straightness => format!("{} of samples are locally straight (limit {})", js_string(*value), target),
            TargetMetric::NaturalShare => format!("natural share {} is below {}", js_string(*value), target),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn map_diagnostic(code: &str, severity: Severity, message: String, details: Value) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Map, message);
    if let Value::Object(map) = details {
        diagnostic.details = Some(map);
    }
    diagnostic
}

/// `borderQualityDiagnostics`: the border validators (ADR 0059) as diagnostics: review warnings,
/// not-meaningful and missing inputs.
pub fn border_quality_diagnostics(report: &BorderQualityReport, targets: Option<&BorderTargets>) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let missing: Vec<&str> = [("heights", report.inputs.heights), ("rivers", report.inputs.rivers), ("terrain", report.inputs.terrain)]
        .into_iter()
        .filter(|(_, present)| !present)
        .map(|(name, _)| name)
        .collect();
    if !missing.is_empty() {
        diagnostics.push(map_diagnostic(
            "MAP_BORDER_INPUT_MISSING",
            Severity::Info,
            format!(
                "Border naturalness was measured without the {} bitmap{}; those features are not counted",
                missing.join(", "),
                if missing.len() > 1 { "s" } else { "" }
            ),
            json!({ "missing": missing }),
        ));
    }
    for layer in &report.layers {
        if layer.status == BorderLayerStatus::NotMeaningful {
            diagnostics.push(map_diagnostic(
                "MAP_BORDER_NOT_MEANINGFUL",
                Severity::Info,
                format!(
                    "The {} border enrichment is not meaningful: only {}% of land lies on a river, slope or lake shore",
                    layer.layer,
                    super::js_to_fixed(layer.barrier.base_rate * 100.0, 1)
                ),
                json!({ "layer": layer.layer, "baseRate": layer.barrier.base_rate }),
            ));
        }
        if matches!(layer.status, BorderLayerStatus::NoBorders | BorderLayerStatus::TooShort) {
            continue;
        }
        let layer_targets = targets.copied().unwrap_or_else(|| border_targets_for_layer(&layer.layer));
        let check = check_border_targets(layer, &layer_targets);
        if !check.passed {
            diagnostics.push(map_diagnostic(
                "MAP_BORDER_ARTIFICIAL_REVIEW",
                Severity::Warning,
                format!("The {} borders look artificial: {}", layer.layer, describe_failures(&check)),
                json!({ "layer": layer.layer, "failures": check.failures, "worstRun": layer.worst_runs.first() }),
            ));
        }
    }
    diagnostics
}

/// `borderEdgePixels`: the two pixels either side of an edge key (`pixel * 2 + direction`).
pub fn border_edge_pixels(width: usize, key: i32) -> [usize; 2] {
    let pixel = (key >> 1) as usize;
    let x = pixel % width;
    [pixel, if key & 1 == 0 { if x == width - 1 { pixel - (width - 1) } else { pixel + 1 } } else { pixel + width }]
}

/// `forEachBorderEdge`: visits every border edge of a grouping with whether it lies on a
/// natural feature.
pub fn for_each_border_edge(table: &BorderEdgeTable, labels: &[i32], visit: &mut dyn FnMut(i32, bool)) {
    let effective = effective_labels(table, labels);
    for index in 0..table.edge_count {
        let left = effective[table.province_a[index] as usize];
        let right = effective[table.province_b[index] as usize];
        if left < 0 || right < 0 || left == right {
            continue;
        }
        visit(table.keys[index], table.features[index] & BORDER_NATURAL_MASK != 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 8x6 map: province 1 left half, 2 right half (both land), 3 a lake in the bottom right.
    fn small_input<'a>(ids: &'a [i32]) -> BorderQualityInput<'a> {
        BorderQualityInput {
            width: 8,
            height: 6,
            province_ids: ids,
            province_kinds: vec![KIND_UNKNOWN, KIND_LAND, KIND_LAND, KIND_LAKE],
            layers: vec![BorderLayerInput { name: "province".into(), labels: vec![-1, 1, 2, -1], names: LabelNames::Number }],
            features: BorderFeaturePlanes::default(),
            scope: None,
        }
    }

    fn ids() -> Vec<i32> {
        let mut ids = vec![0i32; 48];
        for y in 0..6 {
            for x in 0..8 {
                ids[y * 8 + x] = if x < 4 {
                    1
                } else if y >= 4 && x >= 6 {
                    3
                } else {
                    2
                };
            }
        }
        ids
    }

    #[test]
    fn counts_the_border_edges_between_two_provinces() {
        let ids = ids();
        let input = small_input(&ids);
        let table = build_border_edge_table(&input, &BorderQualityOptions::default()).unwrap();
        // 1 | 2 meet along x = 3/4 for the six rows, and the seam joins x = 7 to x = 0.
        assert!(table.edge_count >= 6);
        assert!(table.land_pixels > 0);
        let score = score_border_assignment(&table, &input.layers[0].labels);
        assert_eq!(score.unlabelled_edges, 0);
        assert!(score.border_edges >= 6);
    }

    #[test]
    fn a_bad_option_is_refused_with_its_name() {
        let options = BorderQualityOptions { sample_stride: Some(0.0), ..Default::default() };
        let error = options.resolve().unwrap_err();
        assert_eq!(error.code, "MAP_BORDER_QUALITY_OPTION_INVALID");
        assert_eq!(error.details["option"], "sampleStride");
    }

    #[test]
    fn a_layer_needs_one_label_per_province() {
        let ids = ids();
        let mut input = small_input(&ids);
        input.layers[0].labels.truncate(2);
        let error = build_border_edge_table(&input, &BorderQualityOptions::default()).unwrap_err();
        assert_eq!(error.code, "MAP_BORDER_QUALITY_INPUT_INVALID");
    }

    #[test]
    fn the_edge_budget_refuses_a_map_with_more_edges() {
        let ids = ids();
        let input = small_input(&ids);
        let options = BorderQualityOptions { max_edges: Some(2.0), ..Default::default() };
        let error = build_border_edge_table(&input, &options).unwrap_err();
        assert_eq!(error.code, "MAP_BORDER_QUALITY_BUDGET_EXCEEDED");
    }

    #[test]
    fn a_river_along_the_border_aligns_it() {
        let ids = ids();
        let mut input = small_input(&ids);
        let mut rivers = vec![255u8; 48];
        for y in 0..6 {
            rivers[y * 8 + 3] = 3;
            rivers[y * 8 + 4] = 3;
        }
        input.features.rivers = Some(BorderPlane::from_bytes(8, 6, rivers).unwrap());
        let options = BorderQualityOptions { min_border_edges: Some(1.0), ..Default::default() };
        let result = measure_border_naturalness(&input, &options).unwrap();
        let layer = &result.report.layers[0];
        assert_eq!(layer.status, BorderLayerStatus::Ok);
        // Six river edges on x = 3|4 and, of the four seam edges x = 7|0, only the one in row 3
        // that the lake shore (radius 1) reaches: 7 of 10.
        assert_eq!(layer.barrier.alignment, Some(0.7));
        assert!(result.report.inputs.rivers);
    }

    #[test]
    fn a_plane_of_the_wrong_size_is_refused() {
        let ids = ids();
        let mut input = small_input(&ids);
        input.features.rivers = Some(BorderPlane::from_bytes(4, 4, vec![0u8; 16]).unwrap());
        let error = build_border_edge_table(&input, &BorderQualityOptions::default()).unwrap_err();
        assert_eq!(error.code, "MAP_BORDER_QUALITY_INPUT_INVALID");
        assert_eq!(error.details["plane"], "rivers");
    }

    #[test]
    fn the_scope_limits_the_measured_pixels() {
        let ids = ids();
        let mut input = small_input(&ids);
        let mut scope = vec![0u8; 48];
        for y in 0..6 {
            for x in 0..2 {
                scope[y * 8 + x] = 1;
            }
        }
        input.scope = Some(scope);
        let table = build_border_edge_table(&input, &BorderQualityOptions::default()).unwrap();
        assert_eq!(table.scope_pixels, Some(12));
        assert_eq!(table.land_pixels, 12);
    }

    #[test]
    fn simplification_keeps_the_corners_of_an_l() {
        let xs: Vec<i64> = vec![0, 1, 2, 3, 4, 4, 4, 4];
        let ys: Vec<i64> = vec![0, 0, 0, 0, 0, 1, 2, 3];
        assert_eq!(simplify_polyline(&xs, &ys, 0.5), vec![0, 4, 7]);
    }

    #[test]
    fn diagnostics_name_the_missing_bitmaps() {
        let ids = ids();
        let input = small_input(&ids);
        let result = measure_border_naturalness(&input, &BorderQualityOptions { min_border_edges: Some(1.0), ..Default::default() }).unwrap();
        let diagnostics = border_quality_diagnostics(&result.report, None);
        assert_eq!(diagnostics[0].code, "MAP_BORDER_INPUT_MISSING");
        assert!(diagnostics[0].message.contains("heights, rivers, terrain bitmaps"));
    }
}
