//! Ported from `src/hoi4_agent_tools/map/geography/model.ts, geography/geometry.ts, geography/raster.ts (resolved types and helpers relief reads)`,
//! plus the ring, area, disc and polyline derivations of `geography/resolve.ts` (`ringFrom`,
//! `buildArea`, `discArea`, `buildPolyline`, `emptyClimate`) without their diagnostics.
//!
//! The resolved geography model: the in-memory contract that relief, hydrology, climate, partition
//! and naming stages build on. It is immutable, sorted by id, free of defaults left to guess
//! (every optional input has a documented value here), and independent of the request that made it.
//! Coordinates are normalised frame coordinates (0..1, origin top-left); lengths are fractions of
//! the map width; heights are 0..1 of the relief scale. `GeographyFrame` carries the pixel size so
//! consumers can rasterise without re-deriving any aspect ratio.
//!
//! Every feature kind of the TS model is held: seas, lands, regions, ranges, passes, volcanoes,
//! plateaus, rivers, lakes, biomes, straits, sites, roads, places and the climate. Every type (de)serialises in the TS JSON shape, with typed
//! arrays as plain number arrays (`Array.from`).

// The clamps mirror the TS comparisons and `Math.min`/`Math.max` one for one: `f64::clamp`
// panics when the bounds cross, which the TS expressions tolerate.
#![allow(clippy::manual_clamp)]

use std::collections::BTreeMap;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::math::js_round;

// =============================================================================================
// geometry.ts

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

/// Distance under which a point counts as lying on a boundary.
pub const BOUNDARY_EPSILON: f64 = 1e-9;

pub fn bounds_of(xs: &[f64], ys: &[f64]) -> Bounds {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (&x, &y) in xs.iter().zip(ys) {
        if x < x0 {
            x0 = x;
        }
        if x > x1 {
            x1 = x;
        }
        if y < y0 {
            y0 = y;
        }
        if y > y1 {
            y1 = y;
        }
    }
    Bounds { x0, y0, x1, y1 }
}

pub fn union_bounds(items: &[Bounds]) -> Bounds {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for item in items {
        if item.x0 < x0 {
            x0 = item.x0;
        }
        if item.y0 < y0 {
            y0 = item.y0;
        }
        if item.x1 > x1 {
            x1 = item.x1;
        }
        if item.y1 > y1 {
            y1 = item.y1;
        }
    }
    Bounds { x0, y0, x1, y1 }
}

pub fn bounds_contain(bounds: &Bounds, x: f64, y: f64) -> bool {
    x >= bounds.x0 - BOUNDARY_EPSILON && x <= bounds.x1 + BOUNDARY_EPSILON && y >= bounds.y0 - BOUNDARY_EPSILON && y <= bounds.y1 + BOUNDARY_EPSILON
}

/// Shoelace area in frame units; positive for a counter-clockwise ring with y pointing up.
pub fn signed_area(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len();
    let mut sum = 0.0;
    let mut previous = n.wrapping_sub(1);
    for index in 0..n {
        sum += xs[previous] * ys[index] - xs[index] * ys[previous];
        previous = index;
    }
    sum / 2.0
}

/// `pointSegment`'s result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentDistance {
    pub distance: f64,
    /// Position along the segment, 0 to 1.
    pub t: f64,
}

