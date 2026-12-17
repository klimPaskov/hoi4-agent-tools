//! Ported from `src/hoi4_agent_tools/map/relief/macro-relief.ts`.
//!
//! The shared types and constants at the top were written by T4 before the port so the hydrology,
//! river and terrain ports build against one contract; the synthesis follows below them.
//!
//! Macro relief of the geography model (ADR 0056): the smooth part of the height field on a grid
//! of half the map size. Fractal base relief, plateaus with cliff or ramp edges, mountain ranges as
//! ridge, massif, escarpment and wall profiles with asymmetry, passes, spurs and snow lines, and
//! volcanoes with craters. Full-resolution detail, the coast ramp and the river carving are applied
//! later, in strips.

// The clamps mirror the TS comparisons one for one (`f64::clamp` panics when bounds cross).
#![allow(clippy::manual_clamp)]

use super::checks::{RangePassView, RangeTableView};
use super::full_resolution::MacroReliefView;
use super::geography::{
    PlateauEdge, RangeBarrier, RangeProfile, RasterGrid, ResolvedArea, ResolvedGeography, ResolvedPlateau, ResolvedRange, ResolvedVolcano, RowStrip,
    clear_band_strip, create_band_strip, fill_area_strip, for_each_polyline_pixel, rasterize_band_strip, row_strips, sample_along, scan_area_strip, typed_fill,
};
use super::grid::{LAKE, LAND, bilinear, chamfer_distance};
use super::math::{Rng, clamp, clamp01, fractal2, js_round, noise2, pow15, pow125, ridged2, seed_from_string, smoothstep, to_uint8};

/// `ReliefScaleName`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReliefScaleName {
    Vanilla,
    Low,
    Dramatic,
}

/// `ReliefSettings`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReliefSettings {
    pub scale: ReliefScaleName,
    /// 0 to 1: full-resolution roughness.
    pub detail: f64,
}

pub const DEFAULT_RELIEF: ReliefSettings = ReliefSettings { scale: ReliefScaleName::Vanilla, detail: 0.5 };

/// Height multipliers applied to everything above the lowland (`RELIEF_SCALE_FACTOR`).
pub fn relief_scale_factor(scale: ReliefScaleName) -> f64 {
    match scale {
        ReliefScaleName::Low => 0.75,
        ReliefScaleName::Vanilla => 1.0,
        ReliefScaleName::Dramatic => 1.15,
    }
}

/// Lowest height of land: the coast stands at this value (ADR 0053).
pub const LAND_FLOOR: f64 = 96.0;
/// Height a peak of `0` would have; a peak of `1` stands `PEAK_SPAN` above it.
pub const PEAK_BASE: f64 = 100.0;
pub const PEAK_SPAN: f64 = 148.0;
/// The highest value a heightmap pixel may hold in practice (255 is reserved).
pub const HEIGHT_CEILING: f64 = 252.0;

/// Map height of a crest or cone given by a 0..1 peak.
pub fn peak_height(peak: f64, scale: f64) -> f64 {
    HEIGHT_CEILING.min(PEAK_BASE + PEAK_SPAN * peak * scale)
}

/// Map height of a plateau given by a 0..1 relief; 0 is the land floor, a chasm bottom.
pub fn plateau_height(height: f64, scale: f64) -> f64 {
    HEIGHT_CEILING.min(LAND_FLOOR + PEAK_SPAN * height * scale)
}

/// One pass saddle of a [`RangeTable`]: centre arc fraction and half-length along the path in map widths.
#[derive(Debug, Clone, PartialEq)]
pub struct RangePass {
    pub id: String,
    pub at: f64,
    pub half_length: f64,
    pub depth: f64,
}

/// One range as it was synthesised: the tables the checks and later stages read (`RangeTable`).
#[derive(Debug, Clone, PartialEq)]
pub struct RangeTable {
    pub id: String,
    /// Number of entries in every table; entry `k` is at arc fraction `k / (count - 1)`.
    pub count: usize,
    /// Length of the path in map widths.
    pub length: f64,
    /// Requested crest height (map values) along the path.
    pub crest: Vec<f32>,
    /// Half-width of the footprint along the path, a fraction of the map width.
    pub half_width: Vec<f32>,
    /// Mean base height under the path before the range was added.
    pub base: Vec<f32>,
    /// 1 on the open range, falling to `1 - depth` inside a pass saddle.
    pub envelope: Vec<f32>,
    pub passes: Vec<RangePass>,
}

/// Per-cell pass caps of `MacroRelief.pass_cap` (`PassCaps`).
#[derive(Debug, Clone, PartialEq)]
pub struct PassCaps {
    pub level: Vec<f32>,
    pub weight: Vec<f32>,
}

/// `MacroRelief`.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroRelief {
    /// Macro grid size: half the map.
    pub width: usize,
    pub height: usize,
    /// 0 sea, 1 land, 2 lake, majority of the four map pixels of a cell.
    pub kind: Vec<u8>,
    /// Base land height before any feature.
    pub base: Vec<f32>,
    /// Final macro height of land cells (map values); 0 on water.
    pub heights: Vec<f32>,
    /// 0 to 1: how much a cell belongs to a mountain, volcano or plateau edge.
    pub footprint: Vec<f32>,
    /// Permanent-snow height (map values) of a cell; 255 where no range sets one.
    pub snow_line: Vec<u8>,
    /// 1 on the crest lines of the ranges.
    pub crest: Vec<u8>,
    /// 1 where an impassable range stands, 2 for a fort line; pass gaps are clear.
    pub barrier: Vec<u8>,
    /// The saddles carved for declared passes; `None` when the model declares no pass. The level
    /// is `f32::INFINITY` outside every pass corridor.
    pub pass_cap: Option<PassCaps>,
    /// 1 on the land cells of a plateau with a cliff edge, where the coast may rise as a cliff;
    /// every other coast eases down to the shore (issue 264). `None` when no plateau has one.
    pub coast_cliff: Option<Vec<u8>>,
    pub ranges: Vec<RangeTable>,
    pub scale: f64,
}

/// Lower `height` toward a pass cap: unchanged outside a corridor or where it is already lower.
pub fn capped_at_pass(caps: Option<&PassCaps>, cell: usize, height: f64) -> f64 {
    let Some(caps) = caps else { return height };
    let level = f64::from(caps.level[cell]);
    if level < height { height + (level - height) * f64::from(caps.weight[cell]) } else { height }
}

