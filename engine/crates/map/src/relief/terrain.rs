//! Ported from `src/hoi4_agent_tools/map/relief/terrain-synthesis.ts`, plus
//! `unsupportedGeographyParts` of `src/hoi4_agent_tools/map/relief/index.ts`.
//!
//! Terrain synthesis from a resolved geography model (ADR 0056): relief on a macro grid, erosion-aware
//! hydrology, full-resolution detail and river pixels, the normal map from the real height field, and
//! the barrier and valley fields later stages read. One call, deterministic, memory bounded by
//! arrays of the map size.

// The clamps mirror the TS comparisons and `Math.min`/`Math.max` one for one: `f64::clamp`
// panics when the bounds cross and treats NaN differently from the TS expressions.
#![allow(clippy::manual_clamp)]

use serde_json::{Value, json};

use super::checks::{
    HeightRaster, RangePassView, RangeTableView, ReliefNote, ReliefSeverity, check_ranges_and_features, relief_statistics, straight_river_share,
};
use super::fields::{
    BARRIER_CREST, BARRIER_FORT_LINE, BARRIER_LAKE_SHORE, BARRIER_RIVER, BARRIER_STEEP, BARRIER_WALL, BarrierField, FieldRaster, ReliefStatistics,
    RiverJunction, RiverMouth, RiverReportEntry, RiverStatistics, TerrainFields,
};
use super::full_resolution::{FullResolutionInput, MacroReliefView, build_full_resolution_heights};
use super::geography::ResolvedGeography;
use super::grid::{LAKE, LAND, chamfer_distance};
use super::hydrology::{HydrologyInput, HydrologyNote, HydrologySeverity, RIVER_PIXEL_CAP, RiverJunctionKind, RiverMouthKind, synthesize_hydrology};
use super::macro_relief::{
    DEFAULT_RELIEF, HEIGHT_CEILING, LAND_FLOOR, MacroRelief, MacroReliefInput, RangeTable, ReliefScaleName, ReliefSettings, peak_height,
    synthesize_macro_relief,
};
use super::math::{js_round, to_uint8};
use super::painted::{PaintedReliefInput, apply_painted_relief};
use super::river_raster::{RiverRasterInput, RiverRasterNote, RiverRasterSeverity, js_max, js_min, rasterize_rivers};
use super::water::{lake_height, land_distance_field};
use crate::model::MapError;
use crate::parse::text::{js_number, json_number};
use crate::positions::to_fixed;

/// `Partial<ReliefSettings>`: the fields given override `DEFAULT_RELIEF`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PartialReliefSettings {
    pub scale: Option<ReliefScaleName>,
    pub detail: Option<f64>,
}

/// `TerrainSynthesisInput['rivers']`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TerrainRiverSettings {
    pub density: Option<f64>,
    pub count: Option<f64>,
}

/// The TS `signal` and `onStage` fields are dropped: the engine has its own cancellation and
/// progress.
#[derive(Clone, Copy)]
pub struct TerrainSynthesisInput<'a> {
    pub geography: &'a ResolvedGeography,
    pub width: usize,
    pub height: usize,
    pub seed: f64,
    /// Final surface: 0 sea, 1 land, 2 lake. Never modified.
    pub kind: &'a [u8],
    pub relief: Option<PartialReliefSettings>,
    pub rivers: Option<TerrainRiverSettings>,
    /// Rain per macro cell (half the map size), a multiplier of one; later stages supply it.
    pub rainfall: Option<&'a [f32]>,
    /// A change to land heights in map values, applied to the macro relief before the hydrology so
    /// that rivers route around it (the world rim, ADR 0061): `x` and `y` are the full-resolution
    /// pixel at the centre of the macro cell.
    pub adjust_height: Option<&'a dyn Fn(f64, f64, f64) -> f64>,
    /// Painted classes that raise the macro relief before the hydrology (ZR-27).
    pub painted: Option<&'a PaintedReliefInput<'a>>,
}