/// Distance from a point to the closed segment `ab`, and the position along it (0 to 1).
pub fn point_segment(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> SegmentDistance {
    let dx = bx - ax;
    let dy = by - ay;
    let length_squared = dx * dx + dy * dy;
    let mut t = if length_squared == 0.0 { 0.0 } else { ((px - ax) * dx + (py - ay) * dy) / length_squared };
    if t < 0.0 {
        t = 0.0;
    } else if t > 1.0 {
        t = 1.0;
    }
    let qx = ax + t * dx - px;
    let qy = ay + t * dy - py;
    SegmentDistance { distance: (qx * qx + qy * qy).sqrt(), t }
}

/// Even-odd containment; a point within `BOUNDARY_EPSILON` of the ring counts as inside.
pub fn ring_contains(xs: &[f64], ys: &[f64], px: f64, py: f64) -> bool {
    let n = xs.len();
    let mut inside = false;
    let mut previous = n.wrapping_sub(1);
    for index in 0..n {
        let (ax, ay, bx, by) = (xs[previous], ys[previous], xs[index], ys[index]);
        previous = index;
        if point_segment(px, py, ax, ay, bx, by).distance <= BOUNDARY_EPSILON {
            return true;
        }
        if (ay > py) != (by > py) && px < ((bx - ax) * (py - ay)) / (by - ay) + ax {
            inside = !inside;
        }
    }
    inside
}

/// Area centroid of a simple ring (the vertex mean for a zero-area ring).
pub fn ring_centroid(xs: &[f64], ys: &[f64]) -> (f64, f64) {
    let area = signed_area(xs, ys);
    let n = xs.len();
    if area.abs() < 1e-15 {
        let (mut sx, mut sy) = (0.0, 0.0);
        for index in 0..n {
            sx += xs[index];
            sy += ys[index];
        }
        return (sx / n as f64, sy / n as f64);
    }
    let (mut cx, mut cy) = (0.0, 0.0);
    let mut previous = n - 1;
    for index in 0..n {
        let cross = xs[previous] * ys[index] - xs[index] * ys[previous];
        cx += (xs[previous] + xs[index]) * cross;
        cy += (ys[previous] + ys[index]) * cross;
        previous = index;
    }
    (cx / (6.0 * area), cy / (6.0 * area))
}

/// The `a - b` comparator of `Array.prototype.sort` on numbers (NaN compares equal).
fn numeric_order(a: &f64, b: &f64) -> std::cmp::Ordering {
    let difference = a - b;
    if difference < 0.0 {
        std::cmp::Ordering::Less
    } else if difference > 0.0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

/// The midpoint of the longest horizontal span of the shape through its centroid height, which
/// lies inside the shape even when the shape is concave. Deterministic and cheap.
pub fn interior_point(rings: &[&ResolvedRing], centroid_y: f64, bounds: &Bounds) -> (f64, f64) {
    let mut candidates = vec![centroid_y];
    candidates.extend([0.5, 0.25, 0.75, 0.375, 0.625].map(|f| bounds.y0 + (bounds.y1 - bounds.y0) * f));
    let mut best: Option<(f64, f64)> = None;
    let mut best_length = -1.0;
    for &y in &candidates {
        let mut crossings: Vec<f64> = Vec::new();
        for ring in rings {
            let n = ring.xs.len();
            let mut previous = n.wrapping_sub(1);
            for index in 0..n {
                let (ay, by) = (ring.ys[previous], ring.ys[index]);
                if (ay > y) != (by > y) {
                    let (ax, bx) = (ring.xs[previous], ring.xs[index]);
                    crossings.push(ax + ((y - ay) * (bx - ax)) / (by - ay));
                }
                previous = index;
            }
        }
        crossings.sort_by(numeric_order);
        let mut index = 0;
        while index + 1 < crossings.len() {
            let length = crossings[index + 1] - crossings[index];
            if length > best_length {
                best_length = length;
                best = Some(((crossings[index] + crossings[index + 1]) / 2.0, y));
            }
            index += 2;
        }
        if best.is_some() && y == centroid_y && best_length > 0.0 {
            break;
        }
    }
    best.unwrap_or(((bounds.x0 + bounds.x1) / 2.0, (bounds.y0 + bounds.y1) / 2.0))
}

// =============================================================================================
// model.ts

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeographyFrame {
    /// Pixels.
    pub width: usize,
    pub height: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GeographyFeatureKind {
    Sea,
    Land,
    Region,
    Range,
    Pass,
    Volcano,
    Plateau,
    River,
    Lake,
    Biome,
    Strait,
    Site,
    Road,
    Place,
}

/// Fixed order of kinds wherever features are listed together.
pub const GEOGRAPHY_FEATURE_KINDS: [GeographyFeatureKind; 14] = [
    GeographyFeatureKind::Sea,
    GeographyFeatureKind::Land,
    GeographyFeatureKind::Region,
    GeographyFeatureKind::Range,
    GeographyFeatureKind::Pass,
    GeographyFeatureKind::Volcano,
    GeographyFeatureKind::Plateau,
    GeographyFeatureKind::River,
    GeographyFeatureKind::Lake,
    GeographyFeatureKind::Biome,
    GeographyFeatureKind::Strait,
    GeographyFeatureKind::Site,
    GeographyFeatureKind::Road,
    GeographyFeatureKind::Place,
];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GeoPoint {
    pub x: f64,
    pub y: f64,
}

/// A closed ring; the closing edge from the last vertex to the first is implied. Resolution
/// orients outer rings so their shoelace sum is positive and holes so it is negative, whatever
/// order the input listed them in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRing {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub bounds: Bounds,
    /// Frame-unit area, positive for outer rings and negative for holes.
    pub signed_area: f64,
}

impl ResolvedRing {
    /// A ring of these vertices as given, with its bounds and shoelace area.
    pub fn new(xs: Vec<f64>, ys: Vec<f64>) -> Self {
        let bounds = bounds_of(&xs, &ys);
        let signed_area = signed_area(&xs, &ys);
        Self { xs, ys, bounds, signed_area }
    }

    /// The orientation step of `ringFrom`: reverse the vertices unless an outer ring already has a
    /// positive shoelace sum (a hole a negative one), then derive bounds and area. The caller has
    /// removed duplicate vertices and rejected degenerate or crossing rings, as `ringFrom` does
    /// with its diagnostics.
    pub fn oriented(mut xs: Vec<f64>, mut ys: Vec<f64>, outer: bool) -> Self {
        let area = signed_area(&xs, &ys);
        if outer != (area > 0.0) {
            xs.reverse();
            ys.reverse();
        }
        Self::new(xs, ys)
    }
}

/// Union of `outers` minus `holes`; even-odd filling over all rings gives the same result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedArea {
    pub outers: Vec<ResolvedRing>,
    pub holes: Vec<ResolvedRing>,
    pub bounds: Bounds,
    /// Fraction of the whole frame covered (0..1).
    pub area_fraction: f64,
    /// A point inside the area, stable for labels, containment tests and river anchors.
    pub interior: GeoPoint,
}

impl ResolvedArea {
    /// The derivation of `buildArea` from oriented rings (see `ResolvedRing::oriented`): covered
    /// fraction, union bounds of the outers and the interior point of the largest outer. `None`
    /// without an outer ring. The overlap and containment diagnostics of `buildArea` are not run.
    pub fn from_rings(outers: Vec<ResolvedRing>, holes: Vec<ResolvedRing>) -> Option<Self> {
        if outers.is_empty() {
            return None;
        }
        let outer_sum = outers.iter().fold(0.0, |sum, ring| sum + ring.signed_area);
        let hole_sum = holes.iter().fold(0.0, |sum, ring| sum + ring.signed_area);
        let fraction = f64::max(0.0, outer_sum + hole_sum);
        let bounds = union_bounds(&outers.iter().map(|ring| ring.bounds).collect::<Vec<_>>());
        // Centroid of the largest polygon places the label point inside the dominant part.
        let mut largest = &outers[0];
        for ring in &outers[1..] {
            if ring.signed_area > largest.signed_area {
                largest = ring;
            }
        }
        let (_, centroid_y) = ring_centroid(&largest.xs, &largest.ys);
        let mut rings = vec![largest];
        rings.extend(holes.iter().filter(|hole| ring_inside(hole, largest)));
        let (ix, iy) = interior_point(&rings, centroid_y, &largest.bounds);
        Some(Self { outers, holes, bounds, area_fraction: fraction, interior: GeoPoint { x: ix, y: iy } })
    }

    /// `discArea`: a 64-gon of `radius` (a fraction of the map width, stretched by the frame's
    /// aspect on y) around `center`, rotated by repeated multiplication so no trigonometric call
    /// is needed.
    pub fn disc(center: GeoPoint, radius: f64, frame: GeographyFrame) -> Self {
        let mut xs = Vec::with_capacity(DISC_VERTICES);
        let mut ys = Vec::with_capacity(DISC_VERTICES);
        let (mut cos, mut sin) = (1.0_f64, 0.0_f64);
        let ry = radius * (frame.width as f64 / frame.height as f64);
        for _ in 0..DISC_VERTICES {
            xs.push(center.x + radius * cos);
            ys.push(center.y + ry * sin);
            let next_cos = cos * DISC_COS - sin * DISC_SIN;
            sin = sin * DISC_COS + cos * DISC_SIN;
            cos = next_cos;
        }
        let bounds = bounds_of(&xs, &ys);
        let area = signed_area(&xs, &ys);
        if area < 0.0 {
            xs.reverse();
            ys.reverse();
        }
        let oriented = ResolvedRing { xs, ys, bounds, signed_area: area.abs() };
        Self { bounds, area_fraction: oriented.signed_area, interior: center, outers: vec![oriented], holes: Vec::new() }
    }
}

const DISC_VERTICES: usize = 64;
// cos and sin of 2 pi / 64.
const DISC_COS: f64 = 0.995_184_726_672_196_9;
const DISC_SIN: f64 = 0.098_017_140_329_560_6;

fn ring_inside(inner: &ResolvedRing, outer: &ResolvedRing) -> bool {
    ring_contains(&outer.xs, &outer.ys, inner.xs[0], inner.ys[0])
}

/// A polyline with per-vertex half-width and crest height and an arc-length table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolyline {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    /// Fractions of the map width.
    pub half_width: Vec<f64>,
    /// 0..1 of the relief scale.
    pub peak: Vec<f64>,
    pub closed: bool,
    pub bounds: Bounds,
    /// Cumulative length at every vertex in map-width units (x counts 1, y counts height/width), so
    /// one unit equals the whole map width. A closed path has one extra entry for the closing edge.
    pub arc: Vec<f64>,
    /// Total length in map-width units.
    pub length: f64,
}

impl ResolvedPolyline {
    /// The derivation of `buildPolyline` from distinct vertices: bounds, the arc table and the
    /// length. The caller has removed duplicate vertices (and a closing copy of the first vertex
    /// of a closed path) and checked the vertex count, as `buildPolyline` does with diagnostics.
    pub fn new(xs: Vec<f64>, ys: Vec<f64>, half_width: Vec<f64>, peak: Vec<f64>, closed: bool, frame: GeographyFrame) -> Self {
        let n = xs.len();
        let segments = if closed { n } else { n.saturating_sub(1) };
        let mut arc = vec![0.0; segments + 1];
        let aspect = frame.height as f64 / frame.width as f64;
        for index in 0..segments {
            let next = (index + 1) % n;
            let dx = xs[next] - xs[index];
            let dy = (ys[next] - ys[index]) * aspect;
            arc[index + 1] = arc[index] + (dx * dx + dy * dy).sqrt();
        }
        let bounds = bounds_of(&xs, &ys);
        let length = arc[segments];
        Self { xs, ys, half_width, peak, closed, bounds, arc, length }
    }
}

/// A JSON string tag that must equal one literal (the `kind` of a feature).
macro_rules! kind_tag {
    ($name:ident, $text:literal) => {
        #[doc = concat!("The `kind: '", $text, "'` tag of a feature.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub struct $name;

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str($text)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                if text == $text { Ok($name) } else { Err(D::Error::custom(format!("expected kind {:?}, found {:?}", $text, text))) }
            }
        }
    };
}

