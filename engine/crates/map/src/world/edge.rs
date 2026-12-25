//! Ported from `src/hoi4_agent_tools/map/world-edge.ts`.
//!
//! World edge and seam policy (ADR 0061). The engine wraps the map horizontally and draws it as a
//! sphere for day and night, so land that touches column 0 or the last column is cut by a straight
//! line where the world repeats. This module keeps land away from the seam and the poles, ends it
//! in an impassable rim, or closes the seam with an impassable wall over the full height, and
//! writes the north and south frame borders the base map has.
//!
//! `EdgeSpec`, `EdgeMode`, `WallSegment`, `WallTerrainKind`, `WALL_TERRAIN_KINDS`,
//! `RIM_COLOUR_FACTOR`, `hasRimRange`, `rimStrength` and `wallRowKinds` were ported with the
//! terrain pass that reads them and live in [`crate::relief::classify`]; this module re-exports
//! them under the TS names, so `world::edge::*` is the whole of `world-edge.ts`. `WallLookInput`
//! is the argument list of [`wall_row_kinds`].

use serde_json::{Value, json};

use crate::model::MapError;
use crate::parse::text::{js_number, json_number};
use crate::relief::classify::WorldNote;
use crate::relief::math::{js_round, to_int32};
use crate::relief::noise::{fractal, value_noise};

pub use crate::relief::classify::{
    EdgeMode, EdgeSpec, RIM_COLOUR_FACTOR, WALL_TERRAIN_KINDS, WallSegment, WallTerrain, WallTerrainKind, has_rim_range, rim_strength, wall_row_kinds,
};

const SEA: u8 = 0;
const LAND: u8 = 1;

/// Default wall width: its narrowest rows (60%) still hold a default 400-pixel land province.
pub const WALL_DEFAULT_PX: f64 = 48.0;

/// Lowest height of the rim range at its inner foot, and its height at the seam.
pub const RIM_FOOT_HEIGHT: f64 = 150.0;
/// The rim range's height at the seam.
pub const RIM_SEAM_HEIGHT: f64 = 230.0;

/// `EdgeInput`: the optional `edge` object of a request; a field left `None` takes its default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdgeInput {
    pub mode: Option<EdgeMode>,
    pub band_px: Option<f64>,
    pub polar_px: Option<f64>,
    pub rim_px: Option<f64>,
    pub wall_terrain: Option<WallTerrain>,
}

/// `EdgeNote`: a diagnostic of the edge policy (`severity` is `warning` or `info`).
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeNote {
    pub code: String,
    pub severity: &'static str,
    pub message: String,
    pub details: Option<Value>,
}

impl From<EdgeNote> for WorldNote {
    fn from(note: EdgeNote) -> WorldNote {
        WorldNote { code: note.code, severity: note.severity, message: note.message, details: note.details }
    }
}

/// The TS string of an edge mode.
pub fn mode_name(mode: EdgeMode) -> &'static str {
    match mode {
        EdgeMode::SeaBand => "sea-band",
        EdgeMode::Rim => "rim",
        EdgeMode::Wall => "wall",
        EdgeMode::None => "none",
    }
}

/// `Math.min` with the NaN rule of JS (NaN wins).
pub(crate) fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

/// `Math.max` with the NaN rule of JS (NaN wins).
pub(crate) fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

/// `resolveEdge`: resolve the optional `edge` input against the world size. Omitting it keeps the
/// previous behaviour (`none`); an `edge` object without a mode asks for the open-sea band.
pub fn resolve_edge(input: Option<&EdgeInput>, width: usize, height: usize) -> Result<EdgeSpec, MapError> {
    let Some(input) = input else {
        return Ok(EdgeSpec { mode: EdgeMode::None, band_px: 0.0, polar_px: 0.0, rim_px: 0.0, wall_terrain: None });
    };
    let (width, height) = (width as f64, height as f64);
    let mode = input.mode.unwrap_or(EdgeMode::SeaBand);
    let quarter = (width / 4.0).floor();
    let polar_limit = (height / 4.0).floor();
    let band_px = input.band_px.unwrap_or_else(|| js_min(js_max(192.0, js_round(0.04 * width)), quarter));
    let polar_px = input.polar_px.unwrap_or_else(|| js_min(64.0, (height / 8.0).floor()));
    // A wall closes the seam at any width; the default is the narrowest that still forms its own
    // provinces at the usual province sizes, so it costs as little of the picture as possible.
    let rim_px = input.rim_px.unwrap_or_else(|| js_min(if mode == EdgeMode::Wall { WALL_DEFAULT_PX } else { 160.0 }, quarter));
    let ranged = matches!(mode, EdgeMode::Rim | EdgeMode::Wall);
    if band_px > quarter || rim_px > quarter || polar_px > polar_limit {
        return Err(MapError::new(
            "MAP_EDGE_BAND_TOO_WIDE",
            "The edge band and rim may not exceed a quarter of the world width, nor the polar band a quarter of its height",
            json!({
                "width": json_number(width),
                "height": json_number(height),
                "bandPx": json_number(band_px),
                "rimPx": json_number(rim_px),
                "polarPx": json_number(polar_px),
                "maximumWidth": json_number(quarter),
                "maximumHeight": json_number(polar_limit),
            }),
        ));
    }
    if mode == EdgeMode::None {
        return Ok(EdgeSpec { mode, band_px: 0.0, polar_px: 0.0, rim_px: 0.0, wall_terrain: None });
    }
    Ok(EdgeSpec {
        mode,
        band_px: if mode == EdgeMode::SeaBand { band_px } else { 0.0 },
        polar_px,
        rim_px: if ranged { rim_px } else { 0.0 },
        wall_terrain: if mode == EdgeMode::Wall { input.wall_terrain.clone() } else { None },
    })
}

