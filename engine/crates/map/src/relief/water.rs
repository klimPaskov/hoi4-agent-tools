//! Ported from `src/hoi4_agent_tools/map/water.ts (lakeHeight, landDistanceField use, waterColourLevel)`:
//! all of it (`waterAlpha`, `lakeHeight`, `landDistanceField`, `normalizeLakes`, `waterColourLevel`
//! and their constants and types). `landDistanceField` reuses
//! `crate::validate::appearance::land_distance_field`.
//!
//! Lake and water conventions (ADR 0053). The engine draws a water layer everywhere with an alpha
//! that depends on the heightmap, so what a lake looks like is decided by its height, not by its
//! province type alone. These functions are shared by the generator and the validators.

// The clamps mirror the TS comparisons and `Math.min`/`Math.max` one for one: `f64::clamp`
// panics when the bounds cross, which the TS expressions tolerate.
#![allow(clippy::manual_clamp)]

use serde::{Deserialize, Serialize};

use super::math::js_round;
use super::noise::fractal;

const SEA: u8 = 0;
const LAND: u8 = 1;
const LAKE: u8 = 2;

/// Engine constant: the water surface is a plane at 9.5 world units, heightmap value 95.
pub const WATER_SURFACE_HEIGHT: f64 = 95.0;
/// Height of sea and lake interiors in the base game (99.995% of its sea pixels).
pub const WATER_INTERIOR_HEIGHT: f64 = 89.0;
/// Largest height at which the water layer is fully opaque.
pub const WATER_OPAQUE_HEIGHT: f64 = 91.0;
/// Lowest height of land; coasts rise to this value.
pub const LAND_MINIMUM_HEIGHT: f64 = 96.0;
/// Heights of lake pixels at distance 1, 2, ... from the shore; deeper pixels use the interior
/// height. Only the shore ring is translucent, so the lake reads as open water, not as specks.
pub const LAKE_BANK_HEIGHTS: [f64; 2] = [93.0, 91.0];
/// A lake pixel within this distance of land may stand above `WATER_OPAQUE_HEIGHT` (up to 95).
pub const LAKE_BANK_ALLOWANCE_PX: u8 = 3;
pub const LAKE_BANK_MAXIMUM_HEIGHT: f64 = 95.0;
/// Enclosed water below this size is not a lake; it becomes land.
pub const LAKE_MINIMUM_PIXELS: usize = 60;

/// Opacity of the water layer at a heightmap value: `1 - saturate((h / 95.7 - 0.954) * 25)`, as
/// `pdxwater.shader` computes it (on a 3 x 3 average of the heightmap, which this ignores).
pub fn water_alpha(height: f64) -> f64 {
    let t = (height / 95.7 - 0.954) * 25.0;
    1.0 - f64::min(1.0, f64::max(0.0, t))
}

/// Height of a lake pixel `distance` pixels from the nearest land (1 is adjacent to land).
pub fn lake_height(distance: f64) -> f64 {
    if distance >= 1.0 && distance <= LAKE_BANK_HEIGHTS.len() as f64 {
        // `LAKE_BANK_HEIGHTS[distance - 1]`: a fractional distance indexes nothing in TS.
        if distance.fract() == 0.0 {
            return LAKE_BANK_HEIGHTS[distance as usize - 1];
        }
        return f64::NAN;
    }
    WATER_INTERIOR_HEIGHT
}

/// Four-neighbour distance from the nearest land pixel through water: 0 on land, 1 for water
/// next to land, capped at `limit` (TS default 255). Pixels the search does not reach hold `limit`.
pub fn land_distance_field(kind: &[u8], width: usize, height: usize, limit: u8) -> Vec<u8> {
    crate::validate::appearance::land_distance_field(kind, width, height, limit)
}

/// `LakeNote.code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LakeNoteCode {
    #[serde(rename = "MAP_LAKE_TOO_SMALL")]
    MapLakeTooSmall,
    #[serde(rename = "MAP_LAKE_CONNECTED_TO_SEA")]
    MapLakeConnectedToSea,
}