impl std::fmt::Debug for TerrainSynthesisInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerrainSynthesisInput")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("seed", &self.seed)
            .field("relief", &self.relief)
            .field("rivers", &self.rivers)
            .field("adjust_height", &self.adjust_height.is_some())
            .field("painted", &self.painted.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RiverPath {
    pub id: String,
    /// Pixel indices (y * width + x) from the source to the last land pixel.
    pub pixels: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SynthesizedTerrain {
    pub width: usize,
    pub height: usize,
    /// `heightmap.bmp` values: land from 96, water 89 with the bank of ADR 0053.
    pub heights: Vec<u8>,
    /// `world_normal.bmp` at half size: red, green, blue per pixel.
    pub normals: Vec<u8>,
    /// `rivers.bmp` indices: 255 land, 254 water, 0 to 11 rivers.
    pub river_bitmap: Vec<u8>,
    /// Order of the river on each river pixel (1 for a headwater), 0 elsewhere.
    pub river_order: Vec<u8>,
    /// Land in 0..1 and water in -1..0, in the scale the province generator expects.
    pub elevation: Vec<f32>,
    /// 1 where a range's or painted mountain's snow line puts permanent snow.
    pub snow: Vec<u8>,
    /// 1 where only the snow line of painted relief puts it (a subset of `snow`).
    pub painted_snow: Vec<u8>,
    pub fields: TerrainFields,
    pub rivers: Vec<RiverReportEntry>,
    /// Pixel paths from source to mouth, in the order of `rivers`, for stages that need river topology.
    pub river_paths: Vec<RiverPath>,
    pub relief: ReliefStatistics,
    pub river_statistics: RiverStatistics,
    pub notes: Vec<ReliefNote>,
}

/// Red channel response of the normal map per height step (base game: about 2.6).
pub const NORMAL_RESPONSE: f64 = 2.6;

/// `world_normal.bmp` at half size from the float heights. TS checks its abort signal every 64
/// rows here; the engine has its own cancellation.
pub fn normal_map(floats: &[f32], width: usize, height: usize) -> Vec<u8> {
    let half_width = width / 2;
    let half_height = height / 2;
    let mut out = vec![0_u8; half_width * half_height * 3];
    let gain = NORMAL_RESPONSE / 127.0;
    let (w, h) = (width as i64, height as i64);
    let at = |x: i64, y: i64| -> f64 {
        let cy = if y < 0 {
            0
        } else if y >= h {
            h - 1
        } else {
            y
        };
        let cx = if x < 0 {
            0
        } else if x >= w {
            w - 1
        } else {
            x
        };
        f64::from(floats[(cy * w + cx) as usize])
    };
    for y in 0..half_height as i64 {
        for x in 0..half_width as i64 {
            let dx = at(2 * x + 2, 2 * y) - at(2 * x - 2, 2 * y);
            let dy = at(2 * x, 2 * y - 2) - at(2 * x, 2 * y + 2);
            let nx = -gain * dx;
            let ny = gain * dy;
            let length = (nx * nx + ny * ny + 1.0).sqrt();
            let o = (y as usize * half_width + x as usize) * 3;
            out[o] = to_uint8(js_round(128.0 + (nx / length) * 127.0));
            out[o + 1] = to_uint8(js_round(128.0 + (ny / length) * 127.0));
            out[o + 2] = to_uint8(js_round(128.0 + (1.0 / length) * 127.0));
        }
    }
    out
}

/// TS checks its abort signal every 64 rows here; the engine has its own cancellation.
fn barrier_field(width: usize, height: usize, kind: &[u8], heights: &[u8], river_bitmap: &[u8], macro_relief: &MacroRelief) -> BarrierField {
    let mut strength = vec![0_u8; width * height];
    let mut sources = vec![0_u8; width * height];
    for y in 0..height {
        let my = y >> 1;
        for x in 0..width {
            let index = y * width + x;
            if kind[index] != LAND {
                continue;
            }
            let mut value = 0.0_f64;
            let mut flags = 0_u8;
            let river = river_bitmap[index];
            if river <= 11 {
                flags |= BARRIER_RIVER;
                value = js_max(value, if river >= 3 { 100.0 + 14.0 * (f64::from(river) - 3.0) } else { 100.0 });
            }
            if x > 0 && x < width - 1 && y > 0 && y < height - 1 {
                let gx = (f64::from(heights[index + 1]) - f64::from(heights[index - 1])) / 2.0;
                let gy = (f64::from(heights[index + width]) - f64::from(heights[index - width])) / 2.0;
                let gradient = (gx * gx + gy * gy).sqrt();
                if gradient >= 2.0 {
                    flags |= BARRIER_STEEP;
                    value = js_max(value, js_min(200.0, 60.0 + 25.0 * (gradient - 2.0)));
                }
                if kind[index - 1] == LAKE || kind[index + 1] == LAKE || kind[index - width] == LAKE || kind[index + width] == LAKE {
                    flags |= BARRIER_LAKE_SHORE;
                    value = js_max(value, 90.0);
                }
            }
            let cell = my * macro_relief.width + (x >> 1);
            if macro_relief.crest[cell] == 1 && macro_relief.footprint[cell] >= 0.4 {
                flags |= BARRIER_CREST;
                value = js_max(value, 150.0);
            }
            let wall = macro_relief.barrier[cell];
            if wall == 1 {
                flags |= BARRIER_WALL;
                value = 255.0;
            } else if wall == 2 {
                flags |= BARRIER_FORT_LINE;
                value = js_max(value, 180.0);
            }
            strength[index] = to_uint8(js_round(value));
            sources[index] = flags;
        }
    }
    BarrierField { width, height, strength, sources }
}

/// The range tables as the checks read them.
fn range_views(ranges: &[RangeTable]) -> Vec<RangeTableView<'_>> {
    ranges
        .iter()
        .map(|table| RangeTableView {
            id: &table.id,
            count: table.count,
            length: table.length,
            crest: &table.crest,
            base: &table.base,
            passes: table.passes.iter().map(|pass| RangePassView { id: &pass.id, at: pass.at, half_length: pass.half_length, depth: pass.depth }).collect(),
        })
        .collect()
}

fn relief_severity(severity: HydrologySeverity) -> ReliefSeverity {
    match severity {
        HydrologySeverity::Error => ReliefSeverity::Error,
        HydrologySeverity::Warning => ReliefSeverity::Warning,
        HydrologySeverity::Info => ReliefSeverity::Info,
    }
}

fn hydrology_note(note: &HydrologyNote) -> ReliefNote {
    ReliefNote { code: note.code.clone(), severity: relief_severity(note.severity), message: note.message.clone(), details: note.details.clone() }
}

fn raster_note(note: &RiverRasterNote) -> ReliefNote {
    let severity = match note.severity {
        RiverRasterSeverity::Warning => ReliefSeverity::Warning,
        RiverRasterSeverity::Info => ReliefSeverity::Info,
    };
    ReliefNote { code: note.code.clone(), severity, message: note.message.clone(), details: note.details.clone() }
}

/// `{ ...DEFAULT_RELIEF, ...input.relief }`.
fn relief_settings(input: &TerrainSynthesisInput) -> ReliefSettings {
    let given = input.relief.unwrap_or_default();
    ReliefSettings { scale: given.scale.unwrap_or(DEFAULT_RELIEF.scale), detail: given.detail.unwrap_or(DEFAULT_RELIEF.detail) }
}

fn count_land(kind: &[u8], total: usize) -> usize {
    kind[..total].iter().filter(|&&k| k == LAND).count()
}

/// The macro relief with the painted relief and the height adjustment applied, as both the
/// check and the full synthesis build it; also returns the range snow line and the painted summary.
fn adjusted_macro_relief(input: &TerrainSynthesisInput, relief: ReliefSettings) -> (MacroRelief, Vec<u8>, Option<Value>) {
    let mut macro_relief = synthesize_macro_relief(&MacroReliefInput {
        geography: input.geography,
        width: input.width,
        height: input.height,
        seed: input.seed,
        kind: input.kind,
        relief,
    });
    let range_snow_line = macro_relief.snow_line.clone();
    let painted = input.painted.map(|painted| {
        let summary = apply_painted_relief(&mut macro_relief.painted_target(), painted);
        json!({
            "raisedCells": json_number(summary.raised_cells as f64),
            "highest": json_number(summary.highest),
            "settings": serde_json::to_value(painted.settings).unwrap_or(Value::Null),
        })
    });
    if let Some(adjust) = input.adjust_height {
        // Ground the adjustment lifts (the `rim` seam range) counts as a range body for the coast
        // ease, in proportion to the lift (full at 10 or more), as in the TypeScript.
        let cells = macro_relief.width * macro_relief.height;
        let mut kept = macro_relief.range_footprint.take().unwrap_or_else(|| vec![0.0; cells]);
        for y in 0..macro_relief.height {
            for x in 0..macro_relief.width {
                let cell = y * macro_relief.width + x;
                if macro_relief.kind[cell] == LAND {
                    let before = macro_relief.heights[cell];
                    // A `Float32Array` store.
                    macro_relief.heights[cell] = adjust((2 * x + 1) as f64, (2 * y + 1) as f64, f64::from(before)) as f32;
                    let lift = f64::from(macro_relief.heights[cell]) - f64::from(before);
                    if lift > 0.0 {
                        kept[cell] = f64::max(f64::from(kept[cell]), f64::min(0.5, lift / 20.0)) as f32;
                    }
                }
            }
        }
        macro_relief.range_footprint = Some(kept);
    }
    (macro_relief, range_snow_line, painted)
}

/// Run the macro relief and the hydrology only, which is where a model's rivers fail to reach
/// their mouths, and return their notes. The full-resolution heights, river pixels and fields are
/// not built, so a model can be checked in a fraction of a write. A river that cannot reach its
/// mouth fails as in `synthesize_terrain`, with every failing river in its details.
pub fn check_terrain_rivers(input: &TerrainSynthesisInput) -> Result<Vec<ReliefNote>, MapError> {
    Ok(check_terrain_rivers_with_relief(input)?.notes)
}

/// The half-resolution relief the river check builds: heights after hydrology and snow lines.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedRelief {
    pub width: usize,
    pub height: usize,
    /// Land heights on the heightmap scale, before the full-resolution detail and quantising.
    pub heights: Vec<f32>,
    /// The height from which a range's or painted snow line puts permanent snow, 255 for none.
    pub snow_line: Vec<u8>,
    /// The same for the ranges alone, before painted relief lowered it.
    pub range_snow_line: Vec<u8>,
}