/// `EdgeFeature`: a named feature the policy may not clear.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeFeature {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub kind: String,
}

/// `assertFeaturesOutsideBand`: cities and named land features may not stand where the policy
/// clears land.
pub fn assert_features_outside_band(edge: &EdgeSpec, width: usize, height: usize, features: &[EdgeFeature]) -> Result<(), MapError> {
    if edge.mode == EdgeMode::None {
        return Ok(());
    }
    let (width, height) = (width as f64, height as f64);
    let offenders: Vec<&EdgeFeature> = features
        .iter()
        .filter(|feature| {
            if feature.kind == "sea" {
                return false;
            }
            let north_south = feature.y < edge.polar_px || feature.y >= height - edge.polar_px;
            let side = match edge.mode {
                EdgeMode::SeaBand => edge.band_px,
                EdgeMode::Wall => edge.rim_px,
                _ => 0.0,
            };
            let east_west = side > 0.0 && (feature.x < side || feature.x >= width - side);
            north_south || east_west
        })
        .collect();
    if offenders.is_empty() {
        return Ok(());
    }
    let named: Vec<String> =
        offenders.iter().take(5).map(|feature| format!("{} ({}, {})", feature.name, js_number(js_round(feature.x)), js_number(js_round(feature.y)))).collect();
    let mut details = json!({
        "mode": mode_name(edge.mode),
        "bandPx": json_number(edge.band_px),
        "polarPx": json_number(edge.polar_px),
    });
    if edge.mode == EdgeMode::Wall {
        details["rimPx"] = json_number(edge.rim_px);
    }
    details["features"] = Value::Array(
        offenders
            .iter()
            .take(20)
            .map(|feature| json!({ "name": feature.name, "x": json_number(feature.x), "y": json_number(feature.y), "kind": feature.kind }))
            .collect(),
    );
    Err(MapError::new(
        "MAP_EDGE_FEATURE_IN_BAND",
        format!(
            "{} named feature(s) stand inside the world edge band, where land is cleared: {}. Move them inland or choose edge.mode \"none\" or \"rim\".",
            offenders.len(),
            named.join("; ")
        ),
        details,
    ))
}

/// `limits`: per-row (east-west) and per-column (north-south) clearing limits with a ragged
/// outline (`Int32Array` stores).
fn limits(edge: &EdgeSpec, width: usize, height: usize, seed: f64) -> (Vec<i32>, Vec<i32>) {
    let mut rows = vec![0_i32; height];
    let mut columns = vec![0_i32; width];
    let scale_y = js_max(8.0, (if edge.mode == EdgeMode::Wall { edge.rim_px } else { edge.band_px }) / 3.0);
    let scale_x = js_max(8.0, edge.polar_px / 1.5);
    for (y, row) in rows.iter_mut().enumerate() {
        let value = match edge.mode {
            EdgeMode::SeaBand => edge.band_px + js_round(value_noise(seed + 9187.0, y as f64 / scale_y, 0.5) * edge.band_px * 0.5),
            // The wall's inner edge is ragged like a coast, but never wider than the band itself.
            EdgeMode::Wall => js_round(edge.rim_px * (0.6 + 0.4 * fractal(seed + 9187.0, 0.5, y as f64, scale_y, 5))),
            _ => 0.0,
        };
        *row = to_int32(value);
    }
    for (x, column) in columns.iter_mut().enumerate() {
        let value = if edge.polar_px > 0.0 { edge.polar_px + js_round(value_noise(seed + 9293.0, x as f64 / scale_x, 0.5) * edge.polar_px * 0.5) } else { 0.0 };
        *column = to_int32(value);
    }
    (rows, columns)
}