kind_tag!(SeaTag, "sea");
kind_tag!(LandTag, "land");
kind_tag!(RegionTag, "region");
kind_tag!(RangeTag, "range");
kind_tag!(PassTag, "pass");
kind_tag!(VolcanoTag, "volcano");
kind_tag!(PlateauTag, "plateau");
kind_tag!(RiverTag, "river");
kind_tag!(LakeTag, "lake");
kind_tag!(BiomeTag, "biome");
kind_tag!(StraitTag, "strait");
kind_tag!(SiteTag, "site");
kind_tag!(RoadTag, "road");
kind_tag!(PlaceTag, "place");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SeaKind {
    Ocean,
    Sea,
    Gulf,
    Bay,
    Fjord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSea {
    pub id: String,
    pub kind: SeaTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub area: ResolvedArea,
    /// A `GeographyDepthClass` of the geography schema.
    pub depth_class: String,
    pub ice: f64,
    pub sea_kind: SeaKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LandKind {
    Continent,
    Island,
    Archipelago,
    Peninsula,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RegionSource {
    Explicit,
    Containment,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLand {
    pub id: String,
    pub kind: LandTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub area: ResolvedArea,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_kind: Option<LandKind>,
    /// The declared region, else the region whose area contains this land's interior point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_source: Option<RegionSource>,
    /// A `GeographyBiomeKind` of the geography schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub biome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fertility: Option<f64>,
    pub elevation_base: f64,
    pub coast_detail: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRegion {
    pub id: String,
    pub kind: RegionTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<ResolvedArea>,
    /// Ids of lands that declare or are contained in this region, sorted.
    pub land_ids: Vec<String>,
    /// Target terrain shares as declared (absent shares are not listed). Relief only tests for its
    /// presence; the key order of the TS object is not kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terrain: Option<BTreeMap<String, f64>>,
    /// Typical `[smallest, usual, largest]` provinces per state and province size in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provinces_per_state: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub province_area_px: Option<f64>,
    /// Land in the area is impassable (ZR-28); only ever `Some(true)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impassable: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RangeProfile {
    Ridge,
    Massif,
    Escarpment,
    Wall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RangeBarrier {
    None,
    Impassable,
    FortLine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRange {
    pub id: String,
    pub kind: RangeTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub path: ResolvedPolyline,
    pub profile: RangeProfile,
    pub asymmetry: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snowline: Option<f64>,
    pub spurs: f64,
    pub barrier: RangeBarrier,
    /// Ids of the passes through this range, ordered by position along it.
    pub pass_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PassPositionSource {
    RangeFraction,
    Point,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPass {
    pub id: String,
    pub kind: PassTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub range_id: String,
    /// Position along the range by arc length, 0 to 1.
    pub at: f64,
    /// Fraction of the map width.
    pub width: f64,
    /// Saddle depth, 0 (no dip) to 1 (down to the surrounding ground).
    pub depth: f64,
    pub fort: f64,
    /// The point on the range path at `at`.
    pub position: GeoPoint,
    /// `range-fraction` when the input gave `range` and `at`, `point` when it gave a position.
    pub position_source: PassPositionSource,
    /// Distance from the given position to the range path, in map-width units (0 for a fraction).
    pub offset: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedVolcano {
    pub id: String,
    pub kind: VolcanoTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub at: GeoPoint,
    pub radius: f64,
    pub peak: f64,
    pub crater: f64,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlateauEdge {
    Cliff,
    Ramp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPlateau {
    pub id: String,
    pub kind: PlateauTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub area: ResolvedArea,
    pub height: f64,
    pub edge: PlateauEdge,
}

/// `ResolvedRiverEnd`, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ResolvedRiverEnd {
    Point { x: f64, y: f64 },
    Lake { id: String, x: f64, y: f64 },
    Sea { id: String },
    River { id: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRiver {
    pub id: String,
    pub kind: RiverTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub source: ResolvedRiverEnd,
    pub mouth: ResolvedRiverEnd,
    pub via: Vec<GeoPoint>,
    pub size: f64,
    pub delta: bool,
    /// Ids of rivers whose mouth is this river, sorted.
    pub tributary_ids: Vec<String>,
    /// Straight-line length through the known anchors, in map-width units.
    pub anchor_length: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LakeShape {
    Polygon,
    Disc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LakeGameplay {
    Lake,
    InlandSea,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLake {
    pub id: String,
    pub kind: LakeTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub area: ResolvedArea,
    pub shape: LakeShape,
    /// A `GeographyDepthClass` of the geography schema.
    pub depth_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outflow_id: Option<String>,
    pub gameplay: LakeGameplay,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBiome {
    pub id: String,
    pub kind: BiomeTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub area: ResolvedArea,
    /// A `GeographyBiomeKind` of the geography schema.
    pub biome: String,
    pub density: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fertility: Option<f64>,
    /// Higher wins where polygons overlap; ties between different biomes are an error.
    pub z: f64,
}

/// `ResolvedStraitEnd`, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ResolvedStraitEnd {
    #[serde(rename_all = "camelCase")]
    Point {
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        land_id: Option<String>,
    },
    Land {
        id: String,
    },
}

/// `ends`: `declared` when the input named the ends, `derived` when they are the lands nearest the
/// path ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StraitEnds {
    Declared,
    Derived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StraitRule {
    Open,
    ArmyClosed,
    NavyClosed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedStrait {
    pub id: String,
    pub kind: StraitTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub between: [ResolvedStraitEnd; 2],
    pub ends: StraitEnds,
    /// The channel centre line through the water, when the input gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<GeoPoint>>,
    pub rule: StraitRule,
    pub width: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSite {
    pub id: String,
    pub kind: SiteTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A `GeographySiteKind` of the geography schema.
    pub site_kind: String,
    pub at: GeoPoint,
    pub importance: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// What a `mine` site yields: a `GeographyResource` of the geography schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    pub on_water: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lake_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRoad {
    pub id: String,
    pub kind: RoadTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub path: ResolvedPolyline,
    pub importance: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPlace {
    pub id: String,
    pub kind: PlaceTag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A `GeographyPlaceKind` of the geography schema.
    pub place_kind: String,
    pub at: GeoPoint,
    /// What the model says is under the point: `land`, `lake`, `sea` or `open-water`.
    pub surface: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClimateTemperature {
    pub warm: f64,
    pub cold: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedClimate {
    /// Compass bearing the prevailing wind blows from.
    pub wind_from: f64,
    pub temperature: ClimateTemperature,
    pub warm_band_y: f64,
    pub rain_scale: f64,
    pub seasonality: f64,
    /// True when the model sets any climate field; false means every value is a default.
    pub declared: bool,
}

impl ResolvedClimate {
    /// `emptyClimate`: every value at its `GEOGRAPHY_DEFAULTS.climate` default, undeclared.
    pub fn undeclared() -> Self {
        Self {
            wind_from: 270.0,
            temperature: ClimateTemperature { warm: 24.0, cold: -10.0 },
            warm_band_y: 0.5,
            rain_scale: 1.0,
            seasonality: 0.5,
            declared: false,
        }
    }
}

/// `ResolvedSurface`: what the model says is at a point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "surface", rename_all = "kebab-case")]
pub enum ResolvedSurface {
    Land {
        id: String,
    },
    Lake {
        id: String,
    },
    Sea {
        id: String,
    },
    /// Water that no sea, lake or land feature claims; the open ocean of the model.
    OpenWater,
}

/// The resolved model (the relief part of it), with lookup by id and by point. Construct it as
/// a struct literal (lists sorted by id, biomes by ascending `z` then id, as `resolveGeography`
/// leaves them), start from `ResolvedGeography::empty`, or read a TS JSON dump with serde.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedGeography {
    pub frame: GeographyFrame,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub seas: Vec<ResolvedSea>,
    pub lands: Vec<ResolvedLand>,
    pub regions: Vec<ResolvedRegion>,
    pub ranges: Vec<ResolvedRange>,
    pub passes: Vec<ResolvedPass>,
    pub volcanoes: Vec<ResolvedVolcano>,
    pub plateaus: Vec<ResolvedPlateau>,
    pub rivers: Vec<ResolvedRiver>,
    pub lakes: Vec<ResolvedLake>,
    /// Ordered by ascending `z`, then id: later entries win.
    pub biomes: Vec<ResolvedBiome>,
    #[serde(default)]
    pub straits: Vec<ResolvedStrait>,
    #[serde(default)]
    pub sites: Vec<ResolvedSite>,
    #[serde(default)]
    pub roads: Vec<ResolvedRoad>,
    #[serde(default)]
    pub places: Vec<ResolvedPlace>,
    pub climate: ResolvedClimate,
    /// Vertices of every ring and path in the model.
    pub point_count: f64,
}

/// The last item of a list with this id: the entry a TS `Map` built from the list keeps.
fn last_with_id<'a, T>(items: &'a [T], id: &str, id_of: impl Fn(&T) -> &str) -> Option<&'a T> {
    items.iter().rev().find(|item| id_of(item) == id)
}

impl ResolvedGeography {
    /// A model of `frame` with no feature and the default, undeclared climate.
    pub fn empty(frame: GeographyFrame) -> Self {
        Self {
            frame,
            hash: String::new(),
            name: None,
            description: None,
            seas: Vec::new(),
            lands: Vec::new(),
            regions: Vec::new(),
            ranges: Vec::new(),
            passes: Vec::new(),
            volcanoes: Vec::new(),
            plateaus: Vec::new(),
            rivers: Vec::new(),
            lakes: Vec::new(),
            biomes: Vec::new(),
            straits: Vec::new(),
            sites: Vec::new(),
            roads: Vec::new(),
            places: Vec::new(),
            climate: ResolvedClimate::undeclared(),
            point_count: 0.0,
        }
    }

    /// `find(id)?.kind`: the kind of the feature with this id. TS builds its map over every kind in
    /// `GEOGRAPHY_FEATURE_KINDS` order, so a later kind would win a (resolution-rejected) clash.
    pub fn kind_of(&self, id: &str) -> Option<GeographyFeatureKind> {
        use GeographyFeatureKind as K;
        let lists: [(K, bool); 14] = [
            (K::Sea, self.seas.iter().any(|f| f.id == id)),
            (K::Land, self.lands.iter().any(|f| f.id == id)),
            (K::Region, self.regions.iter().any(|f| f.id == id)),
            (K::Range, self.ranges.iter().any(|f| f.id == id)),
            (K::Pass, self.passes.iter().any(|f| f.id == id)),
            (K::Volcano, self.volcanoes.iter().any(|f| f.id == id)),
            (K::Plateau, self.plateaus.iter().any(|f| f.id == id)),
            (K::River, self.rivers.iter().any(|f| f.id == id)),
            (K::Lake, self.lakes.iter().any(|f| f.id == id)),
            (K::Biome, self.biomes.iter().any(|f| f.id == id)),
            (K::Strait, self.straits.iter().any(|f| f.id == id)),
            (K::Site, self.sites.iter().any(|f| f.id == id)),
            (K::Road, self.roads.iter().any(|f| f.id == id)),
            (K::Place, self.places.iter().any(|f| f.id == id)),
        ];
        lists.iter().rev().find(|(_, present)| *present).map(|(kind, _)| *kind)
    }

    /// Number of distinct feature ids (`featureCount`).
    pub fn feature_count(&self) -> usize {
        let mut ids: Vec<&str> = Vec::new();
        ids.extend(self.seas.iter().map(|f| f.id.as_str()));
        ids.extend(self.lands.iter().map(|f| f.id.as_str()));
        ids.extend(self.regions.iter().map(|f| f.id.as_str()));
        ids.extend(self.ranges.iter().map(|f| f.id.as_str()));
        ids.extend(self.passes.iter().map(|f| f.id.as_str()));
        ids.extend(self.volcanoes.iter().map(|f| f.id.as_str()));
        ids.extend(self.plateaus.iter().map(|f| f.id.as_str()));
        ids.extend(self.rivers.iter().map(|f| f.id.as_str()));
        ids.extend(self.lakes.iter().map(|f| f.id.as_str()));
        ids.extend(self.biomes.iter().map(|f| f.id.as_str()));
        ids.extend(self.straits.iter().map(|f| f.id.as_str()));
        ids.extend(self.sites.iter().map(|f| f.id.as_str()));
        ids.extend(self.roads.iter().map(|f| f.id.as_str()));
        ids.extend(self.places.iter().map(|f| f.id.as_str()));
        ids.sort_unstable();
        ids.dedup();
        ids.len()
    }

    /// `get('sea', id)`.
    pub fn get_sea(&self, id: &str) -> Option<&ResolvedSea> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Sea)).then(|| last_with_id(&self.seas, id, |f| &f.id)).flatten()
    }

    /// `get('land', id)`.
    pub fn get_land(&self, id: &str) -> Option<&ResolvedLand> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Land)).then(|| last_with_id(&self.lands, id, |f| &f.id)).flatten()
    }

    /// `get('region', id)`.
    pub fn get_region(&self, id: &str) -> Option<&ResolvedRegion> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Region)).then(|| last_with_id(&self.regions, id, |f| &f.id)).flatten()
    }

    /// `get('range', id)`.
    pub fn get_range(&self, id: &str) -> Option<&ResolvedRange> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Range)).then(|| last_with_id(&self.ranges, id, |f| &f.id)).flatten()
    }

    /// `get('pass', id)`.
    pub fn get_pass(&self, id: &str) -> Option<&ResolvedPass> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Pass)).then(|| last_with_id(&self.passes, id, |f| &f.id)).flatten()
    }

    /// `get('volcano', id)`.
    pub fn get_volcano(&self, id: &str) -> Option<&ResolvedVolcano> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Volcano)).then(|| last_with_id(&self.volcanoes, id, |f| &f.id)).flatten()
    }

    /// `get('plateau', id)`.
    pub fn get_plateau(&self, id: &str) -> Option<&ResolvedPlateau> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Plateau)).then(|| last_with_id(&self.plateaus, id, |f| &f.id)).flatten()
    }

    /// `get('river', id)`.
    pub fn get_river(&self, id: &str) -> Option<&ResolvedRiver> {
        (self.kind_of(id) == Some(GeographyFeatureKind::River)).then(|| last_with_id(&self.rivers, id, |f| &f.id)).flatten()
    }

    /// `get('lake', id)`.
    pub fn get_lake(&self, id: &str) -> Option<&ResolvedLake> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Lake)).then(|| last_with_id(&self.lakes, id, |f| &f.id)).flatten()
    }

    /// `get('biome', id)`.
    pub fn get_biome(&self, id: &str) -> Option<&ResolvedBiome> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Biome)).then(|| last_with_id(&self.biomes, id, |f| &f.id)).flatten()
    }

    /// `get('strait', id)`.
    pub fn get_strait(&self, id: &str) -> Option<&ResolvedStrait> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Strait)).then(|| last_with_id(&self.straits, id, |f| &f.id)).flatten()
    }

    /// `get('site', id)`.
    pub fn get_site(&self, id: &str) -> Option<&ResolvedSite> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Site)).then(|| last_with_id(&self.sites, id, |f| &f.id)).flatten()
    }

    /// `get('road', id)`.
    pub fn get_road(&self, id: &str) -> Option<&ResolvedRoad> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Road)).then(|| last_with_id(&self.roads, id, |f| &f.id)).flatten()
    }

    /// `get('place', id)`.
    pub fn get_place(&self, id: &str) -> Option<&ResolvedPlace> {
        (self.kind_of(id) == Some(GeographyFeatureKind::Place)).then(|| last_with_id(&self.places, id, |f| &f.id)).flatten()
    }

    /// The first land (by id) containing the point, if any.
    pub fn land_id_at(&self, x: f64, y: f64) -> Option<&str> {
        self.lands.iter().find(|land| resolved_area_contains(&land.area, x, y)).map(|land| land.id.as_str())
    }

    /// What the model says is at a point. Lakes carve land; land beats sea; a point in no feature is
    /// open water. Boundaries belong to the feature (a coastline point is land).
    pub fn surface_at(&self, x: f64, y: f64) -> ResolvedSurface {
        if let Some(lake) = self.lakes.iter().find(|lake| resolved_area_contains(&lake.area, x, y)) {
            return ResolvedSurface::Lake { id: lake.id.clone() };
        }
        if let Some(land) = self.lands.iter().find(|land| resolved_area_contains(&land.area, x, y)) {
            return ResolvedSurface::Land { id: land.id.clone() };
        }
        if let Some(sea) = self.seas.iter().find(|sea| resolved_area_contains(&sea.area, x, y)) {
            return ResolvedSurface::Sea { id: sea.id.clone() };
        }
        ResolvedSurface::OpenWater
    }

    pub fn is_land_at(&self, x: f64, y: f64) -> bool {
        matches!(self.surface_at(x, y), ResolvedSurface::Land { .. })
    }
}