/// The result of `check_terrain_rivers_with_relief` (an anonymous object in TS).
#[derive(Debug, Clone, PartialEq)]
pub struct TerrainRiverCheck {
    pub notes: Vec<ReliefNote>,
    pub relief: CheckedRelief,
}

/// `check_terrain_rivers`, also returning the half-resolution relief for estimates of the write.
pub fn check_terrain_rivers_with_relief(input: &TerrainSynthesisInput) -> Result<TerrainRiverCheck, MapError> {
    let relief = relief_settings(input);
    let land_pixels = count_land(input.kind, input.width * input.height);
    // The same painted relief as the full synthesis, so the rivers checked are the rivers written.
    let (macro_relief, range_snow_line, _) = adjusted_macro_relief(input, relief);
    let rivers = input.rivers.unwrap_or_default();
    let hydrology = synthesize_hydrology(&HydrologyInput {
        geography: input.geography,
        macro_relief: &macro_relief,
        seed: input.seed,
        density: rivers.density,
        count: rivers.count,
        rainfall: input.rainfall,
        land_pixels: land_pixels as f64,
        collect_unreachable: true,
    })?;
    let mut notes: Vec<ReliefNote> = hydrology.notes.iter().map(hydrology_note).collect();
    // The pass test of the write, on the macro grid: a declared pass must be a saddle lower than
    // the crest on both sides. Only its error is reported, so a preview never blocks on a warning
    // the full-resolution write would not raise.
    let quantised: Vec<u8> =
        hydrology.heights[..macro_relief.width * macro_relief.height].iter().map(|&h| to_uint8(js_max(0.0, js_min(255.0, js_round(f64::from(h)))))).collect();
    let scale = macro_relief.scale;
    let views = range_views(&macro_relief.ranges);
    for note in check_ranges_and_features(
        input.geography,
        &views,
        &HeightRaster { width: macro_relief.width, height: macro_relief.height, kind: &macro_relief.kind, heights: &quantised },
        &|peak| peak_height(peak, scale),
        &|peak| peak_height(peak, scale),
    ) {
        if note.code == "MAP_PASS_NOT_LOWER" {
            notes.push(note);
        }
    }
    drop(views);
    Ok(TerrainRiverCheck {
        notes,
        relief: CheckedRelief {
            width: macro_relief.width,
            height: macro_relief.height,
            heights: hydrology.heights,
            snow_line: macro_relief.snow_line,
            range_snow_line,
        },
    })
}