/// The land components of `kind` (4-neighbourhood, no wrapping): the label of every pixel (-1 for
/// no land) and each component's size.
fn land_components(kind: &[u8], width: usize) -> (Vec<i32>, Vec<usize>) {
    let total = kind.len();
    let mut label = vec![-1_i32; total];
    let mut sizes: Vec<usize> = Vec::new();
    let mut queue = vec![0_i32; total];
    for start in 0..total {
        if kind[start] != LAND || label[start] != -1 {
            continue;
        }
        let id = sizes.len() as i32;
        let mut head = 0;
        let mut tail = 0;
        queue[tail] = start as i32;
        tail += 1;
        label[start] = id;
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            let x = pixel % width;
            let mut visit = |other: usize| {
                if kind[other] == LAND && label[other] == -1 {
                    label[other] = id;
                    queue[tail] = other as i32;
                    tail += 1;
                }
            };
            if x > 0 {
                visit(pixel - 1);
            }
            if x < width - 1 {
                visit(pixel + 1);
            }
            if pixel >= width {
                visit(pixel - width);
            }
            if pixel < total - width {
                visit(pixel + width);
            }
        }
        sizes.push(tail);
    }
    (label, sizes)
}

/// `EdgeApplication`.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeApplication {
    pub notes: Vec<EdgeNote>,
    pub cleared_land_pixels: usize,
    /// `wall` only: 1 for every pixel of the wall, which is land after the policy.
    pub wall: Option<Vec<u8>>,
}

/// `applyEdgePolicy`: clear land and lakes from the east, west, north and south bands (modifying
/// `kind` and `elevation` in place). The outline is ragged so the cleared coast does not read as a
/// ruled line; land fragments the clearing detached sink when smaller than `minimum_island`. A
/// `wall` instead fills its east and west band with land over the full height, so no water reaches
/// the seam, and returns the band as `wall`.
pub fn apply_edge_policy(
    kind: &mut [u8],
    elevation: &mut [f32],
    width: usize,
    height: usize,
    edge: &EdgeSpec,
    seed: f64,
    minimum_island: f64,
) -> EdgeApplication {
    if edge.mode == EdgeMode::None {
        return EdgeApplication { notes: Vec::new(), cleared_land_pixels: 0, wall: None };
    }
    let (before_label, before_sizes) = land_components(kind, width);
    let (rows, columns) = limits(edge, width, height, seed);
    let mut cleared = vec![0_u8; kind.len()];
    let mut wall = if edge.mode == EdgeMode::Wall { Some(vec![0_u8; kind.len()]) } else { None };
    let mut cleared_land = 0_usize;
    let mut filled_water = 0_usize;
    for (y, &row) in rows[..height].iter().enumerate() {
        for (x, &column) in columns[..width].iter().enumerate() {
            let limit_x = f64::from(row);
            let side = (x as f64) < limit_x || x as f64 >= width as f64 - limit_x;
            if let Some(wall) = wall.as_mut()
                && side
            {
                let pixel = y * width + x;
                wall[pixel] = 1;
                if kind[pixel] != LAND {
                    filled_water += 1;
                    kind[pixel] = LAND;
                    elevation[pixel] = js_max(f64::from(elevation[pixel]), 0.05) as f32;
                }
                continue;
            }
            let column = f64::from(column);
            let clear = (wall.is_none() && side) || (y as f64) < column || y as f64 >= height as f64 - column;
            if !clear {
                continue;
            }
            let pixel = y * width + x;
            cleared[pixel] = 1;
            if kind[pixel] == LAND {
                cleared_land += 1;
            }
            if kind[pixel] != SEA {
                kind[pixel] = SEA;
            }
        }
    }
    let (after_label, after_sizes) = land_components(kind, width);
    let mut sunk = 0_usize;
    for pixel in 0..kind.len() {
        if kind[pixel] != LAND {
            continue;
        }
        let size = after_sizes[after_label[pixel] as usize];
        // A pixel that was not land before (wall fill) has no size to compare with: the TS reads
        // `undefined` and the comparison is false.
        let before = before_label[pixel];
        if before < 0 {
            continue;
        }
        if size < before_sizes[before as usize] && (size as f64) < minimum_island {
            kind[pixel] = SEA;
            cleared[pixel] = 1;
            sunk += 1;
        }
    }
    reshape_cleared_coast(kind, elevation, &cleared, width, height);
    let mut notes = Vec::new();
    if filled_water > 0 {
        notes.push(EdgeNote {
            code: "MAP_EDGE_WALL_FILLED".to_owned(),
            severity: "info",
            message: format!("The wall edge policy filled {filled_water} water pixels of its east and west band with land, so no water reaches the seam"),
            details: Some(json!({ "mode": mode_name(edge.mode), "rimPx": json_number(edge.rim_px), "filledWaterPixels": filled_water })),
        });
    }
    if cleared_land + sunk > 0 {
        let sank = if sunk > 0 { format!(" and sank {sunk} pixels of fragments it detached") } else { String::new() };
        let poles = if edge.mode == EdgeMode::Wall { ", and land that must reach the poles needs polarPx 0" } else { "" };
        notes.push(EdgeNote {
            code: "MAP_EDGE_LAND_CLEARED".to_owned(),
            severity: "warning",
            message: format!(
                "The {} edge policy cleared {cleared_land} land pixels to open sea{sank}; land that must reach the edge needs edge.mode \"rim\" or \"wall\"{poles}",
                mode_name(edge.mode)
            ),
            details: Some(json!({ "mode": mode_name(edge.mode), "clearedLandPixels": cleared_land, "sunkFragmentPixels": sunk })),
        });
    }
    EdgeApplication { notes, cleared_land_pixels: cleared_land + sunk, wall }
}