/// `areaContains`: inside an outer ring (boundary included) and strictly inside no hole.
pub fn resolved_area_contains(area: &ResolvedArea, x: f64, y: f64) -> bool {
    if !bounds_contain(&area.bounds, x, y) {
        return false;
    }
    let inside = area.outers.iter().any(|ring| bounds_contain(&ring.bounds, x, y) && ring_contains(&ring.xs, &ring.ys, x, y));
    if !inside {
        return false;
    }
    !area.holes.iter().any(|hole| bounds_contain(&hole.bounds, x, y) && ring_contains_strictly(hole, x, y))
}

/// A hole boundary belongs to the shape: only points strictly inside the hole are excluded.
fn ring_contains_strictly(ring: &ResolvedRing, x: f64, y: f64) -> bool {
    let n = ring.xs.len();
    let mut inside = false;
    let mut previous = n.wrapping_sub(1);
    for index in 0..n {
        let (ay, by) = (ring.ys[previous], ring.ys[index]);
        if (ay > y) != (by > y) {
            let (ax, bx) = (ring.xs[previous], ring.xs[index]);
            if x < ax + ((y - ay) * (bx - ax)) / (by - ay) {
                inside = !inside;
            }
        }
        previous = index;
    }
    inside
}

/// Distance from a point to the nearest ring edge of the area, inside or outside, in map-width
/// units (`aspect` is height over width, so one unit is the whole map width on both axes).
pub fn area_boundary_distance(area: &ResolvedArea, x: f64, y: f64, aspect: f64) -> f64 {
    let mut best = f64::INFINITY;
    for ring in area.outers.iter().chain(&area.holes) {
        let n = ring.xs.len();
        let mut previous = n.wrapping_sub(1);
        for index in 0..n {
            let found = point_segment(x, y * aspect, ring.xs[previous], ring.ys[previous] * aspect, ring.xs[index], ring.ys[index] * aspect).distance;
            if found < best {
                best = found;
            }
            previous = index;
        }
    }
    best
}