impl RangeTable {
    /// The fields the relief checks read, borrowed.
    pub fn view(&self) -> RangeTableView<'_> {
        RangeTableView {
            id: &self.id,
            count: self.count,
            length: self.length,
            crest: &self.crest,
            base: &self.base,
            passes: self.passes.iter().map(|pass| RangePassView { id: &pass.id, at: pass.at, half_length: pass.half_length, depth: pass.depth }).collect(),
        }
    }
}

impl MacroRelief {
    /// The fields the full-resolution stage reads, borrowed.
    pub fn view(&self) -> MacroReliefView<'_> {
        MacroReliefView {
            width: self.width,
            height: self.height,
            kind: &self.kind,
            heights: &self.heights,
            footprint: &self.footprint,
            coast_cliff: self.coast_cliff.as_deref(),
        }
    }
}

// =============================================================================================
// Synthesis
//
// Heights are map values (0 to 255, the heightmap's own scale). Only `+ - * /`, `sqrt` and `floor`
// are used, so a seed gives the same terrain on every platform.

/// The input of [`synthesize_macro_relief`]. The TS `signal` field is dropped: the engine has its
/// own cancellation.
#[derive(Debug, Clone, Copy)]
pub struct MacroReliefInput<'a> {
    pub geography: &'a ResolvedGeography,
    /// Full map size. Both are even (map sizes are multiples of 256): the macro grid is exactly
    /// half the map.
    pub width: usize,
    pub height: usize,
    pub seed: f64,
    /// Full-resolution kind (0 sea, 1 land, 2 lake).
    pub kind: &'a [u8],
    pub relief: ReliefSettings,
}

/// `Math.max(a, b)`: NaN wins, and `+0` is above `-0`.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a == 0.0 && a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}

/// `Math.min(a, b)`: NaN wins, and `-0` is below `+0`.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a == 0.0 && a.is_sign_positive() { b } else { a }
    } else if a < b {
        a
    } else {
        b
    }
}