fn river_mouth(kind: RiverMouthKind) -> RiverMouth {
    match kind {
        RiverMouthKind::Sea => RiverMouth::Sea,
        RiverMouthKind::Lake => RiverMouth::Lake,
        RiverMouthKind::Edge => RiverMouth::Edge,
        RiverMouthKind::River => RiverMouth::River,
    }
}

fn river_junction(kind: RiverJunctionKind) -> RiverJunction {
    match kind {
        RiverJunctionKind::None => RiverJunction::None,
        RiverJunctionKind::Tributary => RiverJunction::Tributary,
        RiverJunctionKind::Distributary => RiverJunction::Distributary,
    }
}

/// Build relief, hydrology, normals and fields for a geography model on a map of the given size.
/// The TS `onStage` heartbeats ('macro relief', 'hydrology', ...) are dropped with `signal`.
pub fn synthesize_terrain(input: &TerrainSynthesisInput) -> Result<SynthesizedTerrain, MapError> {
    let TerrainSynthesisInput { geography, width, height, seed, kind, .. } = *input;
    let relief = relief_settings(input);
    let total = width * height;
    let land_pixels = count_land(kind, total);
    let mut notes: Vec<ReliefNote> = Vec::new();

    let (macro_relief, range_snow_line, painted) = adjusted_macro_relief(input, relief);
    if let Some(details) = painted {
        notes.push(ReliefNote {
            code: "MAP_RELIEF_PAINTED".into(),
            severity: ReliefSeverity::Info,
            message: format!(
                "Raised {} half-resolution cells toward the painted mountains, hills and volcanoes (highest {}) before routing the rivers",
                js_number(details["raisedCells"].as_f64().unwrap_or(f64::NAN)),
                js_number(details["highest"].as_f64().unwrap_or(f64::NAN)),
            ),
            details: Some(details),
        });
    }
    let rivers_settings = input.rivers.unwrap_or_default();
    let hydrology = synthesize_hydrology(&HydrologyInput {
        geography,
        macro_relief: &macro_relief,
        seed,
        density: rivers_settings.density,
        count: rivers_settings.count,
        rainfall: input.rainfall,
        land_pixels: land_pixels as f64,
        collect_unreachable: false,
    })?;
    notes.extend(hydrology.notes.iter().map(hydrology_note));
    let mut floats = build_full_resolution_heights(&FullResolutionInput {
        // `{ ...macro, heights: hydrology.heights }`.
        macro_relief: MacroReliefView { heights: &hydrology.heights, ..macro_relief.view() },
        kind,
        width,
        height,
        seed,
        detail: relief.detail,
    });
    let raster = rasterize_rivers(RiverRasterInput {
        rivers: &hydrology.rivers,
        macro_width: macro_relief.width,
        macro_height: macro_relief.height,
        kind,
        width,
        height,
        heights: &mut floats,
        seed,
        pixel_cap: Some(RIVER_PIXEL_CAP.min((0.025 * land_pixels as f64).floor() as usize)),
    });
    notes.extend(raster.notes.iter().map(raster_note));

    // Quantise once, at the end, monotonically: land from the floor, water by the bank rule.
    let land_distance = land_distance_field(kind, width, height, 255);
    let mut heights = vec![0_u8; total];
    let mut elevation = vec![0.0_f32; total];
    let mut snow = vec![0_u8; total];
    let mut painted_snow = vec![0_u8; total];
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            if kind[index] == LAND {
                let mut value = f64::from(floats[index]);
                value = if value < LAND_FLOOR {
                    LAND_FLOOR
                } else if value > HEIGHT_CEILING {
                    HEIGHT_CEILING
                } else {
                    value
                };
                floats[index] = value as f32;
                let quantised = js_round(value);
                heights[index] = to_uint8(quantised);
                elevation[index] = js_min(1.0, js_max(0.0, (quantised - LAND_FLOOR) / 110.0)) as f32;
                let cell = (y >> 1) * macro_relief.width + (x >> 1);
                let line = macro_relief.snow_line[cell];
                if line < 255 && quantised >= f64::from(line) {
                    snow[index] = 1;
                    let range = range_snow_line[cell];
                    if range == 255 || quantised < f64::from(range) {
                        painted_snow[index] = 1;
                    }
                }
            } else {
                let water = lake_height(f64::from(land_distance[index]));
                floats[index] = water as f32;
                heights[index] = to_uint8(water);
                elevation[index] = ((water - 94.0) / 30.0) as f32;
            }
        }
    }
    let normals = normal_map(&floats, width, height);
    let barrier = barrier_field(width, height, kind, &heights, &raster.bitmap, &macro_relief);

    let valley = FieldRaster { width: macro_relief.width, height: macro_relief.height, scale: 2, data: hydrology.valley.clone() };
    let crest_distance = chamfer_distance(&macro_relief.crest, macro_relief.width, macro_relief.height, 255.0);
    let crest_data: Vec<u8> = crest_distance.iter().map(|&d| to_uint8(js_min(255.0, js_round(f64::from(d) * 2.0)))).collect();
    let mountain_data: Vec<u8> = (0..macro_relief.footprint.len())
        .map(|index| if macro_relief.kind[index] == LAND { to_uint8(js_round(f64::from(macro_relief.footprint[index]) * 255.0)) } else { 0 })
        .collect();
    let fields = TerrainFields {
        barrier,
        valley,
        crest_distance: FieldRaster { width: macro_relief.width, height: macro_relief.height, scale: 2, data: crest_data },
        mountain: FieldRaster { width: macro_relief.width, height: macro_relief.height, scale: 2, data: mountain_data },
    };

    let height_raster = HeightRaster { width, height, kind, heights: &heights };
    let statistics = relief_statistics(&height_raster);
    let scale = macro_relief.scale;
    let views = range_views(&macro_relief.ranges);
    notes.extend(check_ranges_and_features(geography, &views, &height_raster, &|peak| peak_height(peak, scale), &|peak| peak_height(peak, scale)));
    drop(views);
    if !geography.ranges.is_empty() && statistics.land_pixels > 0.0 && statistics.p99 < 150.0 {
        notes.push(ReliefNote {
            code: "MAP_RELIEF_FLAT".into(),
            severity: ReliefSeverity::Warning,
            message: format!(
                "The 99th percentile of land height is {} although the model has {} range(s); raise their peaks, or relief.scale",
                js_number(statistics.p99),
                geography.ranges.len()
            ),
            details: Some(json!({ "p99": json_number(statistics.p99), "ranges": geography.ranges.len() })),
        });
    }

    // Rivers: the report, the straight-run metric and the density.
    let mut entries: Vec<RiverReportEntry> = Vec::new();
    let mut paths: Vec<RiverPath> = Vec::new();
    let mut river_count = 0_usize;
    let mut named = 0_usize;
    let mut distributaries = 0_usize;
    let w = width as i64;
    for (index, river) in hydrology.rivers.iter().enumerate() {
        let pixel_river = &raster.rivers[index];
        let path = &pixel_river.pixels;
        if path.is_empty() {
            continue;
        }
        river_count += 1;
        paths.push(RiverPath { id: river.id.clone(), pixels: path.clone() });
        if river.junction == RiverJunctionKind::Distributary {
            distributaries += 1;
        } else if river.named {
            named += 1;
        }
        let first = i64::from(path[0]);
        let last = i64::from(path[path.len() - 1]);
        let chord_x = (first % w - last % w) as f64;
        let chord_y = (first / w - last / w) as f64;
        let chord = (chord_x * chord_x + chord_y * chord_y).sqrt();
        let mut widest = 3_u8;
        for &value in &river.width {
            if value > widest {
                widest = value;
            }
        }
        let parent_id = if river.parent >= 0 { Some(hydrology.rivers[river.parent as usize].id.clone()) } else { None };
        entries.push(RiverReportEntry {
            id: river.id.clone(),
            name: river.name.clone(),
            named: river.named,
            pixels: path.len() as f64,
            sinuosity: if path.len() <= 1 { 1.0 } else { js_round((chord / (path.len() - 1) as f64) * 1000.0) / 1000.0 },
            mouth: river_mouth(river.ends_in),
            parent: parent_id,
            junction: river_junction(river.junction),
            width: f64::from(widest),
            order: f64::from(river.order),
            complete: pixel_river.complete,
        });
    }
    let straight = straight_river_share(&raster.bitmap, width, height, 1.5, 20);
    let straight_share = if straight.river == 0 { 0.0 } else { straight.straight as f64 / straight.river as f64 };
    if straight.river > 400 && straight_share > 0.03 {
        notes.push(ReliefNote {
            code: "MAP_RIVER_STRAIGHT_RUN".into(),
            severity: ReliefSeverity::Warning,
            message: format!(
                "{}% of river pixels lie on straight stretches of 41 pixels or more (the base game: 1.1%); the ground there is flat, so the relief gives the rivers nothing to bend around",
                to_fixed(straight_share * 100.0, 1)
            ),
            details: Some(json!({ "riverPixels": straight.river, "straightPixels": straight.straight })),
        });
    }
    let share = if land_pixels == 0 { 0.0 } else { raster.pixels as f64 / land_pixels as f64 };
    if land_pixels > 20_000 && (share > 0.03 || (rivers_settings.density.is_none() && share < 0.01)) {
        notes.push(ReliefNote {
            code: "MAP_RIVER_DENSITY".into(),
            severity: ReliefSeverity::Warning,
            message: format!(
                "Rivers cover {}% of the land ({} pixels); the base game has 2.3% and long networks slow the game",
                to_fixed(share * 100.0, 2),
                raster.pixels
            ),
            details: Some(json!({ "pixels": raster.pixels, "landShare": json_number(js_round(share * 10_000.0) / 10_000.0) })),
        });
    }
    let river_statistics = RiverStatistics {
        pixels: raster.pixels as f64,
        land_share: share,
        count: river_count as f64,
        named: named as f64,
        distributaries: distributaries as f64,
        streams: (river_count - named - distributaries) as f64,
        straight_share: js_round(straight_share * 10_000.0) / 10_000.0,
    };
    Ok(SynthesizedTerrain {
        width,
        height,
        heights,
        normals,
        river_bitmap: raster.bitmap,
        river_order: raster.order,
        elevation,
        snow,
        painted_snow,
        fields,
        rivers: entries,
        river_paths: paths,
        relief: statistics,
        river_statistics,
        notes,
    })
}

