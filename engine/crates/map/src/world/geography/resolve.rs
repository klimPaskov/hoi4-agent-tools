//! Ported from `src/hoi4_agent_tools/map/geography/resolve.ts` (and the polygon and segment tests of
//! `geography/geometry.ts` that only it uses: `segmentsIntersect`, `SegmentGrid`,
//! `findSelfIntersection`, `ringsIntersect`, `boundsOverlap`).
//!
//! Resolve a validated geography model against a pixel frame: sort every feature by id, fill
//! documented defaults, orient rings, derive areas and cross-references, and report every defect as
//! a `MAP_GEOGRAPHY_*` diagnostic. The same input and frame always give the same model, the same
//! `hash` and the same diagnostics, whatever order the features were written in.
//!
//! The resolved model types, the ring, area, disc and polyline derivations (`ResolvedRing::oriented`,
//! `ResolvedArea::from_rings`, `ResolvedArea::disc`, `ResolvedPolyline::new`) and the raster helpers
//! live in [`crate::relief::geography`]. This file adds the diagnostics of `ringFrom`, `buildArea`
//! and `buildPolyline` around them and everything else `resolveGeography` does.

// The clamps and comparisons mirror the TS expressions one for one.
#![allow(clippy::manual_clamp)]

use std::collections::{BTreeMap, HashMap};

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, sort_diagnostics};
use serde::Serialize;
use serde_json::{Value, json};

use super::schema::{
    FeatureBaseInput, GEOGRAPHY_MAX_FEATURES, GEOGRAPHY_MAX_POINTS, GeographyModelInput, GeographyPathPointInput, GeographyPointInput, GeographyRingInput,
    RiverMouthInput, RiverSourceInput, StraitEndInput,
};
use crate::parse::text::js_number;
use crate::positions::to_fixed;
use crate::relief::classify::EdgeMode;
use crate::relief::geography::{
    Bounds, GeoPoint, GeographyFeatureKind, GeographyFrame, LakeGameplay, LakeShape, LakeTag, LandTag, PassPositionSource, PassTag, PlaceTag, PlateauEdge,
    PlateauTag, RangeBarrier, RangeProfile, RangeTag, RasterGrid, RegionSource, RegionTag, ResolvedArea, ResolvedBiome, ResolvedClimate, ResolvedGeography,
    ResolvedLake, ResolvedLand, ResolvedPass, ResolvedPlace, ResolvedPlateau, ResolvedPolyline, ResolvedRange, ResolvedRegion, ResolvedRing, ResolvedRiver,
    ResolvedRiverEnd, ResolvedRoad, ResolvedSea, ResolvedSite, ResolvedStrait, ResolvedStraitEnd, ResolvedSurface, ResolvedVolcano, RiverTag, RoadTag,
    RowStrip, SeaKind, SeaTag, SiteTag, StraitEnds, StraitRule, StraitTag, VolcanoTag, analysis_grid, area_boundary_distance, bounds_of, nearest_on_polyline,
    resolved_area_contains, sample_along, scan_area_strip, signed_area,
};
use crate::relief::math::js_round;

// =============================================================================================
// Defaults, options and results

/// Defaults of one sea.
#[derive(Debug, Clone, Copy)]
pub struct SeaDefaults {
    pub depth_class: &'static str,
    pub ice: f64,
    pub kind: SeaKind,
}

/// Defaults of one land.
#[derive(Debug, Clone, Copy)]
pub struct LandDefaults {
    pub elevation_base: f64,
    pub coast_detail: f64,
}

/// Defaults of one range.
#[derive(Debug, Clone, Copy)]
pub struct RangeDefaults {
    pub half_width: f64,
    pub peak: f64,
    pub profile: RangeProfile,
    pub asymmetry: f64,
    pub spurs: f64,
    pub barrier: RangeBarrier,
}

/// Defaults of one pass; `reach` is how far from a range a given position may lie.
#[derive(Debug, Clone, Copy)]
pub struct PassDefaults {
    pub width: f64,
    pub depth: f64,
    pub fort: f64,
    pub reach: f64,
}

/// Defaults of one volcano.
#[derive(Debug, Clone, Copy)]
pub struct VolcanoDefaults {
    pub radius: f64,
    pub peak: f64,
    pub crater_share: f64,
    pub active: bool,
}

/// Defaults of one plateau.
#[derive(Debug, Clone, Copy)]
pub struct PlateauDefaults {
    pub edge: PlateauEdge,
}

/// Defaults of one river.
#[derive(Debug, Clone, Copy)]
pub struct RiverDefaults {
    pub size: f64,
    pub delta: bool,
}

/// Defaults of one lake.
#[derive(Debug, Clone, Copy)]
pub struct LakeDefaults {
    pub depth_class: &'static str,
    pub gameplay: LakeGameplay,
}

/// Defaults of one biome.
#[derive(Debug, Clone, Copy)]
pub struct BiomeDefaults {
    pub density: f64,
    pub z: f64,
}

/// Defaults of one strait.
#[derive(Debug, Clone, Copy)]
pub struct StraitDefaults {
    pub rule: StraitRule,
    pub width: f64,
}

/// Defaults of one site.
#[derive(Debug, Clone, Copy)]
pub struct SiteDefaults {
    pub importance: f64,
}

/// Defaults of one road.
#[derive(Debug, Clone, Copy)]
pub struct RoadDefaults {
    pub importance: f64,
}

/// Defaults of the climate.
#[derive(Debug, Clone, Copy)]
pub struct ClimateDefaults {
    pub wind_from: f64,
    pub temperature_warm: f64,
    pub temperature_cold: f64,
    pub warm_band_y: f64,
    pub rain_scale: f64,
    pub seasonality: f64,
}

/// `GEOGRAPHY_DEFAULTS`: the values the resolved model uses where the input leaves a field out.
/// Part of the contract.
#[derive(Debug, Clone, Copy)]
pub struct GeographyDefaults {
    pub sea: SeaDefaults,
    pub land: LandDefaults,
    pub range: RangeDefaults,
    pub pass: PassDefaults,
    pub volcano: VolcanoDefaults,
    pub plateau: PlateauDefaults,
    pub river: RiverDefaults,
    pub lake: LakeDefaults,
    pub biome: BiomeDefaults,
    pub strait: StraitDefaults,
    pub strait_reach: f64,
    pub lake_shore_reach: f64,
    pub site: SiteDefaults,
    pub road: RoadDefaults,
    pub land_tolerance: f64,
    pub climate: ClimateDefaults,
}

pub const GEOGRAPHY_DEFAULTS: GeographyDefaults = GeographyDefaults {
    sea: SeaDefaults { depth_class: "open", ice: 0.0, kind: SeaKind::Sea },
    land: LandDefaults { elevation_base: 0.15, coast_detail: 0.5 },
    range: RangeDefaults { half_width: 0.012, peak: 0.7, profile: RangeProfile::Ridge, asymmetry: 0.0, spurs: 0.5, barrier: RangeBarrier::None },
    pass: PassDefaults { width: 0.006, depth: 0.6, fort: 0.0, reach: 0.02 },
    volcano: VolcanoDefaults { radius: 0.01, peak: 0.85, crater_share: 0.2, active: false },
    plateau: PlateauDefaults { edge: PlateauEdge::Ramp },
    river: RiverDefaults { size: 3.0, delta: false },
    lake: LakeDefaults { depth_class: "open", gameplay: LakeGameplay::Lake },
    biome: BiomeDefaults { density: 0.6, z: 0.0 },
    strait: StraitDefaults { rule: StraitRule::Open, width: 0.01 },
    strait_reach: 0.1,
    lake_shore_reach: 0.01,
    site: SiteDefaults { importance: 1.0 },
    road: RoadDefaults { importance: 1.0 },
    land_tolerance: 0.003,
    climate: ClimateDefaults { wind_from: 270.0, temperature_warm: 24.0, temperature_cold: -10.0, warm_band_y: 0.5, rain_scale: 1.0, seasonality: 0.5 },
};

/// Edge policy the validator may enforce; mirrors the `edge` option of world generation.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GeographyEdgePolicy {
    pub mode: Option<EdgeMode>,
    /// Pixels kept free of land east and west; default `max(192, 4% of width)`.
    pub band_px: Option<f64>,
    /// Pixels kept free of land north and south; default 64.
    pub polar_px: Option<f64>,
}

/// `GeographyResolveOptions`.
#[derive(Debug, Clone, PartialEq)]
pub struct GeographyResolveOptions {
    pub frame: GeographyFrame,
    /// A reference image supplies the coast, so a model without lands is acceptable.
    pub has_reference: bool,
    pub edge: Option<GeographyEdgePolicy>,
    pub operation_id: Option<String>,
}

impl GeographyResolveOptions {
    /// Options for `frame` with every other field at its TS default (absent).
    pub fn new(frame: GeographyFrame) -> Self {
        Self { frame, has_reference: false, edge: None, operation_id: None }
    }
}

/// Pixels kept free of land at the edges (`edgeBand`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeBand {
    pub west_east_px: f64,
    pub north_south_px: f64,
}

/// `GeographyResolution`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeographyResolution {
    pub geography: ResolvedGeography,
    /// Sorted, bounded, deterministic.
    pub diagnostics: Vec<Diagnostic>,
    /// No error diagnostics: the model may be used for synthesis.
    pub valid: bool,
    pub edge_band: EdgeBand,
}

pub const GEOGRAPHY_DIAGNOSTIC_LIMIT: usize = 1_000;

// =============================================================================================
// geometry.ts: segments, the segment grid, self-intersection and ring intersection

/// `boundsOverlap`.
pub fn bounds_overlap(a: &Bounds, b: &Bounds) -> bool {
    a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1
}