/// Kind of each macro cell: the majority of its four pixels, with lake before land before sea.
fn downsample_kind(kind: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mw = width / 2;
    let mh = height / 2;
    let mut out = vec![0u8; mw * mh];
    for y in 0..mh {
        for x in 0..mw {
            let mut lakes = 0;
            let mut lands = 0;
            for pixel in
                [kind[2 * y * width + 2 * x], kind[2 * y * width + 2 * x + 1], kind[(2 * y + 1) * width + 2 * x], kind[(2 * y + 1) * width + 2 * x + 1]]
            {
                if pixel == LAKE {
                    lakes += 1;
                } else if pixel == LAND {
                    lands += 1;
                }
            }
            out[y * mw + x] = if lakes >= 2 {
                LAKE
            } else if lands >= 2 || lakes + lands >= 2 {
                LAND
            } else {
                0
            };
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Base relief

fn land_elevation_field(geography: &ResolvedGeography, mw: usize, mh: usize, fallback: f64) -> Vec<f32> {
    let mut field = vec![fallback as f32; mw * mh];
    for land in &geography.lands {
        fill_area_strip(&land.area, RasterGrid { width: mw, height: mh }, RowStrip { y0: 0, y1: mh }, &mut field, land.elevation_base as f32);
    }
    field
}

fn base_relief(kind: &[u8], elevation: &[f32], mw: usize, mh: usize, seed: f64) -> Vec<f32> {
    let water: Vec<u8> = kind.iter().map(|&k| if k == LAND { 0 } else { 1 }).collect();
    let distance = chamfer_distance(&water, mw, mh, 4096.0);
    let mwf = mw as f64;
    let mut base = vec![0f32; mw * mh];
    for y in 0..mh {
        for x in 0..mw {
            let index = y * mw + x;
            if kind[index] != LAND {
                continue;
            }
            let (xf, yf) = (x as f64, y as f64);
            let eb = f64::from(elevation[index]);
            let inland = smoothstep(f64::from(distance[index]) / (0.06 * mwf));
            let rolling = (fractal2(seed + 11.0, xf, yf, 0.16 * mwf, 5) - 0.5) * 2.0;
            let hills = clamp((fractal2(seed + 23.0, xf, yf, 0.07 * mwf, 4) - 0.55) * 3.2, 0.0, 1.0);
            // Texture at the scale of valleys and ridges: it gives water something to follow.
            let texture = (fractal2(seed + 37.0, xf, yf, 0.025 * mwf, 5) - 0.5) * 2.0;
            base[index] = js_max(
                LAND_FLOOR + 1.0,
                99.0 + 38.0 * eb
                    + 5.0 * inland
                    + rolling * (5.0 + 14.0 * eb)
                    + hills * (10.0 + 30.0 * eb)
                    + texture * (4.0 + 8.0 * eb + 6.0 * hills)
                    + (ridged2(seed + 53.0, xf, yf, 0.045 * mwf, 4) - 0.45) * 2.0 * (2.5 + 6.0 * eb),
            ) as f32;
        }
    }
    base
}

// ---------------------------------------------------------------------------------------------
// Plateaus

#[allow(clippy::too_many_arguments)] // Mirrors the TS signature.
fn apply_plateau(
    plateau: &ResolvedPlateau,
    heights: &mut [f32],
    kind: &[u8],
    mw: usize,
    mh: usize,
    scale: f64,
    seed: f64,
    footprint: &mut [f32],
    mut coast_cliff: Option<&mut [u8]>,
) {
    let area: &ResolvedArea = &plateau.area;
    let (mwf, mhf) = (mw as f64, mh as f64);
    let x0 = js_max(0.0, (area.bounds.x0 * mwf).floor() - 2.0);
    let y0 = js_max(0.0, (area.bounds.y0 * mhf).floor() - 2.0);
    let x1 = js_min(mwf, (area.bounds.x1 * mwf).ceil() + 2.0);
    let y1 = js_min(mhf, (area.bounds.y1 * mhf).ceil() + 2.0);
    let w = x1 - x0;
    let h = y1 - y0;
    // `!(w > 0)` also leaves on NaN, where the TS typed-array allocation would have thrown.
    if !(w > 0.0 && h > 0.0) {
        return;
    }
    let (x0, y0, x1, y1, w, h) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize, w as usize, h as usize);
    let mut inside = vec![0u8; w * h];
    scan_area_strip(area, RasterGrid { width: mw, height: mh }, RowStrip { y0, y1 }, |y, xa, xb| {
        // `fill` takes relative indices (a negative end counts from the end), as the TS typed array does.
        let row = ((y - y0) * w) as i64 - x0 as i64;
        typed_fill(&mut inside, 1, row + xa.max(x0) as i64, row + xb.min(x1) as i64);
    });
    let mut outside = vec![0u8; w * h];
    let mut cells = 0usize;
    for index in 0..inside.len() {
        outside[index] = if inside[index] == 0 { 1 } else { 0 };
        cells += usize::from(inside[index]);
    }
    if cells == 0 {
        return;
    }
    let depth = chamfer_distance(&outside, w, h, 4096.0);
    let edge_cells = if plateau.edge == PlateauEdge::Cliff { 2.0 } else { clamp(0.3 * (cells as f64).sqrt(), 6.0, 60.0) };
    let top = plateau_height(plateau.height, scale);
    let plateau_seed = seed_from_string(seed, &plateau.id);
    for y in 0..h {
        for x in 0..w {
            let local = y * w + x;
            if inside[local] == 0 {
                continue;
            }
            let index = (y + y0) * mw + x + x0;
            if kind[index] != LAND {
                continue;
            }
            let (gx, gy) = ((x + x0) as f64, (y + y0) as f64);
            let d = f64::from(depth[local]);
            let (weight, roll) = if plateau.edge == PlateauEdge::Cliff {
                (smoothstep((d - 0.5) / edge_cells), 0.0)
            } else {
                // The scarp's foot wanders in and out of the drawn outline, cutting re-entrants and
                // leaving spurs, its width varies along the rim, and its shape varies from a steep
                // smooth step to a concave foot slope, so no rim runs ruler-straight (issue 263). The
                // top rolls gently instead of standing level. Only + - * /, so it gives the same bits
                // as the TS.
                let warp = (fractal2(plateau_seed + 53.0, gx, gy, 0.02 * mwf, 3) - 0.5) * 2.0;
                let reach = js_max(0.0, d - 0.5 - js_max(0.0, warp) * edge_cells * 1.4);
                let width = edge_cells * (0.4 + 1.2 * fractal2(plateau_seed + 17.0, gx, gy, 0.025 * mwf, 3));
                let t = clamp(reach / width, 0.0, 1.0);
                let shape = fractal2(plateau_seed + 29.0, gx, gy, 0.03 * mwf, 2);
                let roll = (fractal2(plateau_seed + 41.0, gx, gy, 0.02 * mwf, 2) - 0.5) * 16.0 * smoothstep((d - 0.5) / (2.0 * edge_cells));
                (t * t + (smoothstep(t) - t * t) * shape, roll)
            };
            let target = top + (fractal2(plateau_seed, gx, gy, 0.03 * mwf, 3) - 0.5) * 3.0 + roll;
            let current = f64::from(heights[index]);
            heights[index] = (current + (js_max(LAND_FLOOR, target) - current) * weight) as f32;
            footprint[index] = js_max(f64::from(footprint[index]), 3.2 * weight * (1.0 - weight)) as f32;
            if let Some(cliff) = coast_cliff.as_deref_mut() {
                cliff[index] = 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Ranges

const SPUR_ANGLES: [[f64; 2]; 5] = [[0.6427876, 0.7660444], [0.5735764, 0.819152], [0.5, 0.8660254], [0.4226183, 0.9063078], [0.3420201, 0.9396926]];

/// Pass window half-length in map widths: a saddle is wider than the gap through it.
fn pass_half_length(width: f64) -> f64 {
    js_max(width * 2.2, 0.004)
}

fn build_range_table(range: &ResolvedRange, geography: &ResolvedGeography, base: &[f32], mw: usize, mh: usize, scale: f64) -> RangeTable {
    let path = &range.path;
    let frame = RasterGrid::from(geography.frame);
    let (mwf, mhf) = (mw as f64, mh as f64);
    let count = clamp((path.length * mwf * 0.5).ceil(), 32.0, 4096.0) as usize;
    let last = (count - 1) as f64;
    let mut crest = vec![0f32; count];
    let mut half_width = vec![0f32; count];
    let mut base_along = vec![0f32; count];
    let mut envelope = vec![1f32; count];
    let mut raw = vec![0f32; count];
    for k in 0..count {
        let sample = sample_along(path, frame, k as f64 / last);
        crest[k] = peak_height(sample.peak, scale) as f32;
        half_width[k] = sample.half_width as f32;
        raw[k] = bilinear(base, mw, mh, sample.x * mwf - 0.5, sample.y * mhf - 0.5) as f32;
    }
    // Smooth the base under the crest so lumps in the base noise do not ripple the crest line.
    let reach = js_max(2.0, js_round(count as f64 / 24.0)) as usize;
    for (k, smoothed) in base_along.iter_mut().enumerate() {
        let mut sum = 0.0;
        let mut n = 0.0;
        for value in &raw[k.saturating_sub(reach)..=(count - 1).min(k + reach)] {
            sum += f64::from(*value);
            n += 1.0;
        }
        *smoothed = (sum / n) as f32;
    }
    let mut passes = Vec::new();
    for id in &range.pass_ids {
        let Some(pass) = geography.get_pass(id) else { continue };
        let half_length = pass_half_length(pass.width);
        passes.push(RangePass { id: id.clone(), at: pass.at, half_length, depth: pass.depth });
        for (k, entry) in envelope.iter_mut().enumerate() {
            let distance = (k as f64 / last - pass.at) * path.length;
            let s = (distance * distance) / (half_length * half_length);
            if s >= 1.0 {
                continue;
            }
            let bump = (1.0 - s) * (1.0 - s);
            *entry = (f64::from(*entry) * (1.0 - pass.depth * bump)) as f32;
        }
    }
    RangeTable { id: range.id.clone(), count, length: path.length, crest, half_width, base: base_along, envelope, passes }
}

/// Cross profile of a range at normalised distance `u` (0 on the crest, 1 at the foot).
fn range_profile(profile: RangeProfile, u: f64, steep: bool) -> f64 {
    if u >= 1.0 {
        return 0.0;
    }
    match profile {
        // A sharp crest over a wide apron of foothills.
        RangeProfile::Ridge => 0.65 * pow125(1.0 - u) + 0.35 * pow125(1.0 - pow15(u)),
        RangeProfile::Massif => pow125(1.0 - u * u * u),
        RangeProfile::Wall => {
            let u2 = u * u;
            1.0 - u2 * u2 * u2
        }
        RangeProfile::Escarpment => {
            if steep {
                let u2 = u * u;
                return 1.0 - u2 * u2;
            }
            pow125(1.0 - pow125(u))
        }
    }
}

fn table(values: &[f32], count: usize, t: f64) -> f64 {
    let position = clamp(t, 0.0, 1.0) * (count - 1) as f64;
    let k0 = position.floor();
    let k = k0 as usize;
    let k1 = if k + 1 < count { k + 1 } else { k };
    let (a, b) = (f64::from(values[k]), f64::from(values[k1]));
    a + (b - a) * (position - k0)
}

struct RangeTargets {
    delta: Vec<f32>,
    footprint: Vec<f32>,
    snow: Vec<u8>,
    crest: Vec<u8>,
    barrier: Vec<u8>,
}

/// A window of the macro grid holding one range's own height above the base, before it is merged.
struct LocalRaster {
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    delta: Vec<f32>,
    /// 1 where the range counts as a barrier (its body outside the pass gaps).
    flag: Vec<u8>,
}

/// The share of the half-width by which the crest line may wander off the drawn path. Checks that
/// look for a crest search this far either side of the path.
pub const CREST_WANDER_SHARE: f64 = 0.35;

#[allow(clippy::too_many_arguments)] // Mirrors the TS signature.
fn apply_range(
    range: &ResolvedRange,
    table_of: &RangeTable,
    geography: &ResolvedGeography,
    kind: &[u8],
    mw: usize,
    mh: usize,
    scale: f64,
    seed: f64,
    targets: &mut RangeTargets,
) {
    let path = &range.path;
    let grid = RasterGrid { width: mw, height: mh };
    let (mwf, mhf) = (mw as f64, mh as f64);
    let mut widest = 0.0;
    for &half in &path.half_width {
        widest = js_max(widest, half);
    }
    let widest_cells = widest * mwf;
    let reach = widest_cells * 2.9;
    let snow_height = match range.snowline {
        None => 255.0,
        Some(snowline) => js_min(254.0, js_round(peak_height(snowline, scale))),
    };
    let range_seed = seed_from_string(seed, &format!("range:{}", range.id));
    let asym = range.asymmetry;
    let steep_side = if asym >= 0.0 { 1.0 } else { -1.0 };
    let margin = (reach + widest_cells * CREST_WANDER_SHARE + 3.0).ceil();
    let x0 = js_max(0.0, (path.bounds.x0 * mwf - margin).floor());
    let y0 = js_max(0.0, (path.bounds.y0 * mhf - margin).floor());
    let x1 = js_min(mwf, (path.bounds.x1 * mwf + margin).ceil());
    let y1 = js_min(mhf, (path.bounds.y1 * mhf + margin).ceil());
    // `!(x1 > x0)` also leaves on NaN, where the TS typed-array allocation would have thrown.
    if !(x1 > x0 && y1 > y0) {
        return;
    }
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let cells = (x1 - x0) * (y1 - y0);
    let mut local = LocalRaster { x0, y0, width: x1 - x0, height: y1 - y0, delta: vec![0.0; cells], flag: vec![0; cells] };
    let strip_height = 64;
    let mut band = create_band_strip(grid, RowStrip { y0: 0, y1: strip_height });
    for strip in row_strips(grid, strip_height) {
        if strip.y1 <= y0 || strip.y0 >= y1 {
            continue;
        }
        // The TS spreads the band with this strip: the same buffers, the new rows.
        band.strip = strip;
        clear_band_strip(&mut band);
        rasterize_band_strip(path, grid, strip, reach, &mut band);
        for y in strip.y0.max(y0)..strip.y1.min(y1) {
            for x in x0..x1 {
                let cell = (y - strip.y0) * mw + x;
                let d = f64::from(band.distance[cell]);
                if d == f64::INFINITY {
                    continue;
                }
                let (xf, yf) = (x as f64, y as f64);
                let t = f64::from(band.t[cell]);
                let half_cells = table(&table_of.half_width, table_of.count, t) * mwf;
                let side = f64::from(band.side[cell]);
                let mut hw = half_cells;
                let mut steep = false;
                if range.profile == RangeProfile::Escarpment {
                    steep = side == 0.0 || side == steep_side;
                    hw = if steep { half_cells * 0.45 } else { half_cells * 1.1 };
                } else if asym != 0.0 {
                    hw = half_cells * clamp(1.0 + 0.6 * asym * side, 0.25, 2.0);
                }
                // The footprint wanders in width along the range and the crest keeps its height;
                // walls stay straight.
                let wander = if range.profile == RangeProfile::Wall { 0.0 } else { (fractal2(range_seed, xf, yf, js_max(8.0, hw * 2.2), 3) - 0.5) * 1.5 };
                let u = (d * (1.0 + clamp(wander, -0.4, 0.4))) / hw;
                if u >= 1.0 {
                    continue;
                }
                let f = range_profile(range.profile, u, steep);
                if f <= 0.0 {
                    continue;
                }
                let envelope = table(&table_of.envelope, table_of.count, t);
                let crest = table(&table_of.crest, table_of.count, t);
                let base_under = table(&table_of.base, table_of.count, t);
                // Peaks and cols along the crest: the crest stays within 7% of the requested height.
                let lump = clamp((fractal2(range_seed + 5.0, xf, yf, js_max(8.0, hw * 1.6), 3) - 0.3) * 2.5, 0.0, 1.0);
                let amplitude = js_max(0.0, crest - base_under) * (0.93 + 0.07 * lump);
                let delta = amplitude * f * envelope;
                let at = (y - y0) * local.width + (x - x0);
                if delta > f64::from(local.delta[at]) {
                    local.delta[at] = delta as f32;
                }
                if range.barrier != RangeBarrier::None && f * envelope >= 0.5 {
                    local.flag[at] = 1;
                }
            }
        }
    }
    // Spurs: short side ridges off the crest, into the same local window.
    if range.spurs > 0.0 && range.profile != RangeProfile::Wall {
        add_spurs(range, table_of, geography, &mut local, mw, mh, seed);
    }
    let barrier = match range.barrier {
        RangeBarrier::Impassable => 1,
        RangeBarrier::FortLine => 2,
        RangeBarrier::None => 0,
    };
    let amplitude = if range.profile == RangeProfile::Wall { 0.08 } else { CREST_WANDER_SHARE * 0.85 * widest_cells };
    merge_warped(&local, targets, kind, mw, MergeOptions { seed: range_seed, snow_height, barrier }, amplitude, widest_cells);
    for_each_polyline_pixel(path, grid, RowStrip { y0: 0, y1: mh }, |x, y, _| {
        targets.crest[y * mw + x] = 1;
    });
}

struct MergeOptions {
    seed: f64,
    snow_height: f64,
    barrier: u8,
}

/// Merge a range window into the targets, displacing it by a smooth noise so the crest meanders.
/// The TS also passes `mh`, which it never reads.
fn merge_warped(local: &LocalRaster, targets: &mut RangeTargets, kind: &[u8], mw: usize, options: MergeOptions, amplitude: f64, widest_cells: f64) {
    let MergeOptions { seed: range_seed, snow_height, barrier } = options;
    let wavelength = js_max(10.0, widest_cells * 3.0);
    let (lw, lh) = (local.width as f64, local.height as f64);
    for y in local.y0..local.y0 + local.height {
        for x in local.x0..local.x0 + local.width {
            let index = y * mw + x;
            if kind[index] != LAND {
                continue;
            }
            let (xf, yf) = (x as f64, y as f64);
            let mut sx = xf;
            let mut sy = yf;
            if amplitude > 0.0 {
                sx = xf + clamp((fractal2(range_seed + 31.0, xf, yf, wavelength, 3) - 0.5) * 2.4, -1.0, 1.0) * amplitude;
                sy = yf + clamp((fractal2(range_seed + 37.0, xf, yf, wavelength, 3) - 0.5) * 2.4, -1.0, 1.0) * amplitude;
            }
            let lx = sx - local.x0 as f64;
            let ly = sy - local.y0 as f64;
            if lx < 0.0 || ly < 0.0 || lx > lw - 1.0 || ly > lh - 1.0 {
                continue;
            }
            // A NaN offset passes the bounds test in TS and then samples NaN, which changes
            // nothing; the Rust sampler would clamp it to a real cell instead.
            if lx.is_nan() || ly.is_nan() {
                continue;
            }
            let delta = bilinear(&local.delta, local.width, local.height, lx, ly);
            if barrier > 0 && local.flag[js_round(ly) as usize * local.width + js_round(lx) as usize] == 1 {
                targets.barrier[index] = targets.barrier[index].max(barrier);
            }
            if delta <= 0.01 {
                continue;
            }
            if delta > f64::from(targets.delta[index]) {
                targets.delta[index] = delta as f32;
            }
            let weight = js_min(1.0, delta / 50.0);
            if weight > f64::from(targets.footprint[index]) {
                targets.footprint[index] = weight as f32;
            }
            if snow_height < 255.0 && delta > 4.0 && snow_height < f64::from(targets.snow[index]) {
                targets.snow[index] = to_uint8(snow_height);
            }
        }
    }
}

fn add_spurs(range: &ResolvedRange, table_of: &RangeTable, geography: &ResolvedGeography, local: &mut LocalRaster, mw: usize, mh: usize, seed: f64) {
    let path = &range.path;
    let frame = RasterGrid::from(geography.frame);
    let (mwf, mhf) = (mw as f64, mh as f64);
    let mut rng = Rng::new(seed_from_string(seed, &format!("spur:{}", range.id)));
    let length_cells = path.length * mwf;
    let mut along = 0.0;
    while along < length_cells {
        let t = along / length_cells;
        let sample = sample_along(path, frame, t);
        let hw = sample.half_width * mwf;
        along += js_max(2.0, (0.6 + 0.4 * rng.next()) * hw);
        if rng.next() > js_min(1.0, range.spurs * 1.6) {
            continue;
        }
        let envelope = table(&table_of.envelope, table_of.count, t);
        if envelope < 0.5 {
            continue;
        }
        let sign = if rng.next() < 0.5 { 1.0 } else { -1.0 };
        let angle = SPUR_ANGLES[((rng.next() * SPUR_ANGLES.len() as f64).floor() as usize) % SPUR_ANGLES.len()];
        let tx = sample.tangent_x;
        let ty = sample.tangent_y;
        let dx = tx * angle[0] - ty * angle[1] * sign;
        let dy = tx * angle[1] * sign + ty * angle[0];
        let length = (0.5 + 0.3 * rng.next()) * hw;
        let px = sample.x * mwf;
        let py = sample.y * mhf;
        let ex = px + dx * length;
        let ey = py + dy * length;
        let spur_half = js_max(1.5, 0.2 * hw);
        let crest = table(&table_of.crest, table_of.count, t);
        let amplitude = js_max(0.0, crest - table(&table_of.base, table_of.count, t));
        let height = 0.55 * amplitude * envelope;
        let min_x = js_max(local.x0 as f64, (js_min(px, ex) - spur_half - 1.0).floor());
        let max_x = js_min((local.x0 + local.width) as f64 - 1.0, (js_max(px, ex) + spur_half + 1.0).ceil());
        let min_y = js_max(local.y0 as f64, (js_min(py, ey) - spur_half - 1.0).floor());
        let max_y = js_min((local.y0 + local.height) as f64 - 1.0, (js_max(py, ey) + spur_half + 1.0).ceil());
        // A NaN bound runs no loop in TS; `!(min <= max)` skips it here.
        if !(min_x <= max_x && min_y <= max_y) {
            continue;
        }
        let sx = ex - px;
        let sy = ey - py;
        let length_squared = sx * sx + sy * sy;
        for y in min_y as usize..=max_y as usize {
            for x in min_x as usize..=max_x as usize {
                let qx = x as f64 + 0.5 - px;
                let qy = y as f64 + 0.5 - py;
                let a = if length_squared == 0.0 { 0.0 } else { clamp01((qx * sx + qy * sy) / length_squared) };
                let ox = qx - a * sx;
                let oy = qy - a * sy;
                let u = (ox * ox + oy * oy).sqrt() / spur_half;
                if u >= 1.0 {
                    continue;
                }
                let delta = height * pow125(1.0 - pow15(u)) * (1.0 - 0.65 * a);
                let at = (y - local.y0) * local.width + (x - local.x0);
                if delta > f64::from(local.delta[at]) {
                    local.delta[at] = delta as f32;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Volcanoes

#[allow(clippy::too_many_arguments)] // Mirrors the TS signature.
fn apply_volcano(volcano: &ResolvedVolcano, base: &[f32], kind: &[u8], mw: usize, mh: usize, scale: f64, seed: f64, targets: &mut RangeTargets) {
    let (mwf, mhf) = (mw as f64, mh as f64);
    let radius = volcano.radius * mwf;
    let crater = js_min(volcano.crater * mwf, radius * 0.9);
    let cx = volcano.at.x * mwf;
    let cy = volcano.at.y * mhf;
    let level = bilinear(base, mw, mh, cx - 0.5, cy - 0.5);
    let amplitude = js_max(0.0, peak_height(volcano.peak, scale) - level);
    let depth = js_max(8.0, 0.22 * amplitude);
    let volcano_seed = seed_from_string(seed, &format!("volcano:{}", volcano.id));
    let reach = radius * 1.25;
    let min_x = js_max(0.0, (cx - reach - 1.0).floor());
    let max_x = js_min(mwf - 1.0, (cx + reach).ceil());
    let min_y = js_max(0.0, (cy - reach - 1.0).floor());
    let max_y = js_min(mhf - 1.0, (cy + reach).ceil());
    // A NaN bound runs no loop in TS; `!(min <= max)` skips it here.
    if !(min_x <= max_x && min_y <= max_y) {
        return;
    }
    for y in min_y as usize..=max_y as usize {
        for x in min_x as usize..=max_x as usize {
            let index = y * mw + x;
            if kind[index] != LAND {
                continue;
            }
            let dx = x as f64 + 0.5 - cx;
            let dy = y as f64 + 0.5 - cy;
            let r = (dx * dx + dy * dy).sqrt();
            let delta = if r <= crater {
                let s = r / crater;
                amplitude - depth * (1.0 - s * s)
            } else {
                // Direction on the unit circle keeps the noise continuous all the way round.
                let ux = dx / r;
                let uy = dy / r;
                let outer = radius * (0.88 + 0.24 * noise2(volcano_seed, ux * 3.0 + 11.0, uy * 3.0 + 11.0));
                if r >= outer {
                    continue;
                }
                let s = (r - crater) / (outer - crater);
                let w = 1.0 - s.sqrt();
                let cone = w * w.sqrt().sqrt();
                let n = noise2(volcano_seed + 7.0, ux * 4.0 + 23.0, uy * 4.0 + 23.0) * 2.0 - 1.0;
                let gully = (1.0 - if n < 0.0 { -n } else { n }) * smoothstep(s * 3.0);
                amplitude * cone * (1.0 - 0.28 * gully * gully)
            };
            if delta > f64::from(targets.delta[index]) {
                targets.delta[index] = delta as f32;
            }
            let weight = js_min(1.0, delta / 50.0);
            if weight > f64::from(targets.footprint[index]) {
                targets.footprint[index] = weight as f32;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------

/// The line of a range in cell units, one point per table entry, with its footprint.
struct RangeLine {
    x: Vec<f64>,
    y: Vec<f64>,
    reach: f64,
}

/// A declared pass is authoritative over the other relief (ADR 0072). The saddle of a range's
/// envelope is lowered by the range alone; a volcano cone, a plateau or a neighbouring range that
/// overlaps the pass adds height back and the gap disappears. After everything is composed, the
/// heights along the pass corridor are capped at the saddle level (base plus crest times the
/// envelope), with a soft edge across the corridor, so the pass is lower than the crest on both
/// sides wherever it lies.
fn carve_pass_saddles(geography: &ResolvedGeography, tables: &[RangeTable], heights: &mut [f32], kind: &[u8], mw: usize, mh: usize) -> Option<PassCaps> {
    let mut caps: Option<PassCaps> = None;
    let frame = RasterGrid::from(geography.frame);
    let (mwf, mhf) = (mw as f64, mh as f64);
    // A JS `Map` keyed by range id: insertion order, and a repeated key keeps its first position.
    let mut lines: Vec<(&str, RangeLine)> = Vec::new();
    for range in &geography.ranges {
        let Some(table) = tables.iter().find(|candidate| candidate.id == range.id) else { continue };
        let mut x = vec![0.0; table.count];
        let mut y = vec![0.0; table.count];
        let mut widest = 0.0;
        for j in 0..table.count {
            let point = sample_along(&range.path, frame, j as f64 / (table.count - 1) as f64);
            x[j] = point.x * mwf;
            y[j] = point.y * mhf;
            widest = js_max(widest, f64::from(table.half_width[j]));
        }
        let line = RangeLine { x, y, reach: js_max(2.0, widest * mwf) };
        match lines.iter_mut().find(|(id, _)| *id == range.id) {
            Some(entry) => entry.1 = line,
            None => lines.push((&range.id, line)),
        }
    }
    for range in &geography.ranges {
        let table = tables.iter().find(|candidate| candidate.id == range.id);
        let own = lines.iter().find(|(id, _)| *id == range.id).map(|(_, line)| line);
        let (Some(table), Some(own)) = (table, own) else { continue };
        let line_x = &own.x;
        let line_y = &own.y;
        let last_entry = (table.count - 1) as f64;
        for entry in &table.passes {
            if entry.depth <= 0.0 {
                continue;
            }
            let k = js_min(last_entry, js_max(0.0, js_round(entry.at * last_entry)));
            let ku = k as usize;
            // Half-width of the corridor in cells: the range's footprint, at least three cells,
            // plus a soft edge of three more.
            let corridor = js_max(2.0, f64::from(table.half_width[ku]) * mwf);
            let edge = 2.0;
            let entries = ((entry.half_length / table.length) * last_entry).ceil();
            let first = js_max(0.0, k - entries);
            let last = js_min(last_entry, k + entries);
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut j = first;
            while j <= last {
                let ju = j as usize;
                min_x = js_min(min_x, line_x[ju]);
                max_x = js_max(max_x, line_x[ju]);
                min_y = js_min(min_y, line_y[ju]);
                max_y = js_max(max_y, line_y[ju]);
                j += 1.0;
            }
            let reach = (corridor + edge).ceil() + 1.0;
            let x0 = js_max(0.0, min_x.floor() - reach);
            let x1 = js_min(mwf - 1.0, max_x.ceil() + reach);
            let y0 = js_max(0.0, min_y.floor() - reach);
            let y1 = js_min(mhf - 1.0, max_y.ceil() + reach);
            // A NaN or empty window runs no loop in TS; `!(x0 <= x1)` skips it here.
            if !(x0 <= x1 && y0 <= y1) {
                continue;
            }
            let base_level = f64::from(table.base[ku]);
            let crest_level = f64::from(table.crest[ku]);
            for y in y0 as usize..=y1 as usize {
                for x in x0 as usize..=x1 as usize {
                    let cell = y * mw + x;
                    if kind[cell] != LAND {
                        continue;
                    }
                    let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
                    // The nearest point of the range line, which must lie inside the pass window.
                    let mut nearest = -1.0;
                    let mut nearest_distance = f64::INFINITY;
                    for j in 0..table.count {
                        let distance = (line_x[j] - cx).hypot(line_y[j] - cy);
                        if distance < nearest_distance {
                            nearest_distance = distance;
                            nearest = j as f64;
                        }
                    }
                    if nearest < first || nearest > last || nearest_distance > corridor + edge {
                        continue;
                    }
                    // A cell on the body of another range belongs to that range, not to this pass.
                    let on_other = lines
                        .iter()
                        .filter(|(id, _)| *id != range.id)
                        .any(|(_, other)| other.x.iter().zip(&other.y).any(|(&ox, &oy)| (ox - cx).hypot(oy - cy) <= other.reach));
                    if on_other {
                        continue;
                    }
                    let along = ((nearest - k) / last_entry) * table.length;
                    let s = (along * along) / (entry.half_length * entry.half_length);
                    if s >= 1.0 {
                        continue;
                    }
                    let bump = (1.0 - s) * (1.0 - s);
                    let cap = base_level + (crest_level - base_level) * (1.0 - entry.depth * bump);
                    let weight = if nearest_distance <= corridor { 1.0 } else { 1.0 - smoothstep((nearest_distance - corridor) / edge) };
                    let current = f64::from(heights[cell]);
                    if cap < current {
                        heights[cell] = (current + (cap - current) * weight) as f32;
                    }
                    // Kept for the stages that raise the relief afterwards (painted relief), so
                    // they cannot fill the saddle back up to the crest.
                    let caps = caps.get_or_insert_with(|| PassCaps { level: vec![f32::INFINITY; mw * mh], weight: vec![0.0; mw * mh] });
                    if cap < f64::from(caps.level[cell]) {
                        caps.level[cell] = cap as f32;
                    }
                    if weight > f64::from(caps.weight[cell]) {
                        caps.weight[cell] = weight as f32;
                    }
                }
            }
        }
    }
    caps
}

/// Build the macro relief of the model.
pub fn synthesize_macro_relief(input: &MacroReliefInput) -> MacroRelief {
    let MacroReliefInput { geography, width, height, seed, .. } = *input;
    let mw = width / 2;
    let mh = height / 2;
    let scale = relief_scale_factor(input.relief.scale);
    let kind = downsample_kind(input.kind, width, height);
    let elevation = land_elevation_field(geography, mw, mh, 0.15);
    let base = base_relief(&kind, &elevation, mw, mh, seed);
    let mut heights = base.clone();
    let mut footprint = vec![0f32; mw * mh];
    let mut coast_cliff = geography.plateaus.iter().any(|plateau| plateau.edge == PlateauEdge::Cliff).then(|| vec![0u8; mw * mh]);
    // The TS checks its abort signal before each feature; the engine has its own cancellation.
    for plateau in &geography.plateaus {
        let cliff = if plateau.edge == PlateauEdge::Cliff { coast_cliff.as_deref_mut() } else { None };
        apply_plateau(plateau, &mut heights, &kind, mw, mh, scale, seed, &mut footprint, cliff);
    }
    let mut targets =
        RangeTargets { delta: vec![0.0; mw * mh], footprint: vec![0.0; mw * mh], snow: vec![255; mw * mh], crest: vec![0; mw * mh], barrier: vec![0; mw * mh] };
    let mut ranges = Vec::with_capacity(geography.ranges.len());
    for range in &geography.ranges {
        let table_of = build_range_table(range, geography, &heights, mw, mh, scale);
        apply_range(range, &table_of, geography, &kind, mw, mh, scale, seed, &mut targets);
        ranges.push(table_of);
    }
    for volcano in &geography.volcanoes {
        apply_volcano(volcano, &heights, &kind, mw, mh, scale, seed, &mut targets);
    }
    for index in 0..heights.len() {
        if kind[index] != LAND {
            heights[index] = 0.0;
            continue;
        }
        heights[index] = js_min(HEIGHT_CEILING, f64::from(heights[index]) + f64::from(targets.delta[index])) as f32;
        footprint[index] = js_max(f64::from(footprint[index]), f64::from(targets.footprint[index])) as f32;
    }
    let pass_cap = carve_pass_saddles(geography, &ranges, &mut heights, &kind, mw, mh);
    MacroRelief {
        width: mw,
        height: mh,
        kind,
        base,
        heights,
        footprint,
        snow_line: targets.snow,
        crest: targets.crest,
        barrier: targets.barrier,
        pass_cap,
        coast_cliff,
        ranges,
        scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relief::geography::{GeoPoint, GeographyFrame, PassPositionSource, PassTag, PlateauTag, RangeTag, ResolvedPass, ResolvedPolyline, VolcanoTag};

    fn range(id: &str, path: ResolvedPolyline, barrier: RangeBarrier, pass_ids: Vec<String>) -> ResolvedRange {
        ResolvedRange {
            id: id.into(),
            kind: RangeTag,
            name: None,
            tags: Vec::new(),
            note: None,
            path,
            profile: RangeProfile::Ridge,
            asymmetry: 0.3,
            snowline: Some(0.5),
            spurs: 0.5,
            barrier,
            pass_ids,
        }
    }

    fn model(frame: GeographyFrame) -> ResolvedGeography {
        let mut geography = ResolvedGeography::empty(frame);
        let path = ResolvedPolyline::new(vec![0.15, 0.85], vec![0.5, 0.5], vec![0.03; 2], vec![0.9; 2], false, frame);
        geography.ranges.push(range("spine", path, RangeBarrier::Impassable, vec!["gap".into()]));
        geography.passes.push(ResolvedPass {
            id: "gap".into(),
            kind: PassTag,
            name: None,
            tags: Vec::new(),
            note: None,
            range_id: "spine".into(),
            at: 0.5,
            width: 0.02,
            depth: 0.8,
            fort: 0.0,
            position: GeoPoint { x: 0.5, y: 0.5 },
            position_source: PassPositionSource::RangeFraction,
            offset: 0.0,
        });
        geography.volcanoes.push(ResolvedVolcano {
            id: "fire".into(),
            kind: VolcanoTag,
            name: None,
            tags: Vec::new(),
            note: None,
            at: GeoPoint { x: 0.3, y: 0.2 },
            radius: 0.06,
            peak: 0.7,
            crater: 0.015,
            active: true,
            land_id: None,
        });
        geography.plateaus.push(ResolvedPlateau {
            id: "table".into(),
            kind: PlateauTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area: ResolvedArea::disc(GeoPoint { x: 0.7, y: 0.8 }, 0.08, frame),
            height: 0.3,
            edge: PlateauEdge::Ramp,
        });
        geography
    }

    fn synthesize(geography: &ResolvedGeography, kind: &[u8]) -> MacroRelief {
        let frame = geography.frame;
        synthesize_macro_relief(&MacroReliefInput { geography, width: frame.width, height: frame.height, seed: 42.0, kind, relief: DEFAULT_RELIEF })
    }

    #[test]
    fn downsample_takes_lake_then_land_then_sea() {
        // Cells (2x2 each): two lakes; one land one lake; one land; all sea.
        let kind = [LAKE, LAKE, LAND, LAKE, LAND, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(downsample_kind(&kind, 8, 2), vec![LAKE, LAND, 0, 0]);
        let mixed = [LAND, LAKE, 0, 0];
        assert_eq!(downsample_kind(&mixed, 2, 2), vec![LAND]);
        assert_eq!(downsample_kind(&[LAND, LAND, LAKE, LAKE], 2, 2), vec![LAKE]);
    }

    #[test]
    fn helpers_match_their_definitions() {
        assert_eq!(table(&[0.0, 10.0, 20.0], 3, 0.25), 5.0);
        assert_eq!(table(&[0.0, 10.0, 20.0], 3, 2.0), 20.0);
        for profile in [RangeProfile::Ridge, RangeProfile::Massif, RangeProfile::Wall, RangeProfile::Escarpment] {
            assert_eq!(range_profile(profile, 0.0, false), 1.0);
            assert_eq!(range_profile(profile, 1.0, true), 0.0);
        }
        assert_eq!(range_profile(RangeProfile::Escarpment, 0.5, true), 1.0 - 0.0625);
        assert_eq!(pass_half_length(0.0), 0.004);
        assert_eq!(pass_half_length(0.01), 0.022000000000000002);
        assert!(js_max(f64::NAN, 1.0).is_nan());
        assert!(js_min(1.0, f64::NAN).is_nan());
        assert!(js_max(-0.0, 0.0).is_sign_positive());
        assert!(js_min(0.0, -0.0).is_sign_negative());
    }

    #[test]
    fn synthesis_builds_ranges_passes_volcanoes_and_plateaus() {
        let frame = GeographyFrame { width: 256, height: 128 };
        let geography = model(frame);
        let mut kind = vec![LAND; 256 * 128];
        // A sea strip along the top edge.
        kind[..256 * 4].fill(0);
        let relief = synthesize(&geography, &kind);
        let (mw, mh) = (128, 64);
        assert_eq!((relief.width, relief.height), (mw, mh));
        assert_eq!(relief.heights.len(), mw * mh);
        for (index, &h) in relief.heights.iter().enumerate() {
            if relief.kind[index] == LAND {
                assert!((LAND_FLOOR..=HEIGHT_CEILING).contains(&f64::from(h)), "cell {index}: {h}");
            } else {
                assert_eq!(h, 0.0);
            }
        }
        // The crest stands well above the lowland; the pass saddle is lower than the crest beside it.
        let at = |x: usize, y: usize| f64::from(relief.heights[y * mw + x]);
        let row = 32;
        let open = (35..45).map(|x| at(x, row)).fold(0.0, f64::max);
        let saddle = at(64, row);
        assert!(open > at(64, 4) + 40.0, "open crest {open}");
        assert!(saddle < open - 20.0, "saddle {saddle} vs crest {open}");
        let caps = relief.pass_cap.as_ref().expect("a pass cap");
        assert!(caps.level.iter().any(|level| level.is_finite()));
        // Crest line, barrier outside the gap, snow on the high crest.
        assert_eq!(relief.crest[row * mw + 40], 1);
        assert_eq!(relief.barrier[row * mw + 40], 1);
        assert_eq!(relief.barrier[row * mw + 64], 0);
        assert!(relief.snow_line[row * mw + 40] < 255);
        // The volcano cone and the plateau.
        let cone = at(38, 13);
        assert!(cone > at(10, 13) + 30.0, "cone {cone}");
        assert!(at(89, 51) > at(110, 10) + 10.0);
        assert!(relief.footprint.iter().all(|&f| (0.0..=1.0).contains(&f)));
        // The range table.
        let table = &relief.ranges[0];
        assert_eq!(table.id, "spine");
        assert_eq!(table.count, 45);
        assert_eq!(table.passes.len(), 1);
        assert!(table.envelope[22] < 0.3 && table.envelope[0] == 1.0);
        // Deterministic.
        assert_eq!(synthesize(&geography, &kind), relief);
    }

    #[test]
    fn no_pass_means_no_cap_and_views_borrow_the_fields() {
        let frame = GeographyFrame { width: 128, height: 64 };
        let mut geography = model(frame);
        geography.passes.clear();
        geography.ranges[0].pass_ids.clear();
        let relief = synthesize(&geography, &vec![LAND; 128 * 64]);
        assert!(relief.pass_cap.is_none());
        let view = relief.view();
        assert_eq!((view.width, view.height), (64, 32));
        assert_eq!(view.heights, relief.heights.as_slice());
        let table = relief.ranges[0].view();
        assert_eq!(table.id, "spine");
        assert_eq!(table.crest, relief.ranges[0].crest.as_slice());
        assert!(table.passes.is_empty());
    }
}