// =============================================================================================
// raster.ts
//
// Rasterisation of the resolved geography on the map grid, in horizontal strips so a 13-million
// pixel map never needs a full-size scratch buffer. Pixel `(i, j)` covers
// `[i / width, (i + 1) / width) x [j / height, (j + 1) / height)` of the frame and is sampled at
// its centre. All helpers use `+ - * /` and `sqrt` only, so results are identical on every
// platform.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RasterGrid {
    pub width: usize,
    pub height: usize,
}

impl From<GeographyFrame> for RasterGrid {
    fn from(frame: GeographyFrame) -> Self {
        Self { width: frame.width, height: frame.height }
    }
}

/// Rows `[y0, y1)` of the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowStrip {
    pub y0: usize,
    pub y1: usize,
}

pub fn strip_rows(strip: RowStrip) -> usize {
    strip.y1.saturating_sub(strip.y0)
}

/// Split the grid into strips of at most `rows` rows, top to bottom (TS default `rows = 64`).
pub fn row_strips(grid: RasterGrid, rows: usize) -> Vec<RowStrip> {
    let mut strips = Vec::new();
    let mut y0 = 0;
    while y0 < grid.height {
        strips.push(RowStrip { y0, y1: grid.height.min(y0 + rows) });
        y0 += rows;
    }
    strips
}

/// A pixel position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pixel {
    pub x: usize,
    pub y: usize,
}

/// The pixel containing a frame point, clamped to the grid.
pub fn point_to_pixel(grid: RasterGrid, x: f64, y: f64) -> Pixel {
    let clamp = |value: f64, size: usize| f64::max(0.0, f64::min(size as f64 - 1.0, value)) as usize;
    Pixel { x: clamp((x * grid.width as f64).floor(), grid.width), y: clamp((y * grid.height as f64).floor(), grid.height) }
}

/// Area covered by a shape in pixels (analytic, not counted).
pub fn area_pixels(area: &ResolvedArea, grid: RasterGrid) -> f64 {
    area.area_fraction * grid.width as f64 * grid.height as f64
}

/// Visit the horizontal spans `[x0, x1)` of row `y` covered by the area, for every row of the
/// strip. Even-odd filling over all outer rings and holes; spans of one row are ordered and do not
/// overlap.
pub fn scan_area_strip(area: &ResolvedArea, grid: RasterGrid, strip: RowStrip, mut visit: impl FnMut(usize, usize, usize)) {
    if strip_rows(strip) == 0 {
        return;
    }
    let width = grid.width as f64;
    let height = grid.height as f64;
    let lo = f64::max(strip.y0 as f64, (area.bounds.y0 * height - 0.5).ceil());
    let hi = f64::min(strip.y1 as f64, (area.bounds.y1 * height - 0.5).ceil() + 1.0);
    if hi <= lo {
        return;
    }
    let lo_row = lo as usize;
    let mut crossings: Vec<Vec<f64>> = vec![Vec::new(); (hi - lo) as usize];
    for ring in area.outers.iter().chain(&area.holes) {
        let n = ring.xs.len();
        let mut previous = n.wrapping_sub(1);
        for index in 0..n {
            let (ay, by) = (ring.ys[previous], ring.ys[index]);
            let (ax, bx) = (ring.xs[previous], ring.xs[index]);
            previous = index;
            if ay == by {
                continue;
            }
            let ymin = ay.min(by);
            let ymax = ay.max(by);
            let first = f64::max(lo, (ymin * height - 0.5).ceil());
            let last = f64::min(hi, (ymax * height - 0.5).ceil());
            if last <= first {
                continue;
            }
            for row in first as usize..last as usize {
                let yc = (row as f64 + 0.5) / height;
                crossings[row - lo_row].push((ax + ((yc - ay) * (bx - ax)) / (by - ay)) * width);
            }
        }
    }
    for (offset, list) in crossings.iter_mut().enumerate() {
        if list.len() < 2 {
            continue;
        }
        list.sort_by(numeric_order);
        let mut index = 0;
        while index + 1 < list.len() {
            let x0 = f64::max(0.0, (list[index] - 0.5).ceil());
            let x1 = f64::min(width, (list[index + 1] - 0.5).ceil());
            if x1 > x0 {
                visit(lo_row + offset, x0 as usize, x1 as usize);
            }
            index += 2;
        }
    }
}