/// `reshapeClearedCoast`: give the new coast a shelf and a coastal land ramp, as the reference
/// interpretation does for its own coast: cleared sea deepens from the shore, and land next to the
/// cut rises from sea level. Cleared pixels away from any coast become the deep sea value.
fn reshape_cleared_coast(kind: &[u8], elevation: &mut [f32], cleared: &[u8], width: usize, height: usize) {
    let total = kind.len();
    let ramp = js_max(4.0, js_round(js_min(width as f64, height as f64) / 120.0));
    let ramp_steps = ramp as i64;
    let mut distance = vec![65535_u16; total];
    let mut queue = vec![0_i32; total];
    let mut head = 0;
    let mut tail = 0;
    for pixel in 0..total {
        if cleared[pixel] != 0 {
            elevation[pixel] = -0.15_f64 as f32;
        }
        if kind[pixel] != LAND {
            continue;
        }
        let x = pixel % width;
        let touches_cleared = (x > 0 && cleared[pixel - 1] == 1 && kind[pixel - 1] == SEA)
            || (x < width - 1 && cleared[pixel + 1] == 1 && kind[pixel + 1] == SEA)
            || (pixel >= width && cleared[pixel - width] == 1 && kind[pixel - width] == SEA)
            || (pixel < total - width && cleared[pixel + width] == 1 && kind[pixel + width] == SEA);
        if touches_cleared {
            distance[pixel] = 0;
            queue[tail] = pixel as i32;
            tail += 1;
        }
    }
    while head < tail {
        let pixel = queue[head] as usize;
        head += 1;
        let next = i64::from(distance[pixel]) + 1;
        if next > ramp_steps {
            continue;
        }
        let x = pixel % width;
        let mut visit = |other: usize| {
            if distance[other] != 65535 {
                return;
            }
            // Land spreads inland; the shelf spreads only over cleared water.
            if kind[other] == LAND || (kind[other] == SEA && cleared[other] == 1) {
                distance[other] = next as u16;
                queue[tail] = other as i32;
                tail += 1;
            }
        };
        if x > 0 {
            visit(pixel - 1);
        }
        if x < width - 1 {
            visit(pixel + 1);
        }
        if pixel >= width {
            visit(pixel - width);
        }
        if pixel < total - width {
            visit(pixel + width);
        }
    }
    for pixel in 0..total {
        let d = distance[pixel];
        if d == 65535 {
            continue;
        }
        let t = js_min(1.0, f64::from(d) / ramp);
        let factor = t * t * (3.0 - 2.0 * t);
        if kind[pixel] == LAND {
            elevation[pixel] = (f64::from(elevation[pixel]) * factor) as f32;
        } else {
            elevation[pixel] = (-0.15 * factor) as f32;
        }
    }
}

/// `smooth`: the clamped cubic smoothstep of `world-edge.ts` (NaN stays NaN, as `Math.min` and
/// `Math.max` leave it).
fn smooth(t: f64) -> f64 {
    let clamped = js_min(1.0, js_max(0.0, t));
    clamped * clamped * (3.0 - 2.0 * clamped)
}

/// `rimHeight`: the rim height for an existing land height at the given strength.
pub fn rim_height(existing: f64, strength: f64) -> f64 {
    if strength <= 0.0 {
        return existing;
    }
    let target = RIM_FOOT_HEIGHT + (RIM_SEAM_HEIGHT - RIM_FOOT_HEIGHT) * strength;
    js_min(255.0, js_round(existing + (target - existing) * strength))
}

/// `edgeWaterDarkness`: darkening of the water colour map toward the deepest tint, 0 to 1: full at
/// the seam, none at the inner edge of the band, and a shorter fade at the poles.
pub fn edge_water_darkness(edge: &EdgeSpec, width: usize, height: usize, x: usize, y: usize) -> f64 {
    if edge.mode == EdgeMode::None {
        return 0.0;
    }
    let side_distance = js_min(x as f64, width as f64 - 1.0 - x as f64);
    let side = if edge.mode == EdgeMode::SeaBand { smooth(1.0 - side_distance / (edge.band_px * 1.2)) } else { 0.0 };
    let pole_distance = js_min(y as f64, height as f64 - 1.0 - y as f64);
    let pole = if edge.polar_px > 0.0 { smooth(1.0 - pole_distance / (edge.polar_px * 1.2)) * 0.8 } else { 0.0 };
    js_max(side, pole)
}

/// The result of `frameBorderPositions`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameBorderPositions {
    pub top: f64,
    pub bottom: f64,
    pub logo_x: f64,
    pub logo_z: f64,
}