fn orientation(ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64) -> i8 {
    let value = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

fn on_segment(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> bool {
    px >= f64::min(ax, bx) && px <= f64::max(ax, bx) && py >= f64::min(ay, by) && py <= f64::max(ay, by)
}

/// Closed segments `ab` and `cd` share at least one point (touching and overlapping count).
#[allow(clippy::too_many_arguments)]
pub fn segments_intersect(ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64, dx: f64, dy: f64) -> bool {
    let o1 = orientation(ax, ay, bx, by, cx, cy);
    let o2 = orientation(ax, ay, bx, by, dx, dy);
    let o3 = orientation(cx, cy, dx, dy, ax, ay);
    let o4 = orientation(cx, cy, dx, dy, bx, by);
    if o1 != o2 && o3 != o4 {
        return true;
    }
    (o1 == 0 && on_segment(ax, ay, bx, by, cx, cy))
        || (o2 == 0 && on_segment(ax, ay, bx, by, dx, dy))
        || (o3 == 0 && on_segment(cx, cy, dx, dy, ax, ay))
        || (o4 == 0 && on_segment(cx, cy, dx, dy, bx, by))
}

/// Uniform grid over segments, so intersection tests stay near-linear on long rings.
pub struct SegmentGrid<'a> {
    cells: HashMap<usize, Vec<usize>>,
    size: usize,
    min_x: f64,
    min_y: f64,
    cell_width: f64,
    cell_height: f64,
    xs: &'a [f64],
    ys: &'a [f64],
    closed: bool,
}

impl<'a> SegmentGrid<'a> {
    pub fn new(xs: &'a [f64], ys: &'a [f64], closed: bool, bounds: &Bounds) -> Self {
        let n = xs.len();
        let segments = if closed { n } else { n.saturating_sub(1) };
        let size = f64::max(1.0, f64::min(64.0, (segments as f64).sqrt().ceil())) as usize;
        let mut grid = Self {
            cells: HashMap::new(),
            size,
            min_x: bounds.x0,
            min_y: bounds.y0,
            cell_width: f64::max((bounds.x1 - bounds.x0) / size as f64, 1e-12),
            cell_height: f64::max((bounds.y1 - bounds.y0) / size as f64, 1e-12),
            xs,
            ys,
            closed,
        };
        for segment in 0..segments {
            let (ax, ay, bx, by) = grid.endpoints(segment);
            let (cx0, cx1) = grid.span(f64::min(ax, bx), f64::max(ax, bx), grid.min_x, grid.cell_width);
            let (cy0, cy1) = grid.span(f64::min(ay, by), f64::max(ay, by), grid.min_y, grid.cell_height);
            for cy in cy0..=cy1 {
                for cx in cx0..=cx1 {
                    let key = cy * grid.size + cx;
                    grid.cells.entry(key).or_default().push(segment);
                }
            }
        }
        grid
    }

    pub fn segment_count(&self) -> usize {
        if self.closed { self.xs.len() } else { self.xs.len().saturating_sub(1) }
    }

    pub fn endpoints(&self, segment: usize) -> (f64, f64, f64, f64) {
        let next = (segment + 1) % self.xs.len();
        (self.xs[segment], self.ys[segment], self.xs[next], self.ys[next])
    }

    fn span(&self, low: f64, high: f64, origin: f64, cell: f64) -> (usize, usize) {
        let clamp = |value: f64| f64::max(0.0, f64::min(self.size as f64 - 1.0, value)) as usize;
        (clamp(((low - origin) / cell).floor()), clamp(((high - origin) / cell).floor()))
    }

    /// Visit candidate segments that share a grid cell with the box; stop when `visit` returns true.
    pub fn candidates(&self, x0: f64, y0: f64, x1: f64, y1: f64, visit: &mut dyn FnMut(usize) -> bool) -> bool {
        let (cx0, cx1) = self.span(x0, x1, self.min_x, self.cell_width);
        let (cy0, cy1) = self.span(y0, y1, self.min_y, self.cell_height);
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                let Some(list) = self.cells.get(&(cy * self.size + cx)) else { continue };
                for &segment in list {
                    if visit(segment) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// First pair of segments that cross, touch or overlap, ignoring neighbours that only share their
/// common vertex. A spike (a segment that doubles back on its neighbour) counts as an overlap.
pub fn find_self_intersection(xs: &[f64], ys: &[f64], closed: bool) -> Option<(usize, usize)> {
    let n = xs.len();
    let segments = if closed { n } else { n.saturating_sub(1) };
    if segments < 2 {
        return None;
    }
    let grid = SegmentGrid::new(xs, ys, closed, &bounds_of(xs, ys));
    for i in 0..segments {
        let (ax, ay, bx, by) = grid.endpoints(i);
        let mut found: Option<(usize, usize)> = None;
        grid.candidates(f64::min(ax, bx), f64::min(ay, by), f64::max(ax, bx), f64::max(ay, by), &mut |j| {
            if j <= i {
                return false;
            }
            let adjacent = j == i + 1 || (closed && i == 0 && j == segments - 1);
            let (cx, cy, dx, dy) = grid.endpoints(j);
            if adjacent {
                // Neighbours legitimately meet at one vertex; they overlap when they double back.
                let (sx, sy, ux, uy, vx, vy) = if j == i + 1 { (bx, by, ax, ay, dx, dy) } else { (ax, ay, bx, by, cx, cy) };
                let cross = (ux - sx) * (vy - sy) - (uy - sy) * (vx - sx);
                let dot = (ux - sx) * (vx - sx) + (uy - sy) * (vy - sy);
                if cross == 0.0 && dot > 0.0 {
                    found = Some((i, j));
                    return true;
                }
                return false;
            }
            if segments_intersect(ax, ay, bx, by, cx, cy, dx, dy) {
                found = Some((i, j));
                return true;
            }
            false
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// True when any segment of ring `a` meets any segment of ring `b`.
pub fn rings_intersect(axs: &[f64], ays: &[f64], bxs: &[f64], bys: &[f64]) -> bool {
    let bounds_a = bounds_of(axs, ays);
    let bounds_b = bounds_of(bxs, bys);
    if !bounds_overlap(&bounds_a, &bounds_b) {
        return false;
    }
    let grid = SegmentGrid::new(axs, ays, true, &bounds_a);
    let n = bxs.len();
    for index in 0..n {
        let next = (index + 1) % n;
        let (cx, cy, dx, dy) = (bxs[index], bys[index], bxs[next], bys[next]);
        let hit = grid.candidates(f64::min(cx, dx), f64::min(cy, dy), f64::max(cx, dx), f64::max(cy, dy), &mut |segment| {
            let (ax, ay, bx, by) = grid.endpoints(segment);
            segments_intersect(ax, ay, bx, by, cx, cy, dx, dy)
        });
        if hit {
            return true;
        }
    }
    false
}

// =============================================================================================
// Diagnostics sink and small helpers

struct Sink {
    found: Vec<Diagnostic>,
    operation_id: Option<String>,
}

impl Sink {
    fn add(&mut self, code: &str, severity: Severity, message: String, details: Value) {
        let mut diagnostic = Diagnostic::new(code, severity, Category::Map, message);
        diagnostic.operation_id = self.operation_id.clone();
        diagnostic.details = match details {
            Value::Object(members) => Some(members),
            _ => None,
        };
        self.found.push(diagnostic);
    }
}

fn kind_name(kind: GeographyFeatureKind) -> &'static str {
    use GeographyFeatureKind as K;
    match kind {
        K::Sea => "sea",
        K::Land => "land",
        K::Region => "region",
        K::Range => "range",
        K::Pass => "pass",
        K::Volcano => "volcano",
        K::Plateau => "plateau",
        K::River => "river",
        K::Lake => "lake",
        K::Biome => "biome",
        K::Strait => "strait",
        K::Site => "site",
        K::Road => "road",
        K::Place => "place",
    }
}

fn surface_name(surface: &ResolvedSurface) -> &'static str {
    match surface {
        ResolvedSurface::Land { .. } => "land",
        ResolvedSurface::Lake { .. } => "lake",
        ResolvedSurface::Sea { .. } => "sea",
        ResolvedSurface::OpenWater => "open-water",
    }
}

/// `findSurface`: lakes carve land, land beats sea, a point in no feature is open water.
fn find_surface(lakes: &[ResolvedLake], lands: &[ResolvedLand], seas: &[ResolvedSea], x: f64, y: f64) -> ResolvedSurface {
    if let Some(lake) = lakes.iter().find(|lake| resolved_area_contains(&lake.area, x, y)) {
        return ResolvedSurface::Lake { id: lake.id.clone() };
    }
    if let Some(land) = lands.iter().find(|land| resolved_area_contains(&land.area, x, y)) {
        return ResolvedSurface::Land { id: land.id.clone() };
    }
    if let Some(sea) = seas.iter().find(|sea| resolved_area_contains(&sea.area, x, y)) {
        return ResolvedSurface::Sea { id: sea.id.clone() };
    }
    ResolvedSurface::OpenWater
}

fn sorted_unique(values: Option<&Vec<String>>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for value in values.into_iter().flatten() {
        if !seen.contains(value) {
            seen.push(value.clone());
        }
    }
    seen.sort_by(|a, b| compare_code_units(a, b));
    seen
}

fn segment_length(a: GeoPoint, b: GeoPoint, frame: GeographyFrame) -> f64 {
    let dx = b.x - a.x;
    let dy = (b.y - a.y) * (frame.height as f64 / frame.width as f64);
    (dx * dx + dy * dy).sqrt()
}

fn pair_key(a: usize, b: usize) -> usize {
    if a < b { a * 65_536 + b } else { b * 65_536 + a }
}

fn all_collinear(xs: &[f64], ys: &[f64]) -> bool {
    for index in 2..xs.len() {
        let cross = (xs[1] - xs[0]) * (ys[index] - ys[0]) - (ys[1] - ys[0]) * (xs[index] - xs[0]);
        if cross.abs() > 1e-15 {
            return false;
        }
    }
    true
}

/// A path vertex with its optional overrides.
struct PathVertex {
    x: f64,
    y: f64,
    half_width: Option<f64>,
    peak: Option<f64>,
}

impl From<&GeographyPathPointInput> for PathVertex {
    fn from(point: &GeographyPathPointInput) -> Self {
        match point {
            GeographyPathPointInput::Object(p) => PathVertex { x: p.x, y: p.y, half_width: p.half_width, peak: p.peak },
            GeographyPathPointInput::Pair([x, y]) => PathVertex { x: *x, y: *y, half_width: None, peak: None },
        }
    }
}

impl From<&GeographyPointInput> for PathVertex {
    fn from(point: &GeographyPointInput) -> Self {
        let p = point.to_point();
        PathVertex { x: p.x, y: p.y, half_width: None, peak: None }
    }
}

// =============================================================================================
// ringFrom, buildArea, buildPolyline

fn ring_from(points: &[GeographyPointInput], outer: bool, label: &str, sink: &mut Sink, feature_id: &str) -> Option<ResolvedRing> {
    let mut xs: Vec<f64> = Vec::new();
    let mut ys: Vec<f64> = Vec::new();
    let mut duplicates = 0usize;
    for raw in points {
        let GeoPoint { x, y } = raw.to_point();
        if !xs.is_empty() && xs[xs.len() - 1] == x && ys[ys.len() - 1] == y {
            duplicates += 1;
            continue;
        }
        xs.push(x);
        ys.push(y);
    }
    if xs.len() > 1 && xs[0] == xs[xs.len() - 1] && ys[0] == ys[ys.len() - 1] {
        xs.pop();
        ys.pop();
        duplicates += 1;
    }
    if duplicates > 0 {
        sink.add(
            "MAP_GEOGRAPHY_RING_DUPLICATE_VERTEX",
            Severity::Warning,
            format!("{label} of {feature_id} repeats {duplicates} vertex(es), including a closing copy of the first; the ring is closed implicitly, so they were removed"),
            json!({ "featureId": feature_id, "duplicates": duplicates }),
        );
    }
    let area = signed_area(&xs, &ys);
    // A crossing ring (a bowtie can have a zero shoelace sum) is reported as such, not as empty.
    let collinear = xs.len() >= 3 && all_collinear(&xs, &ys);
    let crossing = xs.len() >= 3 && !collinear && find_self_intersection(&xs, &ys, true).is_some();
    if crossing {
        sink.add(
            "MAP_GEOGRAPHY_RING_SELF_INTERSECTION",
            Severity::Error,
            format!("{label} of {feature_id} crosses, touches or doubles back on itself"),
            json!({ "featureId": feature_id }),
        );
    }
    if xs.len() < 3 || collinear || (!crossing && area.abs() < 1e-12) {
        sink.add(
            "MAP_GEOGRAPHY_RING_DEGENERATE",
            Severity::Error,
            format!("{label} of {feature_id} has fewer than 3 distinct vertices or no area"),
            json!({ "featureId": feature_id, "vertices": xs.len() }),
        );
        return None;
    }
    // Orient outers with a positive shoelace sum and holes with a negative one.
    Some(ResolvedRing::oriented(xs, ys, outer))
}

fn ring_inside(inner: &ResolvedRing, outer: &ResolvedRing) -> bool {
    crate::relief::geography::ring_contains(&outer.xs, &outer.ys, inner.xs[0], inner.ys[0])
}

fn overlap(a: &ResolvedRing, b: &ResolvedRing) -> bool {
    rings_intersect(&a.xs, &a.ys, &b.xs, &b.ys) || ring_inside(a, b) || ring_inside(b, a)
}

fn build_area(feature_id: &str, polygons: &[GeographyRingInput], holes: &[GeographyRingInput], sink: &mut Sink) -> Option<ResolvedArea> {
    let mut outers: Vec<ResolvedRing> = Vec::new();
    let mut hole_rings: Vec<ResolvedRing> = Vec::new();
    for (index, polygon) in polygons.iter().enumerate() {
        if let Some(ring) = ring_from(polygon, true, &format!("Polygon {}", index + 1), sink, feature_id) {
            outers.push(ring);
        }
    }
    for (index, hole) in holes.iter().enumerate() {
        if let Some(ring) = ring_from(hole, false, &format!("Hole {}", index + 1), sink, feature_id) {
            hole_rings.push(ring);
        }
    }
    if outers.is_empty() {
        return None;
    }
    for i in 0..outers.len() {
        for j in i + 1..outers.len() {
            if overlap(&outers[i], &outers[j]) {
                sink.add(
                    "MAP_GEOGRAPHY_POLYGONS_OVERLAP",
                    Severity::Error,
                    format!("Polygons {} and {} of {feature_id} overlap or touch; describe one shape per polygon and use holes for cut-outs", i + 1, j + 1),
                    json!({ "featureId": feature_id, "polygons": [i + 1, j + 1] }),
                );
            }
        }
    }
    for (index, hole) in hole_rings.iter().enumerate() {
        let container = outers.iter().find(|outer| ring_inside(hole, outer) && !rings_intersect(&outer.xs, &outer.ys, &hole.xs, &hole.ys));
        if container.is_none() {
            sink.add(
                "MAP_GEOGRAPHY_HOLE_OUTSIDE",
                Severity::Error,
                format!("Hole {} of {feature_id} is not strictly inside one polygon", index + 1),
                json!({ "featureId": feature_id, "hole": index + 1 }),
            );
        }
        for other in index + 1..hole_rings.len() {
            if overlap(hole, &hole_rings[other]) {
                sink.add(
                    "MAP_GEOGRAPHY_POLYGONS_OVERLAP",
                    Severity::Error,
                    format!("Holes {} and {} of {feature_id} overlap or touch", index + 1, other + 1),
                    json!({ "featureId": feature_id, "holes": [index + 1, other + 1] }),
                );
            }
        }
    }
    ResolvedArea::from_rings(outers, hole_rings)
}

fn build_polyline(
    feature_id: &str,
    raw: &[PathVertex],
    closed: bool,
    default_half_width: f64,
    default_peak: f64,
    frame: GeographyFrame,
    sink: &mut Sink,
) -> Option<ResolvedPolyline> {
    let mut xs: Vec<f64> = Vec::new();
    let mut ys: Vec<f64> = Vec::new();
    let mut half_width: Vec<f64> = Vec::new();
    let mut peak: Vec<f64> = Vec::new();
    let mut duplicates = 0usize;
    for point in raw {
        if !xs.is_empty() && xs[xs.len() - 1] == point.x && ys[ys.len() - 1] == point.y {
            duplicates += 1;
            continue;
        }
        xs.push(point.x);
        ys.push(point.y);
        half_width.push(point.half_width.unwrap_or(default_half_width));
        peak.push(point.peak.unwrap_or(default_peak));
    }
    if closed && xs.len() > 1 && xs[0] == xs[xs.len() - 1] && ys[0] == ys[ys.len() - 1] {
        xs.pop();
        ys.pop();
        half_width.pop();
        peak.pop();
        duplicates += 1;
    }
    if duplicates > 0 {
        sink.add(
            "MAP_GEOGRAPHY_PATH_DUPLICATE_VERTEX",
            Severity::Warning,
            format!("Path of {feature_id} repeats {duplicates} consecutive vertex(es); they were removed"),
            json!({ "featureId": feature_id, "duplicates": duplicates }),
        );
    }
    let needed = if closed { 3 } else { 2 };
    if xs.len() < needed {
        sink.add(
            "MAP_GEOGRAPHY_PATH_DEGENERATE",
            Severity::Error,
            format!("Path of {feature_id} needs at least {needed} distinct vertices"),
            json!({ "featureId": feature_id, "vertices": xs.len() }),
        );
        return None;
    }
    if find_self_intersection(&xs, &ys, closed).is_some() {
        sink.add("MAP_GEOGRAPHY_PATH_SELF_INTERSECTION", Severity::Warning, format!("Path of {feature_id} crosses itself"), json!({ "featureId": feature_id }));
    }
    Some(ResolvedPolyline::new(xs, ys, half_width, peak, closed, frame))
}

// =============================================================================================
// Counting, hashing and truncating

fn ring_total(rings: Option<&Vec<GeographyRingInput>>) -> usize {
    rings.map_or(0, |rings| rings.iter().map(Vec::len).sum())
}

fn count_points(model: &GeographyModelInput) -> usize {
    let mut total = 0;
    for item in model.seas.iter().flatten() {
        total += ring_total(Some(&item.polygons)) + ring_total(item.holes.as_ref());
    }
    for item in model.lands.iter().flatten() {
        total += ring_total(Some(&item.polygons)) + ring_total(item.holes.as_ref());
    }
    for item in model.regions.iter().flatten() {
        total += ring_total(item.polygons.as_ref()) + ring_total(item.holes.as_ref());
    }
    for item in model.plateaus.iter().flatten() {
        total += ring_total(Some(&item.polygons)) + ring_total(item.holes.as_ref());
    }
    for item in model.lakes.iter().flatten() {
        total += ring_total(item.polygons.as_ref()) + ring_total(item.holes.as_ref());
    }
    for item in model.biomes.iter().flatten() {
        total += ring_total(Some(&item.polygons)) + ring_total(item.holes.as_ref());
    }
    for range in model.ranges.iter().flatten() {
        total += range.path.len();
    }
    for river in model.rivers.iter().flatten() {
        total += 2 + river.via.as_ref().map_or(0, Vec::len);
    }
    total += model.volcanoes.as_ref().map_or(0, Vec::len) + model.sites.as_ref().map_or(0, Vec::len);
    total += model.places.as_ref().map_or(0, Vec::len) + model.passes.as_ref().map_or(0, Vec::len);
    for road in model.roads.iter().flatten() {
        total += road.path.len();
    }
    for strait in model.straits.iter().flatten() {
        total += 2 + strait.path.as_ref().map_or(0, Vec::len);
    }
    total
}

fn feature_count(model: &GeographyModelInput) -> usize {
    fn len<T>(list: &Option<Vec<T>>) -> usize {
        list.as_ref().map_or(0, Vec::len)
    }
    len(&model.seas)
        + len(&model.lands)
        + len(&model.regions)
        + len(&model.ranges)
        + len(&model.passes)
        + len(&model.volcanoes)
        + len(&model.plateaus)
        + len(&model.rivers)
        + len(&model.lakes)
        + len(&model.biomes)
        + len(&model.straits)
        + len(&model.sites)
        + len(&model.roads)
        + len(&model.places)
}

fn ring_value(ring: &ResolvedRing) -> Value {
    Value::Array(ring.xs.iter().zip(&ring.ys).map(|(x, y)| json!([x, y])).collect())
}

fn area_fields(area: &ResolvedArea) -> Vec<(&'static str, Value)> {
    vec![("polygons", Value::Array(area.outers.iter().map(ring_value).collect())), ("holes", Value::Array(area.holes.iter().map(ring_value).collect()))]
}

fn line_fields(line: &ResolvedPolyline) -> Vec<(&'static str, Value)> {
    let points: Vec<Value> = (0..line.xs.len()).map(|index| json!([line.xs[index], line.ys[index], line.half_width[index], line.peak[index]])).collect();
    vec![("closed", json!(line.closed)), ("points", Value::Array(points))]
}

fn base_fields(id: &str, name: &Option<String>, tags: &[String], note: &Option<String>) -> Vec<(&'static str, Value)> {
    let mut fields = vec![("id", json!(id)), ("tags", json!(tags))];
    if let Some(name) = name {
        fields.push(("name", json!(name)));
    }
    if let Some(note) = note {
        fields.push(("note", json!(note)));
    }
    fields
}

fn object(fields: Vec<(&'static str, Value)>) -> Value {
    Value::Object(fields.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

fn river_end_value(end: &ResolvedRiverEnd) -> Value {
    match end {
        ResolvedRiverEnd::Point { x, y } => json!({ "x": x, "y": y }),
        ResolvedRiverEnd::Lake { id, .. } => json!({ "lake": id }),
        ResolvedRiverEnd::Sea { id } => json!({ "sea": id }),
        ResolvedRiverEnd::River { id } => json!({ "river": id }),
    }
}

fn strait_end_value(end: &ResolvedStraitEnd) -> Value {
    match end {
        ResolvedStraitEnd::Point { x, y, .. } => json!({ "x": x, "y": y }),
        ResolvedStraitEnd::Land { id } => json!({ "land": id }),
    }
}

fn point_value(point: &GeoPoint) -> Value {
    json!({ "x": point.x, "y": point.y })
}

/// Plain-object form of the resolved model: primary fields only, arrays sorted, no derived data.
fn canonical_model(geography: &ResolvedGeography) -> Value {
    let frame = json!({ "width": geography.frame.width, "height": geography.frame.height });
    let mut root: Vec<(&'static str, Value)> = vec![("version", json!(1)), ("frame", frame)];
    if let Some(name) = &geography.name {
        root.push(("name", json!(name)));
    }
    if let Some(description) = &geography.description {
        root.push(("description", json!(description)));
    }
    let seas: Vec<Value> = geography
        .seas
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(area_fields(&f.area));
            fields.push(("depthClass", json!(f.depth_class)));
            fields.push(("ice", json!(f.ice)));
            fields.push(("kind", serde_json::to_value(f.sea_kind).unwrap_or(Value::Null)));
            object(fields)
        })
        .collect();
    root.push(("seas", Value::Array(seas)));
    let lands: Vec<Value> = geography
        .lands
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(area_fields(&f.area));
            if let Some(kind) = f.land_kind {
                fields.push(("kind", serde_json::to_value(kind).unwrap_or(Value::Null)));
            }
            if f.region_source == Some(RegionSource::Explicit)
                && let Some(region) = &f.region_id
            {
                fields.push(("region", json!(region)));
            }
            if let Some(biome) = &f.biome {
                fields.push(("biome", json!(biome)));
            }
            if let Some(fertility) = f.fertility {
                fields.push(("fertility", json!(fertility)));
            }
            fields.push(("elevationBase", json!(f.elevation_base)));
            fields.push(("coastDetail", json!(f.coast_detail)));
            object(fields)
        })
        .collect();
    root.push(("lands", Value::Array(lands)));
    let regions: Vec<Value> = geography
        .regions
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            if let Some(area) = &f.area {
                fields.extend(area_fields(area));
            }
            if let Some(terrain) = &f.terrain {
                fields.push(("terrain", Value::Object(terrain.iter().map(|(key, share)| (key.clone(), json!(share))).collect())));
            }
            if let Some(per_state) = &f.provinces_per_state {
                fields.push(("provincesPerState", json!(per_state)));
            }
            if let Some(px) = f.province_area_px {
                fields.push(("provinceAreaPx", json!(px)));
            }
            object(fields)
        })
        .collect();
    root.push(("regions", Value::Array(regions)));
    let ranges: Vec<Value> = geography
        .ranges
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(line_fields(&f.path));
            fields.push(("profile", serde_json::to_value(f.profile).unwrap_or(Value::Null)));
            fields.push(("asymmetry", json!(f.asymmetry)));
            if let Some(snowline) = f.snowline {
                fields.push(("snowline", json!(snowline)));
            }
            fields.push(("spurs", json!(f.spurs)));
            fields.push(("barrier", serde_json::to_value(f.barrier).unwrap_or(Value::Null)));
            object(fields)
        })
        .collect();
    root.push(("ranges", Value::Array(ranges)));
    let passes: Vec<Value> = geography
        .passes
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.push(("range", json!(f.range_id)));
            fields.push(("at", json!(f.at)));
            fields.push(("width", json!(f.width)));
            fields.push(("depth", json!(f.depth)));
            fields.push(("fort", json!(f.fort)));
            object(fields)
        })
        .collect();
    root.push(("passes", Value::Array(passes)));
    let volcanoes: Vec<Value> = geography
        .volcanoes
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.push(("at", point_value(&f.at)));
            fields.push(("radius", json!(f.radius)));
            fields.push(("peak", json!(f.peak)));
            fields.push(("crater", json!(f.crater)));
            fields.push(("active", json!(f.active)));
            object(fields)
        })
        .collect();
    root.push(("volcanoes", Value::Array(volcanoes)));
    let plateaus: Vec<Value> = geography
        .plateaus
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(area_fields(&f.area));
            fields.push(("height", json!(f.height)));
            fields.push(("edge", serde_json::to_value(f.edge).unwrap_or(Value::Null)));
            object(fields)
        })
        .collect();
    root.push(("plateaus", Value::Array(plateaus)));
    let rivers: Vec<Value> = geography
        .rivers
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.push(("source", river_end_value(&f.source)));
            fields.push(("mouth", river_end_value(&f.mouth)));
            fields.push(("via", Value::Array(f.via.iter().map(point_value).collect())));
            fields.push(("size", json!(f.size)));
            fields.push(("delta", json!(f.delta)));
            object(fields)
        })
        .collect();
    root.push(("rivers", Value::Array(rivers)));
    let lakes: Vec<Value> = geography
        .lakes
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(area_fields(&f.area));
            fields.push(("shape", serde_json::to_value(f.shape).unwrap_or(Value::Null)));
            fields.push(("depthClass", json!(f.depth_class)));
            if let Some(outflow) = &f.outflow_id {
                fields.push(("outflow", json!(outflow)));
            }
            fields.push(("gameplay", serde_json::to_value(f.gameplay).unwrap_or(Value::Null)));
            object(fields)
        })
        .collect();
    root.push(("lakes", Value::Array(lakes)));
    let biomes: Vec<Value> = geography
        .biomes
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(area_fields(&f.area));
            fields.push(("kind", json!(f.biome)));
            fields.push(("density", json!(f.density)));
            if let Some(fertility) = f.fertility {
                fields.push(("fertility", json!(fertility)));
            }
            fields.push(("z", json!(f.z)));
            object(fields)
        })
        .collect();
    root.push(("biomes", Value::Array(biomes)));
    let straits: Vec<Value> = geography
        .straits
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.push(("between", Value::Array(f.between.iter().map(strait_end_value).collect())));
            fields.push(("ends", serde_json::to_value(f.ends).unwrap_or(Value::Null)));
            if let Some(path) = &f.path {
                fields.push(("path", Value::Array(path.iter().map(|point| json!([point.x, point.y])).collect())));
            }
            fields.push(("rule", serde_json::to_value(f.rule).unwrap_or(Value::Null)));
            fields.push(("width", json!(f.width)));
            object(fields)
        })
        .collect();
    root.push(("straits", Value::Array(straits)));
    let sites: Vec<Value> = geography
        .sites
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.push(("kind", json!(f.site_kind)));
            fields.push(("at", point_value(&f.at)));
            fields.push(("importance", json!(f.importance)));
            if let Some(country) = &f.country {
                fields.push(("country", json!(country)));
            }
            fields.push(("onWater", json!(f.on_water)));
            if let Some(lake) = &f.lake_id {
                fields.push(("lake", json!(lake)));
            }
            object(fields)
        })
        .collect();
    root.push(("sites", Value::Array(sites)));
    let roads: Vec<Value> = geography
        .roads
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.extend(line_fields(&f.path));
            fields.push(("importance", json!(f.importance)));
            object(fields)
        })
        .collect();
    root.push(("roads", Value::Array(roads)));
    let places: Vec<Value> = geography
        .places
        .iter()
        .map(|f| {
            let mut fields = base_fields(&f.id, &f.name, &f.tags, &f.note);
            fields.push(("kind", json!(f.place_kind)));
            fields.push(("at", point_value(&f.at)));
            object(fields)
        })
        .collect();
    root.push(("places", Value::Array(places)));
    root.push(("climate", serde_json::to_value(geography.climate).unwrap_or(Value::Null)));
    object(root)
}