impl LakeNoteCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MapLakeTooSmall => "MAP_LAKE_TOO_SMALL",
            Self::MapLakeConnectedToSea => "MAP_LAKE_CONNECTED_TO_SEA",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LakeNote {
    pub code: LakeNoteCode,
    pub message: String,
    pub pixels: usize,
    /// A pixel of the affected water body.
    pub x: usize,
    pub y: usize,
}

/// Enforce the lake rules on a raster of 0 sea, 1 land and 2 lake (modified in place, with the
/// matching elevation values): lake water that touches the open sea is sea, and enclosed water
/// below `minimum_pixels` (TS default `LAKE_MINIMUM_PIXELS`) is land. Every change is reported.
pub fn normalize_lakes(kind: &mut [u8], elevation: &mut [f32], width: usize, height: usize, minimum_pixels: usize) -> Vec<LakeNote> {
    let total = width * height;
    let mut notes = Vec::new();
    let mut seen = vec![false; total];
    let mut queue = vec![0_usize; total];
    for start in 0..total {
        if kind[start] != LAKE || seen[start] {
            continue;
        }
        let mut head = 0;
        let mut tail = 0;
        let mut sea = false;
        queue[tail] = start;
        tail += 1;
        seen[start] = true;
        while head < tail {
            let pixel = queue[head];
            head += 1;
            let x = pixel % width;
            let mut visit = |other: usize| {
                if kind[other] == SEA {
                    sea = true;
                } else if kind[other] == LAKE && !seen[other] {
                    seen[other] = true;
                    queue[tail] = other;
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
            if pixel + width < total {
                visit(pixel + width);
            }
        }
        if !sea && tail >= minimum_pixels {
            continue;
        }
        let to_sea = sea;
        for &pixel in &queue[..tail] {
            kind[pixel] = if to_sea { SEA } else { LAND };
            elevation[pixel] = if to_sea { -0.15 } else { 0.02 };
        }
        let x = start % width;
        notes.push(LakeNote {
            code: if to_sea { LakeNoteCode::MapLakeConnectedToSea } else { LakeNoteCode::MapLakeTooSmall },
            message: if to_sea {
                format!("Lake water of {tail} pixels touches the open sea and was written as sea")
            } else {
                format!("Enclosed water of {tail} pixels is below the {minimum_pixels} pixel lake floor and was written as land")
            },
            pixels: tail,
            x,
            y: (start - x) / width,
        });
    }
    notes
}

type Curve = [(f64, f64, f64, f64)];

/// Sea tint by distance from land in vanilla-map pixels, fitted to the base game's water colour
/// map: bright over the shelf, falling to a dark deep blue (measured means 59,102,138 at the
/// coast, 83,130,175 at 5 to 10 pixels, 34,57,78 beyond 160).
const SEA_CURVE: [(f64, f64, f64, f64); 8] = [
    (0.0, 59.0, 102.0, 138.0),
    (3.0, 73.0, 120.0, 161.0),
    (7.0, 83.0, 130.0, 175.0),
    (15.0, 69.0, 111.0, 153.0),
    (30.0, 57.0, 92.0, 130.0),
    (60.0, 45.0, 74.0, 106.0),
    (120.0, 36.0, 60.0, 86.0),
    (200.0, 34.0, 57.0, 78.0),
];
const LAKE_INTERIOR_TINT: [f64; 3] = [58.0, 102.0, 147.0];
const LAKE_SHORE_TINT: [f64; 3] = [78.0, 128.0, 168.0];
const DEEPEST_TINT: [f64; 3] = [26.0, 43.0, 59.0];
const VANILLA_MAP_WIDTH: f64 = 5632.0;

fn curve_at(curve: &Curve, distance: f64) -> [f64; 3] {
    let first = curve[0];
    if distance <= first.0 {
        return [first.1, first.2, first.3];
    }
    for index in 1..curve.len() {
        let upper = curve[index];
        if distance <= upper.0 {
            let lower = curve[index - 1];
            let t = (distance - lower.0) / (upper.0 - lower.0);
            return [lower.1 + (upper.1 - lower.1) * t, lower.2 + (upper.2 - lower.2) * t, lower.3 + (upper.3 - lower.3) * t];
        }
    }
    let last = curve[curve.len() - 1];
    [last.1, last.2, last.3]
}

pub struct WaterColourInput<'a> {
    pub width: usize,
    pub height: usize,
    /// 0 sea, 1 land, 2 lake.
    pub kind: &'a [u8],
    /// Output of `land_distance_field`.
    pub land_distance: &'a [u8],
    pub seed: f64,
    /// Darkening toward the deepest tint, 0 to 1, at a full-resolution pixel; the world edge band
    /// (ADR 0061) uses it so the seam shows no shelf.
    pub darken: Option<&'a dyn Fn(usize, usize) -> f64>,
}

/// `Math.min(255, Math.max(0, Math.round(v)))` stored into a `Uint8Array`.
fn colour_byte(value: f64) -> u8 {
    let rounded = f64::min(255.0, f64::max(0.0, js_round(value)));
    // NaN survives `Math.min`/`Math.max` and stores as 0.
    if rounded.is_nan() { 0 } else { rounded as u8 }
}

/// One level of the water colour map as BGRA bytes (alpha 255), sampling the full-resolution
/// rasters every `2 ** (level + 1)` pixels. Pure arithmetic plus value noise: platform-stable.
///
/// `width / factor` is a float in TS and sizes a `Uint8Array` that must be whole; the map sizes
/// the writer accepts are multiples of every factor used, so the division is exact here too.
pub fn water_colour_level(input: &WaterColourInput, level: u32) -> Vec<u8> {
    let WaterColourInput { width, height, kind, land_distance, .. } = *input;
    let factor = 1_usize << (level + 1);
    let level_width = width / factor;
    let level_height = height / factor;
    let scale = f64::min(1.5, f64::max(0.35, width as f64 / VANILLA_MAP_WIDTH));
    let patch = f64::max(48.0, width as f64 / 9.0);
    let mut output = vec![0_u8; level_width * level_height * 4];
    for y in 0..level_height {
        for x in 0..level_width {
            let sx = x * factor;
            let sy = y * factor;
            let pixel = sy * width + sx;
            let distance = f64::from(land_distance[pixel]);
            let (mut r, mut g, mut b);
            let noise = fractal(input.seed + 3571.0, sx as f64, sy as f64, patch, 3) - 0.5;
            if kind[pixel] == LAKE {
                let t = f64::min(1.0, f64::max(0.0, (distance - 1.0) / 7.0));
                let variation = 1.0 + noise * 0.3;
                r = (LAKE_SHORE_TINT[0] + (LAKE_INTERIOR_TINT[0] - LAKE_SHORE_TINT[0]) * t) * variation;
                g = (LAKE_SHORE_TINT[1] + (LAKE_INTERIOR_TINT[1] - LAKE_SHORE_TINT[1]) * t) * variation;
                b = (LAKE_SHORE_TINT[2] + (LAKE_INTERIOR_TINT[2] - LAKE_SHORE_TINT[2]) * t) * variation;
            } else {
                let [cr, cg, cb] = curve_at(&SEA_CURVE, distance / scale);
                // Open water varies in large patches; the shelf stays calmer.
                let strength = 0.25 + 0.75 * f64::min(1.0, distance / (60.0 * scale));
                let variation = f64::min(1.5, f64::max(0.6, 1.0 + noise * 2.0 * strength));
                r = cr * variation;
                g = cg * variation;
                b = cb * variation;
            }
            let darkness = input.darken.map_or(0.0, |darken| darken(sx, sy));
            if darkness > 0.0 {
                r += (DEEPEST_TINT[0] - r) * darkness;
                g += (DEEPEST_TINT[1] - g) * darkness;
                b += (DEEPEST_TINT[2] - b) * darkness;
            }
            let offset = (y * level_width + x) * 4;
            output[offset] = colour_byte(b);
            output[offset + 1] = colour_byte(g);
            output[offset + 2] = colour_byte(r);
            output[offset + 3] = 255;
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_and_lake_heights() {
        assert_eq!(water_alpha(89.0), 1.0);
        assert_eq!(water_alpha(96.0), 0.0);
        assert!(water_alpha(92.5) > 0.0 && water_alpha(92.5) < 1.0);
        assert_eq!(lake_height(0.0), WATER_INTERIOR_HEIGHT);
        assert_eq!(lake_height(1.0), 93.0);
        assert_eq!(lake_height(2.0), 91.0);
        assert_eq!(lake_height(3.0), 89.0);
        assert_eq!(lake_height(255.0), 89.0);
    }

    #[test]
    fn land_distance_counts_steps_through_water() {
        // land, water, water, water, land on one row.
        let kind = [LAND, SEA, LAKE, SEA, SEA];
        assert_eq!(land_distance_field(&kind, 5, 1, 255), vec![0, 1, 2, 3, 4]);
        assert_eq!(land_distance_field(&kind, 5, 1, 3), vec![0, 1, 2, 3, 3]);
        assert_eq!(land_distance_field(&[SEA, SEA], 2, 1, 255), vec![255, 255]);
    }

    #[test]
    fn lakes_touching_the_sea_become_sea_and_small_ones_land() {
        // Row 0: sea lake lake land; row 1: land land land land lake lake... (5 x 2)
        let width = 5;
        let mut kind = vec![SEA, LAKE, LAKE, LAND, LAKE, LAND, LAND, LAND, LAND, LAKE];
        let mut elevation = vec![0.5_f32; 10];
        let notes = normalize_lakes(&mut kind, &mut elevation, width, 2, 2);
        assert_eq!(kind, vec![SEA, SEA, SEA, LAND, LAKE, LAND, LAND, LAND, LAND, LAKE]);
        assert_eq!(elevation[1], -0.15);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].code, LakeNoteCode::MapLakeConnectedToSea);
        assert_eq!((notes[0].pixels, notes[0].x, notes[0].y), (2, 1, 0));
        let notes = normalize_lakes(&mut kind, &mut elevation, width, 2, LAKE_MINIMUM_PIXELS);
        assert_eq!(notes[0].code, LakeNoteCode::MapLakeTooSmall);
        assert_eq!(notes[0].message, "Enclosed water of 2 pixels is below the 60 pixel lake floor and was written as land");
        assert_eq!(kind[4], LAND);
        assert_eq!(elevation[9], 0.02);
    }

    #[test]
    fn colour_level_is_bgra_with_the_shelf_tint() {
        let width = 8;
        let height = 4;
        let kind = vec![SEA; width * height];
        let distance = vec![0_u8; width * height];
        let input = WaterColourInput { width, height, kind: &kind, land_distance: &distance, seed: 1.0, darken: None };
        let level = water_colour_level(&input, 0);
        assert_eq!(level.len(), 4 * 2 * 4);
        assert!(level.chunks(4).all(|pixel| pixel[3] == 255));
        // At distance 0 the variation stays within 1 +- 0.25 of the coast tint 59,102,138.
        assert!((103..=173).contains(&level[0]));
        let dark = |_: usize, _: usize| 1.0;
        let input = WaterColourInput { darken: Some(&dark), ..input };
        assert_eq!(&water_colour_level(&input, 1)[0..4], &[59, 43, 26, 255]);
        assert_eq!(colour_byte(f64::NAN), 0);
        assert_eq!(colour_byte(254.5), 255);
    }
}