/// `frameBorderPositions`: heights and positions of the base map's frame meshes, scaled to the
/// world size.
pub fn frame_border_positions(width: usize, height: usize) -> FrameBorderPositions {
    FrameBorderPositions { top: height as f64 + 142.0, bottom: -140.0, logo_x: js_round(0.5327 * width as f64), logo_z: height as f64 + 82.0 }
}

/// One `type={ ... }` block of `ambient_object.txt`.
fn ambient_block(entity: &str, scale: Option<f64>, name: &str, position: [f64; 3]) -> String {
    let mut lines = vec!["type={".to_owned(), format!("\ttype=\"{entity}\""), "\tuse_animation=no".to_owned()];
    if let Some(scale) = scale {
        lines.push(format!("\tscale={}", crate::positions::to_fixed(scale, 6)));
    }
    lines.push("\talways_visible=yes".to_owned());
    lines.push("\tobject={".to_owned());
    lines.push(format!("\t\tname=\"{name}\""));
    lines.push("\t\tposition={".to_owned());
    lines.push(format!("\t\t\t{} ", position.iter().map(|value| js_number(*value)).collect::<Vec<_>>().join(" ")));
    lines.push("\t\t}".to_owned());
    lines.push("\t\trotation={".to_owned());
    lines.push("\t\t\t0 0 0 ".to_owned());
    lines.push("\t\t}".to_owned());
    lines.push("\t}".to_owned());
    lines.push("}".to_owned());
    lines.join("\n")
}