fn limit_diagnostics(sorted: Vec<Diagnostic>) -> Vec<Diagnostic> {
    if sorted.len() <= GEOGRAPHY_DIAGNOSTIC_LIMIT {
        return sorted;
    }
    let mut kept = sorted;
    let omitted = kept.split_off(GEOGRAPHY_DIAGNOSTIC_LIMIT - 1);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in &omitted {
        *counts.entry(item.code.clone()).or_insert(0) += 1;
    }
    let worst = if omitted.iter().any(|d| d.severity.blocks()) {
        Severity::Error
    } else if omitted.iter().any(|d| d.severity == Severity::Warning) {
        Severity::Warning
    } else {
        Severity::Info
    };
    let mut truncated =
        Diagnostic::new("MAP_GEOGRAPHY_DIAGNOSTICS_TRUNCATED", worst, Category::Map, format!("{} further geography diagnostics were omitted", omitted.len()));
    truncated.details = match json!({ "omitted": omitted.len(), "byCode": counts }) {
        Value::Object(members) => Some(members),
        _ => None,
    };
    kept.push(truncated);
    kept
}

// =============================================================================================
// resolveGeography

/// Everything a point lookup needs, so the stages after the lands read like the TS closures.
struct Lookup<'a> {
    lands: &'a [ResolvedLand],
    seas: &'a [ResolvedSea],
    lakes: &'a [ResolvedLake],
    aspect: f64,
}