/// `TypedArray.prototype.fill(value, start, end)`: relative indices (negative counts from the
/// end) clamped to the array.
pub fn typed_fill<T: Copy>(target: &mut [T], value: T, start: i64, end: i64) {
    let length = target.len() as i64;
    let resolve = |index: i64| if index < 0 { (length + index).max(0) } else { index.min(length) };
    let (start, end) = (resolve(start), resolve(end));
    if start < end {
        target[start as usize..end as usize].fill(value);
    }
}

/// Write `value` into a strip-sized buffer (`width * rows` cells) for every pixel the area covers.
/// The caller converts `value` to the buffer's element type as the TS typed array would.
pub fn fill_area_strip<T: Copy>(area: &ResolvedArea, grid: RasterGrid, strip: RowStrip, target: &mut [T], value: T) {
    scan_area_strip(area, grid, strip, |y, x0, x1| {
        let base = ((y - strip.y0) * grid.width) as i64;
        typed_fill(target, value, base + x0 as i64, base + x1 as i64);
    });
}

/// Number of pixels of the area inside a strip; summed over strips this is the exact pixel area.
pub fn count_area_strip(area: &ResolvedArea, grid: RasterGrid, strip: RowStrip) -> usize {
    let mut count = 0;
    scan_area_strip(area, grid, strip, |_, x0, x1| count += x1 - x0);
    count
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolylineSample {
    pub x: f64,
    pub y: f64,
    /// Unit tangent in pixel space (x east, y south).
    pub tangent_x: f64,
    pub tangent_y: f64,
    pub half_width: f64,
    pub peak: f64,
}

/// Number of segments in a path, counting the closing edge of a closed path.
pub fn segment_count(line: &ResolvedPolyline) -> usize {
    if line.closed { line.xs.len() } else { line.xs.len().saturating_sub(1) }
}

/// The point at arc fraction `t` (0..1) with interpolated half-width and crest height.
pub fn sample_along(line: &ResolvedPolyline, frame: RasterGrid, t: f64) -> PolylineSample {
    let clamped = f64::max(0.0, f64::min(1.0, t));
    let target = clamped * line.length;
    let segments = segment_count(line) as i64;
    let mut low: i64 = 0;
    let mut high: i64 = segments - 1;
    while low < high {
        let middle = (low + high) >> 1;
        if line.arc[(middle + 1) as usize] < target {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let low = low as usize;
    let next = (low + 1) % line.xs.len();
    let start = line.arc[low];
    let end = line.arc[low + 1];
    let local = if end > start { f64::max(0.0, f64::min(1.0, (target - start) / (end - start))) } else { 0.0 };
    let dx = (line.xs[next] - line.xs[low]) * frame.width as f64;
    let dy = (line.ys[next] - line.ys[low]) * frame.height as f64;
    let length = (dx * dx + dy * dy).sqrt();
    PolylineSample {
        x: line.xs[low] + (line.xs[next] - line.xs[low]) * local,
        y: line.ys[low] + (line.ys[next] - line.ys[low]) * local,
        tangent_x: if length == 0.0 { 1.0 } else { dx / length },
        tangent_y: if length == 0.0 { 0.0 } else { dy / length },
        half_width: line.half_width[low] + (line.half_width[next] - line.half_width[low]) * local,
        peak: line.peak[low] + (line.peak[next] - line.peak[low]) * local,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolylineProjection {
    /// The nearest point on the path, in frame coordinates.
    pub x: f64,
    pub y: f64,
    /// Arc fraction (0..1) of that point.
    pub at: f64,
    /// Distance to it in map-width units.
    pub distance: f64,
    /// Index of the segment holding it.
    pub segment: usize,
    /// Interpolated half-width there, a fraction of the map width.
    pub half_width: f64,
}

/// The point of a path nearest to a frame point, measured in map-width units so a unit step east and
/// a unit step south are the same distance. The first of equally near segments wins.
pub fn nearest_on_polyline(line: &ResolvedPolyline, frame: RasterGrid, x: f64, y: f64) -> PolylineProjection {
    let aspect = frame.height as f64 / frame.width as f64;
    let segments = segment_count(line);
    let (mut best_distance, mut best_t, mut best_segment) = (f64::INFINITY, 0.0, 0);
    for segment in 0..segments {
        let next = (segment + 1) % line.xs.len();
        let found = point_segment(x, y * aspect, line.xs[segment], line.ys[segment] * aspect, line.xs[next], line.ys[next] * aspect);
        if found.distance < best_distance {
            best_distance = found.distance;
            best_t = found.t;
            best_segment = segment;
        }
    }
    let next = (best_segment + 1) % line.xs.len();
    let start = line.arc[best_segment];
    let end = line.arc[best_segment + 1];
    PolylineProjection {
        x: line.xs[best_segment] + (line.xs[next] - line.xs[best_segment]) * best_t,
        y: line.ys[best_segment] + (line.ys[next] - line.ys[best_segment]) * best_t,
        at: if line.length == 0.0 { 0.0 } else { (start + (end - start) * best_t) / line.length },
        distance: best_distance,
        segment: best_segment,
        half_width: line.half_width[best_segment] + (line.half_width[next] - line.half_width[best_segment]) * best_t,
    }
}

/// Visit every pixel a path touches, in path order, once per run (8-connected Bresenham between the
/// pixels of consecutive vertices). `t` is the arc fraction at the visited pixel.
pub fn for_each_polyline_pixel(line: &ResolvedPolyline, grid: RasterGrid, strip: RowStrip, mut visit: impl FnMut(usize, usize, f64)) {
    let segments = segment_count(line);
    let mut last_key: Option<usize> = None;
    for segment in 0..segments {
        let next = (segment + 1) % line.xs.len();
        let a = point_to_pixel(grid, line.xs[segment], line.ys[segment]);
        let b = point_to_pixel(grid, line.xs[next], line.ys[next]);
        let (ax, ay, bx, by) = (a.x as f64, a.y as f64, b.x as f64, b.y as f64);
        let steps = a.x.abs_diff(b.x).max(a.y.abs_diff(b.y));
        let start_arc = line.arc[segment];
        let end_arc = line.arc[segment + 1];
        for step in 0..=steps {
            let f = if steps == 0 { 0.0 } else { step as f64 / steps as f64 };
            // Rounding at .5 goes up, deterministically.
            let x = (ax + (bx - ax) * f + 0.5).floor() as usize;
            let y = (ay + (by - ay) * f + 0.5).floor() as usize;
            let key = y * grid.width + x;
            if last_key == Some(key) {
                continue;
            }
            last_key = Some(key);
            if y < strip.y0 || y >= strip.y1 {
                continue;
            }
            visit(x, y, if line.length == 0.0 { 0.0 } else { (start_arc + (end_arc - start_arc) * f) / line.length });
        }
    }
}

/// Nearest-segment distance field for one strip; the input to ridge and valley profiles.
#[derive(Debug, Clone, PartialEq)]
pub struct BandStrip {
    pub strip: RowStrip,
    pub width: usize,
    /// Distance in pixels to the nearest path point, `Infinity` outside the searched band.
    pub distance: Vec<f32>,
    /// Arc fraction (0..1) of the nearest path point.
    pub t: Vec<f32>,
    /// +1 on the right of travel as drawn on screen (x east, y south), -1 on the left, 0 on the path.
    pub side: Vec<i8>,
}

pub fn create_band_strip(grid: RasterGrid, strip: RowStrip) -> BandStrip {
    let cells = grid.width * strip_rows(strip);
    BandStrip { strip, width: grid.width, distance: vec![f32::INFINITY; cells], t: vec![0.0; cells], side: vec![0; cells] }
}

/// Reset a band so the buffer can be reused for the next path or strip.
pub fn clear_band_strip(band: &mut BandStrip) {
    band.distance.fill(f32::INFINITY);
    band.t.fill(0.0);
    band.side.fill(0);
}

/// For every pixel of the strip within `max_distance_px` of the path, store the distance to the
/// nearest segment, the arc fraction there and the side. The first of equally near segments wins.
pub fn rasterize_band_strip(line: &ResolvedPolyline, grid: RasterGrid, strip: RowStrip, max_distance_px: f64, band: &mut BandStrip) {
    let segments = segment_count(line);
    let width = grid.width as f64;
    let height = grid.height as f64;
    for segment in 0..segments {
        let next = (segment + 1) % line.xs.len();
        let ax = line.xs[segment] * width;
        let ay = line.ys[segment] * height;
        let bx = line.xs[next] * width;
        let by = line.ys[next] * height;
        let sx = bx - ax;
        let sy = by - ay;
        let length_squared = sx * sx + sy * sy;
        let length = length_squared.sqrt();
        let tx = if length == 0.0 { 1.0 } else { sx / length };
        let ty = if length == 0.0 { 0.0 } else { sy / length };
        let min_x = f64::max(0.0, (ax.min(bx) - max_distance_px - 1.0).floor()) as i64;
        let max_x = f64::min(width - 1.0, (ax.max(bx) + max_distance_px).ceil()) as i64;
        let min_y = f64::max(strip.y0 as f64, (ay.min(by) - max_distance_px - 1.0).floor()) as i64;
        let max_y = f64::min(strip.y1 as f64 - 1.0, (ay.max(by) + max_distance_px).ceil()) as i64;
        let start_arc = line.arc[segment];
        let end_arc = line.arc[segment + 1];
        for y in min_y..=max_y {
            let py = y as f64 + 0.5;
            for x in min_x..=max_x {
                let px = x as f64 + 0.5;
                let mut along = if length_squared == 0.0 { 0.0 } else { ((px - ax) * sx + (py - ay) * sy) / length_squared };
                if along < 0.0 {
                    along = 0.0;
                } else if along > 1.0 {
                    along = 1.0;
                }
                let qx = ax + along * sx;
                let qy = ay + along * sy;
                let ox = px - qx;
                let oy = py - qy;
                let distance = (ox * ox + oy * oy).sqrt();
                if distance > max_distance_px {
                    continue;
                }
                let cell = (y as usize - strip.y0) * grid.width + x as usize;
                if distance >= f64::from(band.distance[cell]) {
                    continue;
                }
                band.distance[cell] = distance as f32;
                band.t[cell] = (if line.length == 0.0 { 0.0 } else { (start_arc + (end_arc - start_arc) * along) / line.length }) as f32;
                let cross = tx * oy - ty * ox;
                band.side[cell] = if cross > 1e-9 {
                    1
                } else if cross < -1e-9 {
                    -1
                } else {
                    0
                };
            }
        }
    }
}

/// Visit every pixel whose centre lies within `radius_fraction` (of the map width) of the point.
pub fn for_each_disc_pixel(center: GeoPoint, radius_fraction: f64, grid: RasterGrid, strip: RowStrip, mut visit: impl FnMut(usize, usize, f64)) {
    let cx = center.x * grid.width as f64;
    let cy = center.y * grid.height as f64;
    let radius = radius_fraction * grid.width as f64;
    let min_x = f64::max(0.0, (cx - radius - 1.0).floor()) as i64;
    let max_x = f64::min(grid.width as f64 - 1.0, (cx + radius).ceil()) as i64;
    let min_y = f64::max(strip.y0 as f64, (cy - radius - 1.0).floor()) as i64;
    let max_y = f64::min(strip.y1 as f64 - 1.0, (cy + radius).ceil()) as i64;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dx = x as f64 + 0.5 - cx;
            let dy = y as f64 + 0.5 - cy;
            let distance = (dx * dx + dy * dy).sqrt();
            if distance <= radius {
                visit(x as usize, y as usize, distance);
            }
        }
    }
}

/// A coarse grid for validation and previews: at most `max_width` pixels wide, same aspect ratio
/// (TS default `maxWidth = 512`).
pub fn analysis_grid(frame: RasterGrid, max_width: f64) -> RasterGrid {
    let scale = f64::min(1.0, max_width / frame.width as f64);
    RasterGrid { width: f64::max(1.0, js_round(frame.width as f64 * scale)) as usize, height: f64::max(1.0, js_round(frame.height as f64 * scale)) as usize }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> ResolvedArea {
        let ring = ResolvedRing::oriented(vec![x0, x1, x1, x0], vec![y0, y0, y1, y1], true);
        ResolvedArea::from_rings(vec![ring], Vec::new()).unwrap()
    }

    #[test]
    fn rings_and_areas_derive_like_resolve() {
        // Clockwise on screen is a negative shoelace sum here; an outer ring is reversed.
        let ring = ResolvedRing::oriented(vec![0.0, 0.0, 1.0], vec![0.0, 1.0, 0.0], true);
        assert!(ring.signed_area > 0.0);
        assert_eq!(ring.xs, vec![1.0, 0.0, 0.0]);
        let hole = ResolvedRing::oriented(vec![0.4, 0.6, 0.6, 0.4], vec![0.4, 0.4, 0.6, 0.6], false);
        assert!(hole.signed_area < 0.0);
        let outer = ResolvedRing::oriented(vec![0.0, 1.0, 1.0, 0.0], vec![0.0, 0.0, 1.0, 1.0], true);
        let area = ResolvedArea::from_rings(vec![outer], vec![hole]).unwrap();
        assert!((area.area_fraction - 0.96).abs() < 1e-12);
        assert_eq!(area.bounds, Bounds { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 });
        // The centroid row is split by the hole: the longer span of the two wins.
        assert_eq!(area.interior, GeoPoint { x: 0.2, y: 0.5 });
        assert!(resolved_area_contains(&area, 0.1, 0.1));
        assert!(!resolved_area_contains(&area, 0.5, 0.5));
        // The strict even-odd test is half-open, as in TS: the right edge of a hole belongs to the
        // shape, the left edge (x < crossing) to the hole.
        assert!(resolved_area_contains(&area, 0.6, 0.5));
        assert!(!resolved_area_contains(&area, 0.4, 0.5));
        assert!(ResolvedArea::from_rings(Vec::new(), Vec::new()).is_none());
    }

    #[test]
    fn disc_area_is_a_positive_64_gon() {
        let disc = ResolvedArea::disc(GeoPoint { x: 0.5, y: 0.5 }, 0.1, GeographyFrame { width: 200, height: 100 });
        assert_eq!(disc.outers[0].xs.len(), 64);
        assert!(disc.area_fraction > 0.0);
        assert!((disc.bounds.y1 - 0.7).abs() < 1e-9);
        assert_eq!(disc.interior, GeoPoint { x: 0.5, y: 0.5 });
    }

    #[test]
    fn polyline_arc_counts_y_by_aspect() {
        let frame = GeographyFrame { width: 200, height: 100 };
        let line = ResolvedPolyline::new(vec![0.0, 0.5, 0.5], vec![0.0, 0.0, 1.0], vec![0.01; 3], vec![0.5, 1.0, 0.0], false, frame);
        assert_eq!(line.arc, vec![0.0, 0.5, 1.0]);
        assert_eq!(line.length, 1.0);
        let closed = ResolvedPolyline::new(vec![0.0, 1.0, 1.0], vec![0.0, 0.0, 1.0], vec![0.0; 3], vec![0.0; 3], true, frame);
        assert_eq!(closed.arc.len(), 4);
        let sample = sample_along(&line, frame.into(), 0.25);
        assert_eq!((sample.x, sample.y, sample.peak, sample.tangent_x), (0.25, 0.0, 0.75, 1.0));
        let sample = sample_along(&line, frame.into(), 0.75);
        assert_eq!((sample.x, sample.y, sample.tangent_y), (0.5, 0.5, 1.0));
        let nearest = nearest_on_polyline(&line, frame.into(), 0.7, 0.5);
        assert_eq!(nearest.segment, 1);
        assert!((nearest.at - 0.75).abs() < 1e-12);
        assert!((nearest.distance - 0.2).abs() < 1e-12);
    }

    #[test]
    fn scan_fills_pixel_centres_inside_the_area() {
        let grid = RasterGrid { width: 10, height: 10 };
        let area = square(0.2, 0.2, 0.55, 0.5);
        let mut spans = Vec::new();
        scan_area_strip(&area, grid, RowStrip { y0: 0, y1: 10 }, |y, x0, x1| spans.push((y, x0, x1)));
        assert_eq!(spans, vec![(2, 2, 5), (3, 2, 5), (4, 2, 5)]);
        let mut strip = vec![0_u8; 20];
        fill_area_strip(&area, grid, RowStrip { y0: 3, y1: 5 }, &mut strip, 7);
        assert_eq!(&strip[0..6], &[0, 0, 7, 7, 7, 0]);
        assert_eq!(count_area_strip(&area, grid, RowStrip { y0: 0, y1: 10 }), 9);
        assert_eq!(
            row_strips(RasterGrid { width: 1, height: 130 }, 64),
            vec![RowStrip { y0: 0, y1: 64 }, RowStrip { y0: 64, y1: 128 }, RowStrip { y0: 128, y1: 130 }]
        );
    }

    #[test]
    fn typed_fill_follows_js_relative_indices() {
        let mut values = [0_u8; 5];
        typed_fill(&mut values, 1, -2, 10);
        assert_eq!(values, [0, 0, 0, 1, 1]);
        typed_fill(&mut values, 2, 3, 1);
        assert_eq!(values, [0, 0, 0, 1, 1]);
    }

    #[test]
    fn polyline_pixels_and_bands() {
        let frame = GeographyFrame { width: 10, height: 10 };
        let grid: RasterGrid = frame.into();
        let line = ResolvedPolyline::new(vec![0.05, 0.45], vec![0.05, 0.25], vec![0.0; 2], vec![0.0; 2], false, frame);
        let mut pixels = Vec::new();
        for_each_polyline_pixel(&line, grid, RowStrip { y0: 0, y1: 10 }, |x, y, _| pixels.push((x, y)));
        assert_eq!(pixels, vec![(0, 0), (1, 1), (2, 1), (3, 2), (4, 2)]);
        let mut band = create_band_strip(grid, RowStrip { y0: 0, y1: 4 });
        rasterize_band_strip(&line, grid, RowStrip { y0: 0, y1: 4 }, 1.0, &mut band);
        assert_eq!(band.distance[0], 0.0);
        assert_eq!(band.side[0], 0);
        assert!(band.distance[9].is_infinite());
        // Below the line as drawn (y south) is the right of travel.
        assert_eq!(band.side[10], 1);
        assert_eq!(band.side[2], -1);
        clear_band_strip(&mut band);
        assert!(band.distance.iter().all(|d| d.is_infinite()));
        let mut disc = 0;
        for_each_disc_pixel(GeoPoint { x: 0.5, y: 0.5 }, 0.1, grid, RowStrip { y0: 0, y1: 10 }, |_, _, _| disc += 1);
        assert_eq!(disc, 4);
        assert_eq!(analysis_grid(RasterGrid { width: 1024, height: 513 }, 512.0), RasterGrid { width: 512, height: 257 });
    }

    #[test]
    fn lookups_and_surface_follow_the_model() {
        let frame = GeographyFrame { width: 100, height: 100 };
        let mut geography = ResolvedGeography::empty(frame);
        geography.lands.push(ResolvedLand {
            id: "isle".into(),
            kind: LandTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area: square(0.1, 0.1, 0.9, 0.9),
            land_kind: Some(LandKind::Island),
            region_id: None,
            region_source: None,
            biome: None,
            fertility: None,
            elevation_base: 0.2,
            coast_detail: 0.5,
        });
        geography.lakes.push(ResolvedLake {
            id: "mere".into(),
            kind: LakeTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area: ResolvedArea::disc(GeoPoint { x: 0.5, y: 0.5 }, 0.05, frame),
            shape: LakeShape::Disc,
            depth_class: "shallow".into(),
            outflow_id: None,
            gameplay: LakeGameplay::Lake,
            land_id: Some("isle".into()),
        });
        assert!(geography.get_land("isle").is_some());
        assert!(geography.get_lake("isle").is_none());
        assert_eq!(geography.kind_of("mere"), Some(GeographyFeatureKind::Lake));
        assert_eq!(geography.feature_count(), 2);
        assert_eq!(geography.surface_at(0.5, 0.5), ResolvedSurface::Lake { id: "mere".into() });
        assert!(geography.is_land_at(0.2, 0.2));
        assert_eq!(geography.surface_at(0.95, 0.95), ResolvedSurface::OpenWater);
        assert_eq!(geography.land_id_at(0.3, 0.3), Some("isle"));
        assert!((area_boundary_distance(&geography.lands[0].area, 0.5, 0.2, 1.0) - 0.1).abs() < 1e-12);

        // Round trip through the TS JSON shape.
        let json = serde_json::to_value(&geography).unwrap();
        assert_eq!(json["lands"][0]["kind"], "land");
        assert_eq!(json["lands"][0]["landKind"], "island");
        assert_eq!(json["lands"][0]["area"]["areaFraction"], json["lands"][0]["area"]["areaFraction"]);
        assert_eq!(json["lakes"][0]["depthClass"], "shallow");
        assert_eq!(json["climate"]["windFrom"], 270.0);
        let back: ResolvedGeography = serde_json::from_value(json).unwrap();
        assert_eq!(back, geography);
    }

    #[test]
    fn ts_json_dump_reads_with_every_kind_and_tagged_ends() {
        let text = r#"{
            "frame": {"width": 64, "height": 32}, "hash": "h",
            "seas": [], "lands": [], "regions": [], "ranges": [], "passes": [], "volcanoes": [],
            "plateaus": [], "lakes": [], "biomes": [], "straits": [{"id": "s", "kind": "strait", "tags": [], "between": [{"type": "land", "id": "a"},
              {"type": "point", "x": 0.5, "y": 0.5}], "ends": "declared", "rule": "open", "width": 0.01}], "sites": [],
            "roads": [], "places": [],
            "rivers": [{"id": "r", "kind": "river", "tags": [], "source": {"type": "point", "x": 0.1, "y": 0.2},
              "mouth": {"type": "sea", "id": "ocean"}, "via": [{"x": 0.3, "y": 0.3}], "size": 2, "delta": false,
              "tributaryIds": [], "anchorLength": 0.4}],
            "climate": {"windFrom": 90, "temperature": {"warm": 20, "cold": -5}, "warmBandY": 0.4,
              "rainScale": 1, "seasonality": 0.5, "declared": true},
            "pointCount": 3
        }"#;
        let geography: ResolvedGeography = serde_json::from_str(text).unwrap();
        assert_eq!(geography.rivers[0].source, ResolvedRiverEnd::Point { x: 0.1, y: 0.2 });
        assert_eq!(geography.rivers[0].mouth, ResolvedRiverEnd::Sea { id: "ocean".into() });
        assert!(geography.climate.declared);
        assert!(geography.get_river("r").is_some());
        let wrong = text.replace(r#""kind": "river""#, r#""kind": "lake""#);
        assert!(serde_json::from_str::<ResolvedGeography>(&wrong).is_err());
    }
}