/// `ambientObjectText`: `ambient_object.txt` with the wind entity and the north, south and logo
/// frame borders. Ambient water objects and the DLC wall mesh of the base map are left out: their
/// positions belong to the base map's geography.
pub fn ambient_object_text(width: usize, height: usize) -> String {
    let frame = frame_border_positions(width, height);
    let blocks = [
        ambient_block("ambient_wind_entity", None, "ambient_wind", [0.0, 0.0, 0.0]),
        ambient_block("frame_border_entity", Some(100.0), "frame_border_entity_top", [0.0, 0.0, frame.top]),
        ambient_block("frame_border_bottom_entity", Some(100.0), "frame_border_bottom_entity_bottom", [0.0, 0.0, frame.bottom]),
        ambient_block("frame_border_logo_entity", Some(300.0), "frame_border_logo_entity_top", [frame.logo_x, -1.0, frame.logo_z]),
    ];
    format!("{}\n", blocks.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::script::with_script;

    fn edge_with(mode: EdgeMode, input: EdgeInput, width: usize, height: usize) -> EdgeSpec {
        resolve_edge(Some(&EdgeInput { mode: Some(mode), ..input }), width, height).unwrap()
    }

    fn spec(mode: EdgeMode, band_px: f64, polar_px: f64, rim_px: f64) -> EdgeSpec {
        EdgeSpec { mode, band_px, polar_px, rim_px, wall_terrain: None }
    }

    // ---- resolving the edge policy ----------------------------------------------------------

    #[test]
    fn keeps_todays_behaviour_without_an_edge_object_and_defaults_to_the_sea_band_with_one() {
        assert_eq!(resolve_edge(None, 1_024, 512).unwrap().mode, EdgeMode::None);
        assert_eq!(resolve_edge(Some(&EdgeInput::default()), 5_120, 2_560).unwrap(), spec(EdgeMode::SeaBand, 205.0, 64.0, 0.0));
        let small = resolve_edge(Some(&EdgeInput::default()), 1_024, 512).unwrap();
        assert_eq!((small.band_px, small.polar_px), (192.0, 64.0));
        let rim = edge_with(EdgeMode::Rim, EdgeInput::default(), 5_120, 2_560);
        assert_eq!((rim.mode, rim.rim_px, rim.band_px), (EdgeMode::Rim, 160.0, 0.0));
        let none = edge_with(EdgeMode::None, EdgeInput { band_px: Some(99.0), ..Default::default() }, 1_024, 512);
        assert_eq!((none.mode, none.band_px), (EdgeMode::None, 0.0));
    }

    #[test]
    fn scales_defaults_down_on_small_worlds_and_rejects_a_band_wider_than_a_quarter() {
        let small = resolve_edge(Some(&EdgeInput::default()), 256, 256).unwrap();
        assert_eq!((small.band_px, small.polar_px), (64.0, 32.0));
        for input in [
            EdgeInput { band_px: Some(257.0), ..Default::default() },
            EdgeInput { mode: Some(EdgeMode::Rim), rim_px: Some(300.0), ..Default::default() },
            EdgeInput { polar_px: Some(200.0), ..Default::default() },
        ] {
            let error = resolve_edge(Some(&input), 1_024, 512).unwrap_err();
            assert!(error.message.contains("quarter"), "{error}");
        }
        let error = resolve_edge(Some(&EdgeInput { band_px: Some(2_000.0), ..Default::default() }), 1_024, 512).unwrap_err();
        assert_eq!(error.code, "MAP_EDGE_BAND_TOO_WIDE");
        assert_eq!(error.details["maximumWidth"], 256);
        assert_eq!(error.details["maximumHeight"], 128);
    }

    #[test]
    fn a_wall_resolves_to_the_rim_width_with_no_sea_band() {
        let edge =
            resolve_edge(Some(&EdgeInput { mode: Some(EdgeMode::Wall), rim_px: Some(48.0), polar_px: Some(0.0), ..Default::default() }), 256, 256).unwrap();
        assert_eq!(edge, spec(EdgeMode::Wall, 0.0, 0.0, 48.0));
        assert_eq!(edge_with(EdgeMode::Wall, EdgeInput::default(), 5_120, 2_560), spec(EdgeMode::Wall, 0.0, 64.0, 48.0));
        let auto = EdgeInput { wall_terrain: Some(WallTerrain::Auto("auto".into())), ..Default::default() };
        assert_eq!(edge_with(EdgeMode::Rim, auto.clone(), 5_120, 2_560).wall_terrain, None);
        assert_eq!(edge_with(EdgeMode::Wall, auto, 5_120, 2_560).wall_terrain, Some(WallTerrain::Auto("auto".into())));
        let error = resolve_edge(Some(&EdgeInput { mode: Some(EdgeMode::Wall), rim_px: Some(100.0), ..Default::default() }), 256, 128).unwrap_err();
        assert_eq!(error.code, "MAP_EDGE_BAND_TOO_WIDE");
    }

    // ---- clearing land from the edge band ---------------------------------------------------

    const WIDTH: usize = 256;
    const HEIGHT: usize = 128;

    fn band_edge() -> EdgeSpec {
        resolve_edge(Some(&EdgeInput { band_px: Some(32.0), polar_px: Some(12.0), ..Default::default() }), WIDTH, HEIGHT).unwrap()
    }

    fn full_land() -> (Vec<u8>, Vec<f32>) {
        (vec![1_u8; WIDTH * HEIGHT], vec![0.2_f32; WIDTH * HEIGHT])
    }

    #[test]
    fn leaves_no_land_closer_to_the_seam_or_poles_than_the_band_with_a_ragged_outline() {
        let edge = band_edge();
        let (mut kind, mut elevation) = full_land();
        let result = apply_edge_policy(&mut kind, &mut elevation, WIDTH, HEIGHT, &edge, 7.0, 40.0);
        assert!(result.cleared_land_pixels > 0);
        let band = edge.band_px as usize;
        let polar = edge.polar_px as usize;
        let mut first_land = Vec::new();
        for y in 0..HEIGHT {
            for x in 0..band {
                assert_eq!(kind[y * WIDTH + x], 0);
            }
            for x in WIDTH - band..WIDTH {
                assert_eq!(kind[y * WIDTH + x], 0);
            }
            first_land.push(kind[y * WIDTH..y * WIDTH + WIDTH].iter().position(|&value| value == 1));
        }
        for x in 0..WIDTH {
            for y in 0..polar {
                assert_eq!(kind[y * WIDTH + x], 0);
            }
            for y in HEIGHT - polar..HEIGHT {
                assert_eq!(kind[y * WIDTH + x], 0);
            }
        }
        // The outline is not a ruled line: the cleared depth varies between rows.
        let inland: Vec<usize> = first_land.into_iter().flatten().collect();
        let distinct: std::collections::BTreeSet<usize> = inland.iter().copied().collect();
        assert!(distinct.len() > 3);
        assert!(*inland.iter().min().unwrap() >= band);
    }

    #[test]
    fn reports_what_it_cleared_and_sinks_fragments_it_detached() {
        let edge = band_edge();
        let (mut kind, mut elevation) = full_land();
        // A thin land bridge inside the band joins a small island to the main land.
        kind.fill(0);
        for y in 40..90 {
            for x in 100..200 {
                kind[y * WIDTH + x] = 1;
            }
        }
        for y in 60..64 {
            for x in 2..100 {
                kind[y * WIDTH + x] = 1;
            }
        }
        for y in 55..70 {
            for x in 2..12 {
                kind[y * WIDTH + x] = 1;
            }
        }
        elevation.fill(0.1);
        let result = apply_edge_policy(&mut kind, &mut elevation, WIDTH, HEIGHT, &edge, 7.0, 4_000.0);
        assert_eq!(result.notes.len(), 1);
        assert_eq!((result.notes[0].code.as_str(), result.notes[0].severity), ("MAP_EDGE_LAND_CLEARED", "warning"));
        assert_eq!(result.notes[0].details.as_ref().unwrap()["mode"], "sea-band");
        assert_eq!(kind[62 * WIDTH + 5], 0);
        // Land that was never connected to the edge is untouched.
        assert_eq!(kind[60 * WIDTH + 150], 1);
    }

    #[test]
    fn gives_the_new_coast_a_shelf_and_ramps_land_up_from_sea_level() {
        let edge = band_edge();
        let (mut kind, mut elevation) = full_land();
        apply_edge_policy(&mut kind, &mut elevation, WIDTH, HEIGHT, &edge, 7.0, 40.0);
        for y in 0..HEIGHT {
            assert!((f64::from(elevation[y * WIDTH]) + 0.15).abs() < 5e-6);
        }
        // A land pixel next to the cut sits at sea level; inland it recovers.
        let row = 64;
        let coast = kind[row * WIDTH..row * WIDTH + WIDTH].iter().position(|&value| value == 1).unwrap();
        assert!(elevation[row * WIDTH + coast] < 0.02);
        assert!(elevation[row * WIDTH + coast + 40] > 0.15);
    }

    #[test]
    fn is_deterministic_and_a_no_op_for_mode_none() {
        let edge = band_edge();
        let (mut a_kind, mut a_elevation) = full_land();
        let (mut b_kind, mut b_elevation) = full_land();
        apply_edge_policy(&mut a_kind, &mut a_elevation, WIDTH, HEIGHT, &edge, 7.0, 40.0);
        apply_edge_policy(&mut b_kind, &mut b_elevation, WIDTH, HEIGHT, &edge, 7.0, 40.0);
        assert_eq!(a_kind, b_kind);
        assert_eq!(a_elevation, b_elevation);
        let (mut kind, mut elevation) = full_land();
        let none = apply_edge_policy(&mut kind, &mut elevation, WIDTH, HEIGHT, &resolve_edge(None, WIDTH, HEIGHT).unwrap(), 7.0, 40.0);
        assert_eq!(none, EdgeApplication { notes: Vec::new(), cleared_land_pixels: 0, wall: None });
        assert!(kind.iter().all(|&value| value == 1));
    }

    #[test]
    fn a_wall_fills_its_band_with_land_over_the_full_height_and_reports_the_water() {
        let edge = spec(EdgeMode::Wall, 0.0, 0.0, 48.0);
        let mut kind = vec![0_u8; WIDTH * HEIGHT];
        let mut elevation = vec![-0.1_f32; WIDTH * HEIGHT];
        let result = apply_edge_policy(&mut kind, &mut elevation, WIDTH, HEIGHT, &edge, 7.0, 40.0);
        let wall = result.wall.as_ref().expect("a wall");
        for y in 0..HEIGHT {
            assert_eq!((kind[y * WIDTH], kind[y * WIDTH + WIDTH - 1]), (LAND, LAND));
            assert_eq!((wall[y * WIDTH], wall[y * WIDTH + WIDTH - 1]), (1, 1));
        }
        let filled = result.notes.iter().find(|note| note.code == "MAP_EDGE_WALL_FILLED").expect("the fill note");
        assert!(filled.details.as_ref().unwrap()["filledWaterPixels"].as_u64().unwrap() > (HEIGHT * 2 * 28) as u64);
        assert!(elevation[0] >= 0.05);
        // The inner side of the wall is ragged and never wider than the band.
        let widest = (0..HEIGHT).map(|y| wall[y * WIDTH..y * WIDTH + WIDTH].iter().filter(|&&value| value == 1).count()).max().unwrap();
        assert!(widest <= 2 * 48);
    }

    // ---- features in the band ---------------------------------------------------------------

    fn feature(name: &str, x: f64, y: f64, kind: &str) -> EdgeFeature {
        EdgeFeature { name: name.into(), x, y, kind: kind.into() }
    }

    #[test]
    fn refuses_a_city_in_the_band_and_names_it() {
        let edge = band_edge();
        let error =
            assert_features_outside_band(&edge, 256, 128, &[feature("Westhaven", 10.0, 60.0, "city"), feature("Inland", 120.0, 60.0, "city")]).unwrap_err();
        assert!(error.message.contains("Westhaven"));
        assert!(error.message.starts_with("1 named feature(s) stand inside the world edge band, where land is cleared: Westhaven (10, 60). Move them inland"));
        let error = assert_features_outside_band(&edge, 256, 128, &[feature("Polarport", 100.0, 3.0, "city")]).unwrap_err();
        assert_eq!(error.code, "MAP_EDGE_FEATURE_IN_BAND");
        assert_eq!(error.details["features"][0], json!({ "name": "Polarport", "x": 100, "y": 3, "kind": "city" }));
        assert!(error.details.get("rimPx").is_none());
    }

    #[test]
    fn allows_sea_names_in_the_band_and_everything_for_mode_none() {
        assert!(assert_features_outside_band(&band_edge(), 256, 128, &[feature("Edge Sea", 4.0, 4.0, "sea")]).is_ok());
        assert!(assert_features_outside_band(&resolve_edge(None, 256, 128).unwrap(), 256, 128, &[feature("Anywhere", 0.0, 0.0, "city")]).is_ok());
    }

    #[test]
    fn a_wall_refuses_a_city_in_the_wall_and_reports_the_rim_width() {
        let wall = spec(EdgeMode::Wall, 0.0, 0.0, 48.0);
        let error = assert_features_outside_band(&wall, 256, 256, &[feature("Wallhold", 20.0, 100.0, "city")]).unwrap_err();
        assert_eq!(error.details["rimPx"], 48);
        // Land may reach the poles when polarPx is 0, and the rim mode clears only the poles.
        assert!(assert_features_outside_band(&wall, 256, 256, &[feature("Pole", 120.0, 2.0, "city")]).is_ok());
        let rim = spec(EdgeMode::Rim, 0.0, 12.0, 48.0);
        assert!(assert_features_outside_band(&rim, 256, 256, &[feature("Seam", 2.0, 100.0, "city")]).is_ok());
    }

    // ---- the frame borders ------------------------------------------------------------------

    #[test]
    fn scales_the_base_maps_positions_to_the_world_size_and_parses_as_clausewitz_script() {
        assert_eq!(frame_border_positions(5_632, 2_048), FrameBorderPositions { top: 2_190.0, bottom: -140.0, logo_x: 3_000.0, logo_z: 2_130.0 });
        let other = frame_border_positions(5_120, 2_560);
        assert_eq!((other.top, other.bottom, other.logo_z), (2_702.0, -140.0, 2_642.0));
        let text = ambient_object_text(5_120, 2_560);
        let diagnostics = with_script(text.as_bytes(), "ambient_object.txt", |script| script.diagnostics().len());
        assert_eq!(diagnostics, 0);
        assert!(text.contains("0 0 2702"));
        assert!(text.contains("0 0 -140"));
        assert_eq!(text.lines().filter(|line| line.starts_with("type={")).count(), 4);
        assert!(!text.contains("ambient_water"));
        assert_eq!(ambient_object_text(5_120, 2_560), text);
        assert!(text.contains("\tscale=100.000000\n"));
        assert!(text.contains("\t\t\t3000 -1 2642 \n"));
        assert!(text.ends_with("}\n"));
    }

    // ---- the strength and height curves ----------------------------------------------------

    #[test]
    fn shapes_the_strength_and_height_curves() {
        let edge = resolve_edge(Some(&EdgeInput { mode: Some(EdgeMode::Rim), rim_px: Some(48.0), ..Default::default() }), 256, 256).unwrap();
        assert_eq!(rim_strength(&edge, 256, 0), 1.0);
        assert_eq!(rim_strength(&edge, 256, 48), 0.0);
        assert_eq!(rim_strength(&edge, 256, 128), 0.0);
        assert_eq!(rim_strength(&resolve_edge(Some(&EdgeInput::default()), 256, 256).unwrap(), 256, 0), 0.0);
        assert_eq!(rim_height(100.0, 0.0), 100.0);
        assert_eq!(rim_height(100.0, 1.0), 230.0);
        assert_eq!(edge_water_darkness(&resolve_edge(None, 256, 256).unwrap(), 256, 256, 0, 0), 0.0);
        // Full darkness at the seam of the sea band, none at its inner edge.
        let band = resolve_edge(Some(&EdgeInput::default()), 256, 256).unwrap();
        assert_eq!(edge_water_darkness(&band, 256, 256, 0, 128), 1.0);
        assert_eq!(edge_water_darkness(&band, 256, 256, 128, 128), 0.0);
    }

    #[test]
    fn a_zero_width_sea_band_leaves_the_seam_column_undefined_like_javascript() {
        let edge = spec(EdgeMode::SeaBand, 0.0, 0.0, 0.0);
        assert!(edge_water_darkness(&edge, 256, 256, 0, 128).is_nan());
        assert_eq!(edge_water_darkness(&edge, 256, 256, 5, 128), 0.0);
    }

    // ---- the look of the wall ----------------------------------------------------------------

    #[test]
    fn smooths_the_look_along_the_edge_and_lets_segments_win() {
        let mut wall = vec![0_u8; 8 * 64];
        for y in 0..64 {
            wall[y * 8] = 1;
        }
        let edge = spec(EdgeMode::Wall, 0.0, 0.0, 16.0);
        // Desert land beyond the west wall, except one stray forest row.
        let land_kind = |pixel: usize| (pixel % 8 == 1).then_some(if pixel == 30 * 8 + 1 { WallTerrainKind::Forest } else { WallTerrainKind::Desert });
        let (west, east) = wall_row_kinds(&edge, 8, 64, &wall, &land_kind);
        assert!(west.iter().all(|&kind| kind == WallTerrainKind::Desert));
        assert_eq!(east.len(), 64);
        let segmented = EdgeSpec { wall_terrain: Some(WallTerrain::Segments(vec![WallSegment { y0: 60.0, y1: 400.0, kind: WallTerrainKind::Marsh }])), ..edge };
        let (west, _) = wall_row_kinds(&segmented, 8, 64, &wall, &|_| None);
        assert_eq!(west[0], WallTerrainKind::Snow);
        assert_eq!(west[32], WallTerrainKind::Mountain);
        assert_eq!(&west[60..], &[WallTerrainKind::Marsh; 4]);
    }
}