/// Parts of a geography model the relief synthesis reads but does not yet act on, for a note.
pub fn unsupported_geography_parts(geography: &ResolvedGeography) -> Vec<String> {
    let mut parts = Vec::new();
    if !geography.biomes.is_empty() {
        parts.push(format!("{} biome feature(s)", geography.biomes.len()));
    }
    if geography.climate.declared {
        parts.push("the climate".to_string());
    }
    if geography.lands.iter().any(|land| land.biome.is_some() || land.fertility.is_some()) {
        parts.push("land biome and fertility defaults".to_string());
    }
    if geography.regions.iter().any(|region| region.terrain.is_some()) {
        parts.push("region terrain shares".to_string());
    }
    if geography.seas.iter().any(|sea| sea.ice > 0.0) {
        parts.push("sea ice".to_string());
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relief::geography::{GeoPoint, GeographyFrame, LandKind, LandTag, ResolvedArea, ResolvedLand};
    use crate::relief::land::{KindRasterOptions, rasterize_geography_kind};

    fn island(width: usize, height: usize) -> ResolvedGeography {
        let frame = GeographyFrame { width, height };
        let mut geography = ResolvedGeography::empty(frame);
        geography.lands.push(ResolvedLand {
            id: "isle".into(),
            kind: LandTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area: ResolvedArea::disc(GeoPoint { x: 0.5, y: 0.5 }, 0.3, frame),
            land_kind: Some(LandKind::Island),
            region_id: None,
            region_source: None,
            biome: None,
            fertility: None,
            elevation_base: 0.3,
            coast_detail: 0.5,
        });
        geography
    }

    #[test]
    fn normal_map_of_a_flat_field_points_up() {
        let normals = normal_map(&[100.0; 16], 4, 4);
        assert_eq!(normals, [128, 128, 255].repeat(4));
        // A slope rising to the east tilts red below 128.
        let ramp: Vec<f32> = (0..16).map(|i| (i % 4) as f32 * 10.0).collect();
        let tilted = normal_map(&ramp, 4, 4);
        assert!(tilted[0] < 128);
        assert_eq!(tilted[1], 128);
    }

    #[test]
    fn unsupported_parts_name_what_the_model_declares() {
        let mut geography = island(64, 64);
        assert!(unsupported_geography_parts(&geography).is_empty());
        geography.lands[0].fertility = Some(0.5);
        geography.climate.declared = true;
        assert_eq!(unsupported_geography_parts(&geography), vec!["the climate".to_string(), "land biome and fertility defaults".to_string()]);
    }

    #[test]
    fn synthesize_terrain_builds_an_island_deterministically() {
        let (width, height) = (192_usize, 128_usize);
        let geography = island(width, height);
        let kind = rasterize_geography_kind(&geography, &KindRasterOptions { width, height, seed: 11.0 });
        let input = TerrainSynthesisInput {
            geography: &geography,
            width,
            height,
            seed: 11.0,
            kind: &kind,
            relief: None,
            rivers: Some(TerrainRiverSettings { density: Some(0.03), count: None }),
            rainfall: None,
            adjust_height: None,
            painted: None,
        };
        let terrain = synthesize_terrain(&input).expect("an island synthesises");
        assert_eq!(terrain, synthesize_terrain(&input).expect("again"));
        let total = width * height;
        assert_eq!(terrain.heights.len(), total);
        assert_eq!(terrain.normals.len(), (width / 2) * (height / 2) * 3);
        let mut land = 0;
        for index in 0..total {
            if kind[index] == LAND {
                land += 1;
                assert!(terrain.heights[index] >= 96, "land at {index} is {}", terrain.heights[index]);
                assert!((0.0..=1.0).contains(&terrain.elevation[index]));
            } else {
                assert!(terrain.heights[index] < 95, "water at {index} is {}", terrain.heights[index]);
                assert!(terrain.elevation[index] < 0.0);
                assert_eq!(terrain.river_bitmap[index], 254);
            }
            if terrain.river_bitmap[index] <= 11 {
                assert_eq!(kind[index], LAND, "river pixel {index} off land");
                assert!(terrain.river_order[index] >= 1);
            }
        }
        assert!(land > 0);
        assert!(!terrain.river_paths.is_empty(), "the island carries rivers: {:?}", terrain.notes);
        assert_eq!(terrain.relief.land_pixels, f64::from(land));
        let river_pixels = terrain.river_bitmap.iter().filter(|&&b| b <= 11).count();
        assert_eq!(terrain.river_statistics.pixels, river_pixels as f64);
        assert_eq!(terrain.river_paths.len(), terrain.rivers.len());
        for (path, entry) in terrain.river_paths.iter().zip(&terrain.rivers) {
            assert_eq!(path.id, entry.id);
            assert_eq!(path.pixels.len() as f64, entry.pixels);
        }
        assert_eq!(terrain.fields.valley.data.len(), total / 4);
        assert_eq!(terrain.fields.barrier.strength.len(), total);

        let check = check_terrain_rivers_with_relief(&input).expect("the check runs");
        assert_eq!(check.relief.width, width / 2);
        assert_eq!(check.relief.heights.len(), total / 4);
        assert_eq!(check_terrain_rivers(&input).expect("again"), check.notes);
    }

    #[test]
    fn adjust_height_reaches_the_macro_relief() {
        let (width, height) = (96_usize, 64_usize);
        let geography = island(width, height);
        let kind = rasterize_geography_kind(&geography, &KindRasterOptions { width, height, seed: 5.0 });
        let raise = |_x: f64, _y: f64, h: f64| h + 40.0;
        let base = TerrainSynthesisInput {
            geography: &geography,
            width,
            height,
            seed: 5.0,
            kind: &kind,
            relief: Some(PartialReliefSettings { scale: None, detail: Some(0.0) }),
            rivers: None,
            rainfall: None,
            adjust_height: None,
            painted: None,
        };
        let raised = TerrainSynthesisInput { adjust_height: Some(&raise), ..base };
        let flat = check_terrain_rivers_with_relief(&base).expect("check");
        let high = check_terrain_rivers_with_relief(&raised).expect("check");
        let sum = |h: &[f32]| h.iter().map(|&v| f64::from(v)).sum::<f64>();
        assert!(sum(&high.relief.heights) > sum(&flat.relief.heights));
    }
}