impl Lookup<'_> {
    fn surface(&self, x: f64, y: f64) -> ResolvedSurface {
        find_surface(self.lakes, self.lands, self.seas, x, y)
    }

    /// The land whose coastline lies within `limit` of the point, the nearest one.
    fn coast_distance(&self, x: f64, y: f64, limit: f64) -> Option<(String, f64)> {
        let mut best: Option<(String, f64)> = None;
        for land in self.lands {
            let b = land.area.bounds;
            if x < b.x0 - limit || x > b.x1 + limit || y < b.y0 - limit / self.aspect || y > b.y1 + limit / self.aspect {
                continue;
            }
            let distance = area_boundary_distance(&land.area, x, y, self.aspect);
            if distance <= limit && best.as_ref().is_none_or(|(_, nearest)| distance < *nearest) {
                best = Some((land.id.clone(), distance));
            }
        }
        best
    }

    /// Points that stand on a coast may fall a hair outside a simplified polygon; they count as land
    /// when a coastline lies within the tolerance. A lake carves land: its water is never land.
    fn land_at_or_near(&self, x: f64, y: f64) -> Option<String> {
        match self.surface(x, y) {
            ResolvedSurface::Land { id } => Some(id),
            ResolvedSurface::Lake { .. } => None,
            _ => self.coast_distance(x, y, GEOGRAPHY_DEFAULTS.land_tolerance).map(|(id, _)| id),
        }
    }

    fn land_id_at(&self, x: f64, y: f64) -> Option<String> {
        self.lands.iter().find(|land| resolved_area_contains(&land.area, x, y)).map(|land| land.id.clone())
    }
}

/// `refError`: report a reference to a missing feature or to one of the wrong kind; true when the
/// reference is bad.
fn ref_error(
    kinds: &HashMap<String, GeographyFeatureKind>,
    sink: &mut Sink,
    feature_id: &str,
    field: &str,
    reference: &str,
    expected: GeographyFeatureKind,
) -> bool {
    match kinds.get(reference) {
        None => {
            sink.add(
                "MAP_GEOGRAPHY_REF_UNKNOWN",
                Severity::Error,
                format!("{feature_id} names {reference} in {field}, which does not exist"),
                json!({ "featureId": feature_id, "field": field, "reference": reference }),
            );
            true
        }
        Some(&actual) if actual != expected => {
            sink.add(
                "MAP_GEOGRAPHY_REF_KIND",
                Severity::Error,
                format!("{feature_id} names {reference} in {field} as a {}, but it is a {}", kind_name(expected), kind_name(actual)),
                json!({ "featureId": feature_id, "field": field, "reference": reference, "actualKind": kind_name(actual) }),
            );
            true
        }
        Some(_) => false,
    }
}

/// Ids are global: the first occurrence in each kind order wins, later ones are dropped.
fn claim<'a, T>(
    kind: GeographyFeatureKind,
    items: Option<&'a Vec<T>>,
    id_of: impl Fn(&T) -> &str,
    kinds: &mut HashMap<String, GeographyFeatureKind>,
    sink: &mut Sink,
) -> Vec<&'a T> {
    let mut sorted: Vec<&T> = items.map(|list| list.iter().collect()).unwrap_or_default();
    sorted.sort_by(|a, b| compare_code_units(id_of(a), id_of(b)));
    let mut kept = Vec::new();
    for item in sorted {
        let id = id_of(item);
        if let Some(&previous) = kinds.get(id) {
            sink.add(
                "MAP_GEOGRAPHY_ID_DUPLICATE",
                Severity::Error,
                format!("Feature id {id} is used by a {} and a {}; ids must be unique across the model", kind_name(previous), kind_name(kind)),
                json!({ "featureId": id, "kinds": [kind_name(previous), kind_name(kind)] }),
            );
            continue;
        }
        kinds.insert(id.to_string(), kind);
        kept.push(item);
    }
    kept
}

/// The fields every resolved feature shares.
struct Base {
    id: String,
    tags: Vec<String>,
    name: Option<String>,
    note: Option<String>,
}

fn base_of(feature: &FeatureBaseInput) -> Base {
    Base { id: feature.id.clone(), tags: sorted_unique(feature.tags.as_ref()), name: feature.name.clone(), note: feature.note.clone() }
}

/// Resolve a validated-by-schema geography model against a pixel frame (see the module comment).
pub fn resolve_geography(model: &GeographyModelInput, options: &GeographyResolveOptions) -> GeographyResolution {
    let frame = options.frame;
    let mut sink = Sink { found: Vec::new(), operation_id: options.operation_id.clone() };
    let edge_band = EdgeBand {
        west_east_px: f64::max(1.0, options.edge.and_then(|edge| edge.band_px).unwrap_or_else(|| f64::max(192.0, js_round(0.04 * frame.width as f64)))),
        north_south_px: f64::max(0.0, options.edge.and_then(|edge| edge.polar_px).unwrap_or(64.0)),
    };
    let finish = |geography: ResolvedGeography, found: Vec<Diagnostic>| -> GeographyResolution {
        let mut found = found;
        sort_diagnostics(&mut found);
        let diagnostics = limit_diagnostics(found);
        let valid = !diagnostics.iter().any(|d| d.severity.blocks());
        GeographyResolution { geography, diagnostics, valid, edge_band }
    };

    let features = feature_count(model);
    let points = count_points(model);
    if features > GEOGRAPHY_MAX_FEATURES || points > GEOGRAPHY_MAX_POINTS {
        if features > GEOGRAPHY_MAX_FEATURES {
            sink.add(
                "MAP_GEOGRAPHY_LIMIT_FEATURES",
                Severity::Error,
                format!("The model holds {features} features; the limit is {GEOGRAPHY_MAX_FEATURES}"),
                json!({ "features": features, "limit": GEOGRAPHY_MAX_FEATURES }),
            );
        }
        if points > GEOGRAPHY_MAX_POINTS {
            sink.add(
                "MAP_GEOGRAPHY_LIMIT_POINTS",
                Severity::Error,
                format!("The model holds {points} vertices and points; the limit is {GEOGRAPHY_MAX_POINTS}"),
                json!({ "points": points, "limit": GEOGRAPHY_MAX_POINTS }),
            );
        }
        let mut geography = ResolvedGeography::empty(frame);
        geography.hash = hash_canonical(&json!({ "rejected": "limits", "frame": { "width": frame.width, "height": frame.height } }));
        return finish(geography, sink.found);
    }

    // Ids are global: the first occurrence in each kind order wins, later ones are dropped.
    let mut kinds: HashMap<String, GeographyFeatureKind> = HashMap::new();
    use GeographyFeatureKind as K;
    let sea_inputs = claim(K::Sea, model.seas.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let land_inputs = claim(K::Land, model.lands.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let region_inputs = claim(K::Region, model.regions.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let range_inputs = claim(K::Range, model.ranges.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let pass_inputs = claim(K::Pass, model.passes.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let volcano_inputs = claim(K::Volcano, model.volcanoes.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let plateau_inputs = claim(K::Plateau, model.plateaus.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let river_inputs = claim(K::River, model.rivers.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let lake_inputs = claim(K::Lake, model.lakes.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let biome_inputs = claim(K::Biome, model.biomes.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let strait_inputs = claim(K::Strait, model.straits.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let site_inputs = claim(K::Site, model.sites.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let road_inputs = claim(K::Road, model.roads.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);
    let place_inputs = claim(K::Place, model.places.as_ref(), |i| &i.base.id, &mut kinds, &mut sink);

    let mut seas: Vec<ResolvedSea> = Vec::new();
    for input in &sea_inputs {
        let Some(area) = build_area(&input.base.id, &input.polygons, input.holes.as_deref().unwrap_or(&[]), &mut sink) else { continue };
        let base = base_of(&input.base);
        seas.push(ResolvedSea {
            id: base.id,
            kind: SeaTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            area,
            depth_class: input.depth_class.clone().unwrap_or_else(|| GEOGRAPHY_DEFAULTS.sea.depth_class.to_string()),
            ice: input.ice.unwrap_or(GEOGRAPHY_DEFAULTS.sea.ice),
            sea_kind: input.kind.unwrap_or(GEOGRAPHY_DEFAULTS.sea.kind),
        });
    }

    let mut regions: Vec<ResolvedRegion> = Vec::new();
    for input in &region_inputs {
        let id = &input.base.id;
        let mut area: Option<ResolvedArea> = None;
        if let Some(polygons) = &input.polygons {
            area = build_area(id, polygons, input.holes.as_deref().unwrap_or(&[]), &mut sink);
        } else if input.holes.is_some() {
            sink.add("MAP_GEOGRAPHY_HOLES_WITHOUT_POLYGONS", Severity::Error, format!("Region {id} lists holes but no polygons"), json!({ "featureId": id }));
        }
        let entries = input.terrain.as_ref().map(|terrain| terrain.entries()).unwrap_or_default();
        let share_sum = entries.iter().fold(0.0, |sum, (_, share)| sum + share);
        if share_sum > 1.05 {
            sink.add(
                "MAP_GEOGRAPHY_REGION_TERRAIN_SUM",
                Severity::Warning,
                format!("The terrain shares of region {id} add up to {}, above 1", to_fixed(share_sum, 2)),
                json!({ "featureId": id, "sum": share_sum }),
            );
        }
        if input.impassable == Some(true) && area.is_none() {
            sink.add(
                "MAP_GEOGRAPHY_IMPASSABLE_WITHOUT_AREA",
                Severity::Error,
                format!("Region {id} is impassable but has no polygons to say where"),
                json!({ "featureId": id }),
            );
        }
        let per_state = input.density.as_ref().and_then(|density| density.provinces_per_state);
        if let Some(p) = per_state
            && !(p[0] <= p[1] && p[1] <= p[2])
        {
            sink.add(
                "MAP_GEOGRAPHY_REGION_DENSITY_ORDER",
                Severity::Error,
                format!("Region {id} lists provincesPerState as [smallest, usual, largest] but they are not in order"),
                json!({ "featureId": id }),
            );
        }
        let base = base_of(&input.base);
        let impassable = input.impassable == Some(true) && area.is_some();
        regions.push(ResolvedRegion {
            id: base.id,
            kind: RegionTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            area,
            land_ids: Vec::new(),
            terrain: if entries.is_empty() { None } else { Some(entries.iter().map(|(key, share)| (key.to_string(), *share)).collect()) },
            provinces_per_state: per_state,
            province_area_px: input.density.as_ref().and_then(|density| density.province_area_px),
            impassable: impassable.then_some(true),
        });
    }

    let mut lands: Vec<ResolvedLand> = Vec::new();
    let mut land_drafts: Vec<(ResolvedLand, Option<String>)> = Vec::new();
    for input in &land_inputs {
        let Some(area) = build_area(&input.base.id, &input.polygons, input.holes.as_deref().unwrap_or(&[]), &mut sink) else { continue };
        let base = base_of(&input.base);
        let land = ResolvedLand {
            id: base.id,
            kind: LandTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            area,
            land_kind: input.kind,
            region_id: None,
            region_source: None,
            biome: input.biome.clone(),
            fertility: input.fertility,
            elevation_base: input.elevation_base.unwrap_or(GEOGRAPHY_DEFAULTS.land.elevation_base),
            coast_detail: input.coast_detail.unwrap_or(GEOGRAPHY_DEFAULTS.land.coast_detail),
        };
        land_drafts.push((land, input.region.clone()));
    }
    // Region assignment: an explicit id must name a region; otherwise containment decides.
    for (land, declared) in land_drafts {
        let mut region_id: Option<String> = None;
        let mut region_source: Option<RegionSource> = None;
        if let Some(declared) = &declared {
            match kinds.get(declared) {
                None => sink.add(
                    "MAP_GEOGRAPHY_REF_UNKNOWN",
                    Severity::Error,
                    format!("Land {} names region {declared}, which does not exist", land.id),
                    json!({ "featureId": land.id, "field": "region", "reference": declared }),
                ),
                Some(&kind) if kind != K::Region => sink.add(
                    "MAP_GEOGRAPHY_REF_KIND",
                    Severity::Error,
                    format!("Land {} names {declared} as its region, but that is a {}", land.id, kind_name(kind)),
                    json!({ "featureId": land.id, "field": "region", "reference": declared, "actualKind": kind_name(kind) }),
                ),
                Some(_) => {
                    region_id = Some(declared.clone());
                    region_source = Some(RegionSource::Explicit);
                }
            }
        } else {
            for region in &regions {
                let Some(area) = &region.area else { continue };
                if resolved_area_contains(area, land.area.interior.x, land.area.interior.y) {
                    region_id = Some(region.id.clone());
                    region_source = Some(RegionSource::Containment);
                    break;
                }
            }
        }
        let mut land = land;
        if let Some(region_id) = region_id {
            land.region_id = Some(region_id);
            land.region_source = region_source;
        }
        lands.push(land);
    }
    for region in &mut regions {
        region.land_ids = lands.iter().filter(|land| land.region_id.as_deref() == Some(region.id.as_str())).map(|land| land.id.clone()).collect();
    }
    for region in &regions {
        if region.area.is_none() && region.land_ids.is_empty() {
            sink.add(
                "MAP_GEOGRAPHY_REGION_EMPTY",
                Severity::Warning,
                format!("Region {} has no polygons and no land names it", region.id),
                json!({ "featureId": region.id }),
            );
        }
    }

    let mut ranges: Vec<ResolvedRange> = Vec::new();
    for input in &range_inputs {
        let half_width = input.half_width.unwrap_or(GEOGRAPHY_DEFAULTS.range.half_width);
        let peak = input.peak.unwrap_or(GEOGRAPHY_DEFAULTS.range.peak);
        let vertices: Vec<PathVertex> = input.path.iter().map(PathVertex::from).collect();
        let Some(path) = build_polyline(&input.base.id, &vertices, input.closed.unwrap_or(false), half_width, peak, frame, &mut sink) else { continue };
        let base = base_of(&input.base);
        ranges.push(ResolvedRange {
            id: base.id,
            kind: RangeTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            path,
            profile: input.profile.unwrap_or(GEOGRAPHY_DEFAULTS.range.profile),
            asymmetry: input.asymmetry.unwrap_or(GEOGRAPHY_DEFAULTS.range.asymmetry),
            snowline: input.snowline,
            spurs: input.spurs.unwrap_or(GEOGRAPHY_DEFAULTS.range.spurs),
            barrier: input.barrier.unwrap_or(GEOGRAPHY_DEFAULTS.range.barrier),
            pass_ids: Vec::new(),
        });
    }

    let mut passes: Vec<ResolvedPass> = Vec::new();
    for input in &pass_inputs {
        let id = &input.base.id;
        if input.at.is_some() && input.position.is_some() {
            sink.add("MAP_GEOGRAPHY_PASS_SHAPE", Severity::Error, format!("Pass {id} gives both at and position; give one"), json!({ "featureId": id }));
            continue;
        }
        if input.at.is_none() && input.position.is_none() {
            sink.add("MAP_GEOGRAPHY_PASS_SHAPE", Severity::Error, format!("Pass {id} needs either range with at, or a position"), json!({ "featureId": id }));
            continue;
        }
        if input.at.is_some() && input.range.is_none() {
            sink.add(
                "MAP_GEOGRAPHY_PASS_SHAPE",
                Severity::Error,
                format!("Pass {id} gives at without the range it is measured along"),
                json!({ "featureId": id }),
            );
            continue;
        }
        let mut range: Option<usize> = None;
        if let Some(named) = &input.range {
            let kind = kinds.get(named).copied();
            range = ranges.iter().position(|candidate| candidate.id == *named);
            match kind {
                None => sink.add(
                    "MAP_GEOGRAPHY_REF_UNKNOWN",
                    Severity::Error,
                    format!("Pass {id} names range {named}, which does not exist"),
                    json!({ "featureId": id, "field": "range", "reference": named }),
                ),
                Some(kind) if kind != K::Range => sink.add(
                    "MAP_GEOGRAPHY_REF_KIND",
                    Severity::Error,
                    format!("Pass {id} names {named} as its range, but that is a {}", kind_name(kind)),
                    json!({ "featureId": id, "field": "range", "reference": named, "actualKind": kind_name(kind) }),
                ),
                Some(_) => {}
            }
            if range.is_none() {
                continue;
            }
        }
        let at: f64;
        let position: GeoPoint;
        let mut offset = 0.0;
        let position_source: PassPositionSource;
        let range_index: usize;
        if let Some(given) = &input.position {
            position_source = PassPositionSource::Point;
            let given = given.to_point();
            // Without a named range the nearest range whose footprint reaches the point is used.
            let mut best: Option<(usize, crate::relief::geography::PolylineProjection)> = None;
            let candidates: Vec<usize> = match range {
                Some(index) => vec![index],
                None => (0..ranges.len()).collect(),
            };
            for candidate in candidates {
                let projection = nearest_on_polyline(&ranges[candidate].path, RasterGrid::from(frame), given.x, given.y);
                if best.as_ref().is_none_or(|(_, nearest)| projection.distance < nearest.distance) {
                    best = Some((candidate, projection));
                }
            }
            let Some((best_range, projection)) = best else {
                sink.add("MAP_GEOGRAPHY_PASS_OFF_RANGE", Severity::Error, format!("Pass {id} has no range to lie on"), json!({ "featureId": id }));
                continue;
            };
            let reach = f64::max(GEOGRAPHY_DEFAULTS.pass.reach, 2.0 * projection.half_width);
            if projection.distance > reach {
                sink.add(
                    "MAP_GEOGRAPHY_PASS_OFF_RANGE",
                    Severity::Error,
                    format!(
                        "Pass {id} is {} map widths from {}, beyond the {} its footprint reaches",
                        to_fixed(projection.distance, 4),
                        ranges[best_range].id,
                        to_fixed(reach, 4)
                    ),
                    json!({ "featureId": id, "range": ranges[best_range].id, "distance": projection.distance, "reach": reach }),
                );
                continue;
            }
            range_index = best_range;
            at = projection.at;
            position = GeoPoint { x: projection.x, y: projection.y };
            offset = projection.distance;
        } else {
            position_source = PassPositionSource::RangeFraction;
            at = input.at.unwrap_or(0.0);
            range_index = range.unwrap_or(0);
            let sample = sample_along(&ranges[range_index].path, RasterGrid::from(frame), at);
            position = GeoPoint { x: sample.x, y: sample.y };
        }
        let base = base_of(&input.base);
        passes.push(ResolvedPass {
            id: base.id,
            kind: PassTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            range_id: ranges[range_index].id.clone(),
            at,
            width: input.width.unwrap_or(GEOGRAPHY_DEFAULTS.pass.width),
            depth: input.depth.unwrap_or(GEOGRAPHY_DEFAULTS.pass.depth),
            fort: input.fort.unwrap_or(GEOGRAPHY_DEFAULTS.pass.fort),
            position,
            position_source,
            offset,
        });
    }
    for range in &mut ranges {
        let mut own: Vec<&ResolvedPass> = passes.iter().filter(|pass| pass.range_id == range.id).collect();
        own.sort_by(|a, b| {
            let difference = a.at - b.at;
            if difference < 0.0 {
                std::cmp::Ordering::Less
            } else if difference > 0.0 {
                std::cmp::Ordering::Greater
            } else {
                compare_code_units(&a.id, &b.id)
            }
        });
        range.pass_ids = own.iter().map(|pass| pass.id.clone()).collect();
        let length = range.path.length;
        for i in 0..own.len() {
            for j in i + 1..own.len() {
                let gap = (own[j].at - own[i].at) * length;
                if gap < (own[i].width + own[j].width) / 2.0 {
                    sink.add(
                        "MAP_GEOGRAPHY_PASS_OVERLAP",
                        Severity::Warning,
                        format!("Passes {} and {} on {} overlap", own[i].id, own[j].id, range.id),
                        json!({ "featureId": own[j].id, "other": own[i].id }),
                    );
                }
            }
        }
    }

    let mut plateaus: Vec<ResolvedPlateau> = Vec::new();
    for input in &plateau_inputs {
        let Some(area) = build_area(&input.base.id, &input.polygons, input.holes.as_deref().unwrap_or(&[]), &mut sink) else { continue };
        let base = base_of(&input.base);
        plateaus.push(ResolvedPlateau {
            id: base.id,
            kind: PlateauTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            area,
            height: input.height,
            edge: input.edge.unwrap_or(GEOGRAPHY_DEFAULTS.plateau.edge),
        });
    }

    let mut lakes: Vec<ResolvedLake> = Vec::new();
    for input in &lake_inputs {
        let id = &input.base.id;
        let has_polygons = input.polygons.is_some();
        let has_disc = input.center.is_some() || input.radius.is_some();
        if has_polygons == has_disc || (has_disc && (input.center.is_none() || input.radius.is_none())) {
            sink.add(
                "MAP_GEOGRAPHY_LAKE_SHAPE",
                Severity::Error,
                format!("Lake {id} needs either polygons or both center and radius, not both and not neither"),
                json!({ "featureId": id }),
            );
            continue;
        }
        let area = if let Some(polygons) = &input.polygons {
            build_area(id, polygons, input.holes.as_deref().unwrap_or(&[]), &mut sink)
        } else {
            let disc =
                ResolvedArea::disc(input.center.as_ref().map(|c| c.to_point()).unwrap_or(GeoPoint { x: 0.0, y: 0.0 }), input.radius.unwrap_or(0.0), frame);
            let b = disc.bounds;
            if b.x0 < 0.0 || b.y0 < 0.0 || b.x1 > 1.0 || b.y1 > 1.0 {
                sink.add("MAP_GEOGRAPHY_LAKE_OUT_OF_FRAME", Severity::Error, format!("Lake {id} extends outside the world frame"), json!({ "featureId": id }));
                continue;
            }
            Some(disc)
        };
        let Some(area) = area else { continue };
        let base = base_of(&input.base);
        lakes.push(ResolvedLake {
            id: base.id,
            kind: LakeTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            area,
            shape: if has_polygons { LakeShape::Polygon } else { LakeShape::Disc },
            depth_class: input.depth_class.clone().unwrap_or_else(|| GEOGRAPHY_DEFAULTS.lake.depth_class.to_string()),
            outflow_id: input.outflow.clone(),
            gameplay: input.gameplay.unwrap_or(GEOGRAPHY_DEFAULTS.lake.gameplay),
            land_id: None,
        });
    }

    let aspect = frame.height as f64 / frame.width as f64;
    let mut volcanoes: Vec<ResolvedVolcano> = Vec::new();
    {
        let lookup = Lookup { lands: &lands, seas: &seas, lakes: &lakes, aspect };
        for input in &volcano_inputs {
            let id = &input.base.id;
            let at = input.at.to_point();
            let radius = input.radius.unwrap_or(GEOGRAPHY_DEFAULTS.volcano.radius);
            let crater = input.crater.unwrap_or(radius * GEOGRAPHY_DEFAULTS.volcano.crater_share);
            if crater > radius {
                sink.add(
                    "MAP_GEOGRAPHY_VOLCANO_CRATER_RADIUS",
                    Severity::Error,
                    format!("Volcano {id} has a crater wider than its cone"),
                    json!({ "featureId": id }),
                );
            }
            let here = lookup.surface(at.x, at.y);
            let land_id = if let ResolvedSurface::Land { id } = &here { Some(id.clone()) } else { lookup.land_at_or_near(at.x, at.y) };
            if land_id.is_none() {
                sink.add(
                    "MAP_GEOGRAPHY_VOLCANO_NOT_ON_LAND",
                    Severity::Error,
                    format!("Volcano {id} stands on {}, not land", surface_name(&here)),
                    json!({ "featureId": id }),
                );
            }
            let base = base_of(&input.base);
            volcanoes.push(ResolvedVolcano {
                id: base.id,
                kind: VolcanoTag,
                name: base.name,
                tags: base.tags,
                note: base.note,
                at,
                radius,
                peak: input.peak.unwrap_or(GEOGRAPHY_DEFAULTS.volcano.peak),
                crater,
                active: input.active.unwrap_or(GEOGRAPHY_DEFAULTS.volcano.active),
                land_id,
            });
        }
    }
    for i in 0..volcanoes.len() {
        for j in i + 1..volcanoes.len() {
            let (a, b) = (&volcanoes[i], &volcanoes[j]);
            if segment_length(a.at, b.at, frame) < f64::max(a.radius, b.radius) {
                sink.add(
                    "MAP_GEOGRAPHY_VOLCANO_OVERLAP",
                    Severity::Warning,
                    format!("Volcanoes {} and {} are closer than their larger radius", a.id, b.id),
                    json!({ "featureId": b.id, "other": a.id }),
                );
            }
        }
    }

    let mut biomes: Vec<ResolvedBiome> = Vec::new();
    for input in &biome_inputs {
        let Some(area) = build_area(&input.base.id, &input.polygons, input.holes.as_deref().unwrap_or(&[]), &mut sink) else { continue };
        let base = base_of(&input.base);
        biomes.push(ResolvedBiome {
            id: base.id,
            kind: crate::relief::geography::BiomeTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            area,
            biome: input.kind.clone(),
            density: input.density.unwrap_or(GEOGRAPHY_DEFAULTS.biome.density),
            fertility: input.fertility,
            z: input.z.unwrap_or(GEOGRAPHY_DEFAULTS.biome.z),
        });
    }
    biomes.sort_by(|a, b| {
        let difference = a.z - b.z;
        if difference < 0.0 {
            std::cmp::Ordering::Less
        } else if difference > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            compare_code_units(&a.id, &b.id)
        }
    });

    // Rivers: resolve ends against lakes, seas and other rivers.
    let lake_interiors: HashMap<&str, GeoPoint> = lakes.iter().map(|lake| (lake.id.as_str(), lake.area.interior)).collect();
    let mut rivers: Vec<ResolvedRiver> = Vec::new();
    let mut river_mouth_refs: HashMap<String, String> = HashMap::new();
    {
        let lookup = Lookup { lands: &lands, seas: &seas, lakes: &lakes, aspect };
        for input in &river_inputs {
            let id = &input.base.id;
            let mut source: Option<ResolvedRiverEnd> = None;
            match &input.source {
                RiverSourceInput::Lake { lake } => {
                    if !ref_error(&kinds, &mut sink, id, "source", lake, K::Lake)
                        && let Some(interior) = lake_interiors.get(lake.as_str())
                    {
                        source = Some(ResolvedRiverEnd::Lake { id: lake.clone(), x: interior.x, y: interior.y });
                    }
                }
                RiverSourceInput::Point(raw) => {
                    let point = raw.to_point();
                    let at = lookup.surface(point.x, point.y);
                    let on_land_or_lake = matches!(at, ResolvedSurface::Land { .. } | ResolvedSurface::Lake { .. });
                    if !on_land_or_lake && lookup.land_at_or_near(point.x, point.y).is_none() {
                        sink.add(
                            "MAP_GEOGRAPHY_RIVER_SOURCE_NOT_LAND",
                            Severity::Error,
                            format!("River {id} starts in {}, not on land", surface_name(&at)),
                            json!({ "featureId": id }),
                        );
                    }
                    source = Some(ResolvedRiverEnd::Point { x: point.x, y: point.y });
                }
            }
            let mut mouth: Option<ResolvedRiverEnd> = None;
            match &input.mouth {
                RiverMouthInput::Sea { sea } => {
                    if !ref_error(&kinds, &mut sink, id, "mouth", sea, K::Sea) {
                        mouth = Some(ResolvedRiverEnd::Sea { id: sea.clone() });
                    }
                }
                RiverMouthInput::Lake { lake } => {
                    if !ref_error(&kinds, &mut sink, id, "mouth", lake, K::Lake)
                        && let Some(interior) = lake_interiors.get(lake.as_str())
                    {
                        mouth = Some(ResolvedRiverEnd::Lake { id: lake.clone(), x: interior.x, y: interior.y });
                    }
                }
                RiverMouthInput::River { river } => {
                    if river == id {
                        sink.add("MAP_GEOGRAPHY_RIVER_CYCLE", Severity::Error, format!("River {id} cannot flow into itself"), json!({ "featureId": id }));
                    } else if !ref_error(&kinds, &mut sink, id, "mouth", river, K::River) {
                        mouth = Some(ResolvedRiverEnd::River { id: river.clone() });
                        river_mouth_refs.insert(id.clone(), river.clone());
                    }
                }
                RiverMouthInput::Point(raw) => {
                    let point = raw.to_point();
                    let at = lookup.surface(point.x, point.y);
                    let on_frame_edge = point.x <= 0.0 || point.x >= 1.0 || point.y <= 0.0 || point.y >= 1.0;
                    // A mouth drawn on the shore may sit just inside a simplified coast.
                    if matches!(at, ResolvedSurface::Land { .. })
                        && !on_frame_edge
                        && lookup.coast_distance(point.x, point.y, GEOGRAPHY_DEFAULTS.land_tolerance).is_none()
                    {
                        let inland = lookup.coast_distance(point.x, point.y, 1.0);
                        sink.add(
                            "MAP_GEOGRAPHY_RIVER_MOUTH_NOT_WATER",
                            Severity::Error,
                            format!("River {id} ends on land; its mouth must be in water or on the frame edge"),
                            // How far inland the mouth is, so a converter can snap it to the coast.
                            json!({
                                "featureId": id,
                                "inlandDistance": inland.as_ref().map(|(_, distance)| *distance),
                                "nearestLand": inland.as_ref().map(|(land, _)| land.clone()),
                            }),
                        );
                    }
                    mouth = Some(ResolvedRiverEnd::Point { x: point.x, y: point.y });
                }
            }
            let via: Vec<GeoPoint> = input.via.iter().flatten().map(GeographyPointInput::to_point).collect();
            for (index, point) in via.iter().enumerate() {
                if !matches!(lookup.surface(point.x, point.y), ResolvedSurface::Land { .. }) && lookup.land_at_or_near(point.x, point.y).is_none() {
                    sink.add(
                        "MAP_GEOGRAPHY_RIVER_VIA_NOT_LAND",
                        Severity::Warning,
                        format!("Via point {} of river {id} is not on land", index + 1),
                        json!({ "featureId": id, "via": index + 1 }),
                    );
                }
            }
            let (Some(source), Some(mouth)) = (source, mouth) else { continue };
            let mut anchors: Vec<GeoPoint> = Vec::new();
            match &source {
                ResolvedRiverEnd::Point { x, y } | ResolvedRiverEnd::Lake { x, y, .. } => anchors.push(GeoPoint { x: *x, y: *y }),
                _ => {}
            }
            anchors.extend(via.iter().copied());
            match &mouth {
                ResolvedRiverEnd::Point { x, y } | ResolvedRiverEnd::Lake { x, y, .. } => anchors.push(GeoPoint { x: *x, y: *y }),
                _ => {}
            }
            let mut anchor_length = 0.0;
            for index in 1..anchors.len() {
                anchor_length += segment_length(anchors[index - 1], anchors[index], frame);
            }
            let base = base_of(&input.base);
            rivers.push(ResolvedRiver {
                id: base.id,
                kind: RiverTag,
                name: base.name,
                tags: base.tags,
                note: base.note,
                source,
                mouth,
                via,
                size: input.size.unwrap_or(GEOGRAPHY_DEFAULTS.river.size),
                delta: input.delta.unwrap_or(GEOGRAPHY_DEFAULTS.river.delta),
                tributary_ids: Vec::new(),
                anchor_length,
            });
        }
    }
    // Cycle detection along river-into-river mouths.
    for river in &rivers {
        let mut seen: Vec<String> = vec![river.id.clone()];
        let mut next = river_mouth_refs.get(&river.id);
        while let Some(target) = next {
            if seen.contains(target) {
                sink.add(
                    "MAP_GEOGRAPHY_RIVER_CYCLE",
                    Severity::Error,
                    format!("River {} flows into itself through {}", river.id, seen.join(", ")),
                    json!({ "featureId": river.id, "cycle": seen }),
                );
                break;
            }
            seen.push(target.clone());
            next = river_mouth_refs.get(target);
        }
    }
    let tributaries: Vec<Vec<String>> = rivers
        .iter()
        .map(|river| {
            rivers.iter().filter(|other| matches!(&other.mouth, ResolvedRiverEnd::River { id } if *id == river.id)).map(|other| other.id.clone()).collect()
        })
        .collect();
    for (river, ids) in rivers.iter_mut().zip(tributaries) {
        river.tributary_ids = ids;
    }

    // Lakes: outflow, containing land.
    for index in 0..lakes.len() {
        let lake_id = lakes[index].id.clone();
        let outflow = lake_inputs.iter().find(|candidate| candidate.base.id == lake_id).and_then(|input| input.outflow.clone());
        if let Some(outflow) = &outflow
            && !ref_error(&kinds, &mut sink, &lake_id, "outflow", outflow, K::River)
            && let Some(river) = rivers.iter().find(|candidate| candidate.id == *outflow)
            && !matches!(&river.source, ResolvedRiverEnd::Lake { id, .. } if *id == lake_id)
        {
            sink.add(
                "MAP_GEOGRAPHY_LAKE_OUTFLOW_MISMATCH",
                Severity::Warning,
                format!("Lake {lake_id} names river {} as its outflow, but that river does not start at the lake", river.id),
                json!({ "featureId": lake_id, "reference": river.id }),
            );
        }
        for river in &rivers {
            if matches!(&river.source, ResolvedRiverEnd::Lake { id, .. } if *id == lake_id) && outflow.as_deref() != Some(river.id.as_str()) {
                sink.add(
                    "MAP_GEOGRAPHY_LAKE_OUTFLOW_MISMATCH",
                    Severity::Info,
                    format!("River {} starts at lake {lake_id}, which does not name it as its outflow", river.id),
                    json!({ "featureId": river.id, "reference": lake_id }),
                );
            }
        }
        let mut outside = 0usize;
        for ring in &lakes[index].area.outers {
            for v in 0..ring.xs.len() {
                if !lands.iter().any(|land| resolved_area_contains(&land.area, ring.xs[v], ring.ys[v])) {
                    outside += 1;
                }
            }
        }
        if outside > 0 {
            sink.add(
                "MAP_GEOGRAPHY_LAKE_NOT_IN_LAND",
                Severity::Error,
                format!("Lake {lake_id} has {outside} vertex(es) outside every land; a lake must lie inside land (use a sea for water that meets the coast)"),
                json!({ "featureId": lake_id, "vertices": outside }),
            );
        }
        let interior = lakes[index].area.interior;
        let land_id = lands.iter().find(|land| resolved_area_contains(&land.area, interior.x, interior.y)).map(|land| land.id.clone());
        lakes[index].land_id = land_id;
        let pixels = lakes[index].area.area_fraction * frame.width as f64 * frame.height as f64;
        if pixels < 60.0 {
            sink.add(
                "MAP_GEOGRAPHY_LAKE_TOO_SMALL",
                Severity::Warning,
                format!("Lake {lake_id} covers about {} pixels; lakes under 60 pixels are dropped", js_number(js_round(pixels))),
                json!({ "featureId": lake_id, "pixels": js_round(pixels) }),
            );
        }
    }

    // Straits.
    let mut straits: Vec<ResolvedStrait> = Vec::new();
    {
        let lookup = Lookup { lands: &lands, seas: &seas, lakes: &lakes, aspect };
        let nearest_land =
            |x: f64, y: f64, limit: f64| -> Option<String> { lookup.land_id_at(x, y).or_else(|| lookup.coast_distance(x, y, limit).map(|(id, _)| id)) };
        for input in &strait_inputs {
            let id = &input.base.id;
            if input.between.is_none() && input.path.is_none() {
                sink.add(
                    "MAP_GEOGRAPHY_STRAIT_SHAPE",
                    Severity::Error,
                    format!("Strait {id} needs between (two lands or points) or a path through the water"),
                    json!({ "featureId": id }),
                );
                continue;
            }
            let path: Vec<GeoPoint> = input.path.iter().flatten().map(GeographyPointInput::to_point).collect();
            if !path.is_empty() {
                let on_land = path.iter().filter(|point| matches!(lookup.surface(point.x, point.y), ResolvedSurface::Land { .. })).count();
                if on_land * 2 > path.len() {
                    sink.add(
                        "MAP_GEOGRAPHY_STRAIT_PATH_ON_LAND",
                        Severity::Warning,
                        format!("{on_land} of {} path points of strait {id} lie on land; the path should run through the water", path.len()),
                        json!({ "featureId": id, "onLand": on_land }),
                    );
                }
            }
            let mut ends: Vec<ResolvedStraitEnd> = Vec::new();
            let mut failed = false;
            let mut derived = false;
            if let Some(between) = &input.between {
                for (index, raw) in between.iter().enumerate() {
                    match raw {
                        StraitEndInput::Land { land } => {
                            if ref_error(&kinds, &mut sink, id, &format!("between[{index}]"), land, K::Land) {
                                failed = true;
                            } else {
                                ends.push(ResolvedStraitEnd::Land { id: land.clone() });
                            }
                        }
                        StraitEndInput::Point(raw) => {
                            let point = raw.to_point();
                            let land_id = lookup.land_at_or_near(point.x, point.y);
                            if land_id.is_none() {
                                sink.add(
                                    "MAP_GEOGRAPHY_STRAIT_ENDPOINT",
                                    Severity::Error,
                                    format!("Strait {id} end {} is not on land", index + 1),
                                    json!({ "featureId": id, "end": index + 1 }),
                                );
                                failed = true;
                            }
                            ends.push(ResolvedStraitEnd::Point { x: point.x, y: point.y, land_id });
                        }
                    }
                }
            } else {
                // Only a path: the lands nearest its two ends are the shores it separates.
                derived = true;
                let finals: Vec<GeoPoint> = path.first().into_iter().chain(path.last()).copied().collect();
                for (index, point) in finals.iter().enumerate() {
                    match nearest_land(point.x, point.y, GEOGRAPHY_DEFAULTS.strait_reach) {
                        None => {
                            sink.add(
                                "MAP_GEOGRAPHY_STRAIT_ENDPOINT",
                                Severity::Error,
                                format!("No land lies within {} map widths of end {} of strait {id}", js_number(GEOGRAPHY_DEFAULTS.strait_reach), index + 1),
                                json!({ "featureId": id, "end": index + 1 }),
                            );
                            failed = true;
                        }
                        Some(land) => ends.push(ResolvedStraitEnd::Land { id: land }),
                    }
                }
            }
            if failed || ends.len() != 2 {
                continue;
            }
            let (first, second) = (ends[0].clone(), ends[1].clone());
            let id_of = |end: &ResolvedStraitEnd| -> Option<String> {
                match end {
                    ResolvedStraitEnd::Land { id } => Some(id.clone()),
                    ResolvedStraitEnd::Point { land_id, .. } => land_id.clone(),
                }
            };
            let both_points = matches!((&first, &second), (ResolvedStraitEnd::Point { .. }, ResolvedStraitEnd::Point { .. }));
            let mut water = false;
            if let (ResolvedStraitEnd::Point { x: x1, y: y1, .. }, ResolvedStraitEnd::Point { x: x2, y: y2, .. }) = (&first, &second) {
                let mut step = 1;
                while step < 32 && !water {
                    let f = step as f64 / 32.0;
                    if !matches!(lookup.surface(x1 + (x2 - x1) * f, y1 + (y2 - y1) * f), ResolvedSurface::Land { .. }) {
                        water = true;
                    }
                    step += 1;
                }
            }
            let first_land = id_of(&first);
            if first_land.is_some() && first_land == id_of(&second) {
                let land = first_land.clone().unwrap_or_default();
                // Two declared shore points of one land across water: a crossing between two coasts of the
                // land, such as a bay mouth or a neck of sea (ADR 0062).
                if both_points && !derived && water {
                    sink.add(
                        "MAP_GEOGRAPHY_STRAIT_SAME_LAND",
                        Severity::Info,
                        format!("Strait {id} crosses water between two coasts of {land}"),
                        json!({ "featureId": id, "land": land, "derived": derived, "coasts": "same-land" }),
                    );
                } else {
                    sink.add(
                        "MAP_GEOGRAPHY_STRAIT_SAME_LAND",
                        if derived { Severity::Warning } else { Severity::Error },
                        if both_points {
                            format!("Strait {id} joins {land} to itself across no water; a strait crosses water between two shores")
                        } else {
                            format!("Strait {id} joins {land} to itself; give two shore points across the water for a crossing between two coasts of one land")
                        },
                        json!({ "featureId": id, "land": land, "derived": derived }),
                    );
                }
            }
            if both_points && !water {
                sink.add(
                    "MAP_GEOGRAPHY_STRAIT_NO_WATER",
                    Severity::Warning,
                    format!("The straight line of strait {id} crosses no water"),
                    json!({ "featureId": id }),
                );
            }
            let base = base_of(&input.base);
            straits.push(ResolvedStrait {
                id: base.id,
                kind: StraitTag,
                name: base.name,
                tags: base.tags,
                note: base.note,
                between: [first, second],
                ends: if derived { StraitEnds::Derived } else { StraitEnds::Declared },
                path: if path.is_empty() { None } else { Some(path) },
                rule: input.rule.unwrap_or(GEOGRAPHY_DEFAULTS.strait.rule),
                width: input.width.unwrap_or(GEOGRAPHY_DEFAULTS.strait.width),
            });
        }
    }

    // Sites.
    let mut sites: Vec<ResolvedSite> = Vec::new();
    {
        let lookup = Lookup { lands: &lands, seas: &seas, lakes: &lakes, aspect };
        let lake_by_id: HashMap<&str, &ResolvedLake> = lakes.iter().map(|lake| (lake.id.as_str(), lake)).collect();
        for input in &site_inputs {
            let id = &input.base.id;
            let at = input.at.to_point();
            let here = lookup.surface(at.x, at.y);
            let on_water = input.on_water.unwrap_or(false);
            let land_id = if let ResolvedSurface::Land { id } = &here { Some(id.clone()) } else { lookup.land_at_or_near(at.x, at.y) };
            let mut lake_id: Option<String> = None;
            if let Some(lake) = &input.lake
                && !ref_error(&kinds, &mut sink, id, "lake", lake, K::Lake)
            {
                lake_id = Some(lake.clone());
            }
            // A port of a lake stands on its shore, which a drawn polygon often covers.
            let lake_shore = lake_id.as_deref().is_some_and(|lake_id| {
                lake_by_id.get(lake_id).is_some_and(|lake| {
                    resolved_area_contains(&lake.area, at.x, at.y)
                        || area_boundary_distance(&lake.area, at.x, at.y, aspect) <= GEOGRAPHY_DEFAULTS.lake_shore_reach
                })
            });
            if !on_water && land_id.is_none() && !lake_shore {
                sink.add(
                    "MAP_GEOGRAPHY_SITE_IN_WATER",
                    Severity::Error,
                    format!(
                        "Site {id} ({}) is in {}, not on land; set onWater for a site that stands in water, or lake for a port on a lake shore",
                        input.kind,
                        surface_name(&here)
                    ),
                    json!({ "featureId": id }),
                );
            }
            let region_id = land_id.as_ref().and_then(|land_id| {
                lands.iter().find(|land| land.id == *land_id).and_then(|land| land.region_id.clone()).or_else(|| {
                    regions
                        .iter()
                        .find(|region| region.area.as_ref().is_some_and(|area| resolved_area_contains(area, at.x, at.y)))
                        .map(|region| region.id.clone())
                })
            });
            let base = base_of(&input.base);
            sites.push(ResolvedSite {
                id: base.id,
                kind: SiteTag,
                name: base.name,
                tags: base.tags,
                note: base.note,
                site_kind: input.kind.clone(),
                at,
                importance: input.importance.unwrap_or(GEOGRAPHY_DEFAULTS.site.importance),
                country: input.country.clone(),
                resource: input.resource.clone(),
                on_water,
                land_id,
                region_id,
                lake_id,
            });
        }
    }
    for i in 0..sites.len() {
        for j in i + 1..sites.len() {
            if (sites[i].at.x - sites[j].at.x).abs() < 1e-6 && (sites[i].at.y - sites[j].at.y).abs() < 1e-6 {
                sink.add(
                    "MAP_GEOGRAPHY_SITE_DUPLICATE_POSITION",
                    Severity::Warning,
                    format!("Sites {} and {} share a position", sites[i].id, sites[j].id),
                    json!({ "featureId": sites[j].id, "other": sites[i].id }),
                );
            }
        }
    }

    // Roads and named places.
    let mut roads: Vec<ResolvedRoad> = Vec::new();
    for input in &road_inputs {
        let vertices: Vec<PathVertex> = input.path.iter().map(PathVertex::from).collect();
        let Some(path) = build_polyline(&input.base.id, &vertices, false, 0.001, 0.0, frame, &mut sink) else { continue };
        let base = base_of(&input.base);
        roads.push(ResolvedRoad {
            id: base.id,
            kind: RoadTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            path,
            importance: input.importance.unwrap_or(GEOGRAPHY_DEFAULTS.road.importance),
        });
    }
    let mut places: Vec<ResolvedPlace> = Vec::new();
    for input in &place_inputs {
        let at = input.at.to_point();
        let surface = find_surface(&lakes, &lands, &seas, at.x, at.y);
        let base = base_of(&input.base);
        places.push(ResolvedPlace {
            id: base.id,
            kind: PlaceTag,
            name: base.name,
            tags: base.tags,
            note: base.note,
            place_kind: input.kind.clone(),
            at,
            surface: surface_name(&surface).to_string(),
        });
    }

    // Climate.
    let defaults = GEOGRAPHY_DEFAULTS.climate;
    let climate = match &model.climate {
        None => ResolvedClimate::undeclared(),
        Some(input) => ResolvedClimate {
            wind_from: input.wind_from.unwrap_or(defaults.wind_from),
            temperature: crate::relief::geography::ClimateTemperature {
                warm: input.temperature.map_or(defaults.temperature_warm, |t| t.warm),
                cold: input.temperature.map_or(defaults.temperature_cold, |t| t.cold),
            },
            warm_band_y: input.warm_band_y.unwrap_or(defaults.warm_band_y),
            rain_scale: input.rain_scale.unwrap_or(defaults.rain_scale),
            seasonality: input.seasonality.unwrap_or(defaults.seasonality),
            declared: true,
        },
    };
    if climate.temperature.cold > climate.temperature.warm {
        sink.add(
            "MAP_GEOGRAPHY_CLIMATE_TEMPERATURE_ORDER",
            Severity::Error,
            "climate.temperature.cold must not exceed climate.temperature.warm".to_string(),
            json!({}),
        );
    }

    // Whole-model checks on a coarse grid.
    let grid = analysis_grid(RasterGrid::from(frame), 512.0);
    coarse_checks(grid, &lands, &seas, &biomes, &ranges, &mut sink);
    edge_checks(&lands, &plateaus, &ranges, &volcanoes, &sites, &passes, &rivers, frame, &edge_band, options.edge.as_ref(), grid, &mut sink);
    if lands.is_empty() && !options.has_reference {
        sink.add(
            "MAP_GEOGRAPHY_NO_LAND",
            Severity::Error,
            "The model has no lands and no reference image supplies a coast, so there is no world to build".to_string(),
            json!({}),
        );
    }
    let mut names: HashMap<String, String> = HashMap::new();
    let named: Vec<(&str, &str, &Option<String>)> = seas
        .iter()
        .map(|f| ("sea", f.id.as_str(), &f.name))
        .chain(lands.iter().map(|f| ("land", f.id.as_str(), &f.name)))
        .chain(regions.iter().map(|f| ("region", f.id.as_str(), &f.name)))
        .chain(ranges.iter().map(|f| ("range", f.id.as_str(), &f.name)))
        .chain(rivers.iter().map(|f| ("river", f.id.as_str(), &f.name)))
        .chain(lakes.iter().map(|f| ("lake", f.id.as_str(), &f.name)))
        .chain(sites.iter().map(|f| ("site", f.id.as_str(), &f.name)))
        .chain(volcanoes.iter().map(|f| ("volcano", f.id.as_str(), &f.name)))
        .chain(straits.iter().map(|f| ("strait", f.id.as_str(), &f.name)))
        .collect();
    for (kind, id, name) in named {
        let Some(name) = name else { continue };
        let key = format!("{kind}:{name}");
        match names.get(&key) {
            Some(other) => sink.add(
                "MAP_GEOGRAPHY_NAME_DUPLICATE",
                Severity::Warning,
                format!("{kind} {id} repeats the name \"{name}\" of {other}"),
                json!({ "featureId": id, "other": other }),
            ),
            None => {
                names.insert(key, id.to_string());
            }
        }
    }

    let mut geography = ResolvedGeography {
        frame,
        hash: String::new(),
        name: model.name.clone(),
        description: model.description.clone(),
        seas,
        lands,
        regions,
        ranges,
        passes,
        volcanoes,
        plateaus,
        rivers,
        lakes,
        biomes,
        straits,
        sites,
        roads,
        places,
        climate,
        point_count: points as f64,
    };
    geography.hash = hash_canonical(&canonical_model(&geography));
    finish(geography, sink.found)
}

fn coarse_checks(grid: RasterGrid, lands: &[ResolvedLand], seas: &[ResolvedSea], biomes: &[ResolvedBiome], ranges: &[ResolvedRange], sink: &mut Sink) {
    let cells = grid.width * grid.height;
    let strip = RowStrip { y0: 0, y1: grid.height };
    // Land ownership: who painted each cell, so overlaps are measurable.
    let mut land_owner: Vec<i32> = vec![-1; cells];
    let mut land_overlap: BTreeMap<usize, usize> = BTreeMap::new();
    let mut land_cells: Vec<usize> = Vec::new();
    for (index, land) in lands.iter().enumerate() {
        let mut count = 0usize;
        scan_area_strip(&land.area, grid, strip, |y, x0, x1| {
            for x in x0..x1 {
                let cell = y * grid.width + x;
                let owner = land_owner[cell];
                if owner >= 0 && owner as usize != index {
                    *land_overlap.entry(pair_key(owner as usize, index)).or_insert(0) += 1;
                } else {
                    land_owner[cell] = index as i32;
                }
                count += 1;
            }
        });
        land_cells.push(count);
    }
    for (key, overlap) in &land_overlap {
        let (i, j) = (key / 65_536, key % 65_536);
        let smaller = usize::max(1, usize::min(land_cells[i], land_cells[j])) as f64;
        let overlap = *overlap as f64;
        if overlap / smaller > 0.01 && overlap >= 3.0 {
            sink.add(
                "MAP_GEOGRAPHY_LAND_OVERLAP",
                Severity::Warning,
                format!(
                    "Lands {} and {} overlap by {}% of the smaller; the union is used",
                    lands[i].id,
                    lands[j].id,
                    js_number(js_round((100.0 * overlap) / smaller))
                ),
                json!({ "featureId": lands[j].id, "other": lands[i].id }),
            );
        }
    }
    let is_land = |cell: usize| land_owner[cell] >= 0;
    for sea in seas {
        let (mut total, mut on_land) = (0usize, 0usize);
        scan_area_strip(&sea.area, grid, strip, |y, x0, x1| {
            for x in x0..x1 {
                total += 1;
                if is_land(y * grid.width + x) {
                    on_land += 1;
                }
            }
        });
        if total > 0 && on_land as f64 / total as f64 > 0.1 {
            sink.add(
                "MAP_GEOGRAPHY_SEA_OVER_LAND",
                Severity::Warning,
                format!("Sea {} lies {}% over land; land wins where they overlap", sea.id, js_number(js_round((100.0 * on_land as f64) / total as f64))),
                json!({ "featureId": sea.id }),
            );
        }
    }
    // Biomes: equal-priority overlap of different biomes is a contradiction.
    let mut groups: Vec<(f64, Vec<usize>)> = Vec::new();
    for (index, biome) in biomes.iter().enumerate() {
        match groups.iter_mut().find(|(z, _)| *z == biome.z) {
            Some((_, list)) => list.push(index),
            None => groups.push((biome.z, vec![index])),
        }
    }
    for biome in biomes {
        let (mut total, mut on_land) = (0usize, 0usize);
        scan_area_strip(&biome.area, grid, strip, |y, x0, x1| {
            for x in x0..x1 {
                total += 1;
                if is_land(y * grid.width + x) {
                    on_land += 1;
                }
            }
        });
        let watery_allowed = biome.biome == "ice" || biome.biome == "marsh";
        if total >= 3 && (on_land as f64 / total as f64) < 0.5 && !watery_allowed {
            sink.add(
                "MAP_GEOGRAPHY_BIOME_OVER_WATER",
                Severity::Error,
                format!("Biome {} ({}) lies {}% over water", biome.id, biome.biome, js_number(js_round((100.0 * (total - on_land) as f64) / total as f64))),
                json!({ "featureId": biome.id }),
            );
        }
    }
    groups.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    for (z, list) in &groups {
        if list.len() < 2 {
            continue;
        }
        let mut owner: Vec<i32> = vec![-1; cells];
        let mut conflicts: BTreeMap<usize, usize> = BTreeMap::new();
        for (index, &biome_index) in list.iter().enumerate() {
            let biome = &biomes[biome_index];
            scan_area_strip(&biome.area, grid, strip, |y, x0, x1| {
                for x in x0..x1 {
                    let cell = y * grid.width + x;
                    let previous = owner[cell];
                    if previous >= 0 && biomes[list[previous as usize]].biome != biome.biome {
                        *conflicts.entry(pair_key(previous as usize, index)).or_insert(0) += 1;
                    }
                    if previous < 0 {
                        owner[cell] = index as i32;
                    }
                }
            });
        }
        for (key, count) in &conflicts {
            if *count < 3 {
                continue;
            }
            let a = &biomes[list[key / 65_536]];
            let b = &biomes[list[key % 65_536]];
            sink.add(
                "MAP_GEOGRAPHY_BIOME_CONFLICT",
                Severity::Error,
                format!("Biomes {} ({}) and {} ({}) overlap with the same priority z={}; give one a higher z", a.id, a.biome, b.id, b.biome, js_number(*z)),
                json!({ "featureId": b.id, "other": a.id, "z": z }),
            );
        }
    }
    // A range mostly over water is almost always a coordinate mistake.
    for range in ranges {
        let mut water = 0usize;
        for index in 0..range.path.xs.len() {
            let cx = f64::min(grid.width as f64 - 1.0, (range.path.xs[index] * grid.width as f64).floor()) as usize;
            let cy = f64::min(grid.height as f64 - 1.0, (range.path.ys[index] * grid.height as f64).floor()) as usize;
            if !is_land(cy * grid.width + cx) {
                water += 1;
            }
        }
        if !lands.is_empty() && water as f64 / range.path.xs.len() as f64 > 0.5 {
            sink.add(
                "MAP_GEOGRAPHY_RANGE_ON_WATER",
                Severity::Warning,
                format!("More than half the vertices of range {} are not on land", range.id),
                json!({ "featureId": range.id }),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn edge_checks(
    lands: &[ResolvedLand],
    plateaus: &[ResolvedPlateau],
    ranges: &[ResolvedRange],
    volcanoes: &[ResolvedVolcano],
    sites: &[ResolvedSite],
    passes: &[ResolvedPass],
    rivers: &[ResolvedRiver],
    frame: GeographyFrame,
    edge_band: &EdgeBand,
    policy: Option<&GeographyEdgePolicy>,
    grid: RasterGrid,
    sink: &mut Sink,
) {
    // A rim or wall ends land inside the band by design, and `none` opts out of the check.
    let mode = policy.and_then(|policy| policy.mode);
    if matches!(mode, Some(EdgeMode::None | EdgeMode::Rim | EdgeMode::Wall)) {
        return;
    }
    let severity = if mode == Some(EdgeMode::SeaBand) { Severity::Error } else { Severity::Warning };
    let fx = edge_band.west_east_px / frame.width as f64;
    let fy = edge_band.north_south_px / frame.height as f64;
    let in_band = |x: f64, y: f64| x < fx || x > 1.0 - fx || y < fy || y > 1.0 - fy;
    let (west_east, north_south) = (js_number(edge_band.west_east_px), js_number(edge_band.north_south_px));
    let mut report = |kind: &str, id: &str, sink: &mut Sink| {
        sink.add(
            "MAP_GEOGRAPHY_FEATURE_IN_EDGE_BAND",
            severity,
            format!("{kind} {id} reaches the edge band ({west_east} pixels east and west, {north_south} north and south); land there is cut by the world wrap"),
            json!({ "featureId": id, "bandPx": edge_band.west_east_px, "polarPx": edge_band.north_south_px }),
        );
    };
    let strip = RowStrip { y0: 0, y1: grid.height };
    let band_columns = (fx * grid.width as f64).ceil();
    let band_rows = (fy * grid.height as f64).ceil();
    let touches_band = |area: &ResolvedArea| -> bool {
        if !(area.bounds.x0 < fx || area.bounds.x1 > 1.0 - fx || area.bounds.y0 < fy || area.bounds.y1 > 1.0 - fy) {
            return false;
        }
        let mut touched = false;
        scan_area_strip(area, grid, strip, |y, x0, x1| {
            if touched {
                return;
            }
            if (y as f64) < band_rows
                || y as f64 >= grid.height as f64 - band_rows
                || (x0 as f64) < band_columns
                || x1 as f64 > grid.width as f64 - band_columns
            {
                touched = true;
            }
        });
        touched
    };
    for land in lands {
        if touches_band(&land.area) {
            report("Land", &land.id, sink);
        }
    }
    for plateau in plateaus {
        if touches_band(&plateau.area) {
            report("Plateau", &plateau.id, sink);
        }
    }
    for range in ranges {
        if (0..range.path.xs.len()).any(|index| in_band(range.path.xs[index], range.path.ys[index])) {
            report("Range", &range.id, sink);
        }
    }
    for volcano in volcanoes {
        if in_band(volcano.at.x, volcano.at.y) {
            report("Volcano", &volcano.id, sink);
        }
    }
    for site in sites {
        if in_band(site.at.x, site.at.y) {
            report("Site", &site.id, sink);
        }
    }
    for pass in passes {
        if in_band(pass.position.x, pass.position.y) {
            report("Pass", &pass.id, sink);
        }
    }
    for river in rivers {
        let mut points: Vec<GeoPoint> = Vec::new();
        if let ResolvedRiverEnd::Point { x, y } | ResolvedRiverEnd::Lake { x, y, .. } = &river.source {
            points.push(GeoPoint { x: *x, y: *y });
        }
        points.extend(river.via.iter().copied());
        if points.iter().any(|p| in_band(p.x, p.y)) {
            report("River", &river.id, sink);
        }
    }
}
