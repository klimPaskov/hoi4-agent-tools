//! Ported from `src/hoi4_agent_tools/map/relief/full-resolution.ts`.
//!
//! Full-resolution height field (ADR 0056): the macro relief upsampled bilinearly with the macro
//! kind as a mask, plus fractal and ridged detail weighted by the mountain footprint, plus the coast
//! ramp. Heights stay floating point until the very end, so shading never terraces.
//!
//! This stage reads the macro relief through `MacroReliefView` (borrowed slices of the fields it
//! reads); `MacroRelief::view` in `macro_relief` builds one from a synthesised relief.

use super::geography::{RasterGrid, row_strips};
use super::grid::LAND;
use super::macro_relief::LAND_FLOOR;
use super::math::{clamp, fractal2, lerp, ridged2, smoothstep};

/// Length of the coast ramp, in pixels: land stands at the floor at the shore and free of it from here.
pub const COAST_RAMP_PIXELS: u32 = 6;

/// How far inland, in pixels, the coast still limits the height: beyond it the coast has no effect.
/// Land rises at most `COAST_RISE_PER_PIXEL` per pixel of distance from the shore inside it, so a
/// high table meeting the sea eases down to the shore instead of standing as a cliff (issue 264).
pub const COAST_EASE_PIXELS: u32 = 48;
/// Most a coast rises per pixel inland, in map height values, unless a cliff plateau asks for more.
pub const COAST_RISE_PER_PIXEL: f64 = 3.5;
/// Width of the soft minimum that joins the coast limit to the land's own height.
const COAST_EASE_SOFTNESS: f64 = 18.0;

/// Smooth minimum of `a` and `b`: equal to the smaller one when they differ by `k` or more, and
/// rounded within `k` of each other. Plain arithmetic, so it gives the same bits as the TS.
pub fn soft_min(a: f64, b: f64, k: f64) -> f64 {
    let d = (a - b).abs();
    if d >= k {
        return f64::min(a, b);
    }
    let t = (k - d) / k;
    f64::min(a, b) - t * t * k * 0.25
}

/// Straight-line distance of land pixels from the nearest pixel that is not land, between pixel
/// centres: 1 for land next to water, up to `limit`; 0 for water and for land farther than `limit`.
/// The coast limit uses it instead of the four-neighbour distance, whose steps along a jagged shore
/// would carry inland as stripes (issue 264). Integer squares and one square root, so it gives the
/// same bits as the TS. The map edge does not count as water.
pub fn coast_distance(kind: &[u8], width: usize, height: usize, limit: u32) -> Vec<f64> {
    let cap = i64::from(limit) + 1;
    let limit = i64::from(limit);
    // Vertical distance to the nearest non-land pixel of the same column, capped.
    let mut column = vec![cap; width * height];
    for x in 0..width {
        let mut run = cap;
        for y in 0..height {
            let pixel = y * width + x;
            run = if kind[pixel] != LAND { 0 } else { (run + 1).min(cap) };
            column[pixel] = run;
        }
        run = cap;
        for y in (0..height).rev() {
            let pixel = y * width + x;
            run = if kind[pixel] != LAND { 0 } else { (run + 1).min(cap) };
            if run < column[pixel] {
                column[pixel] = run;
            }
        }
    }
    let mut out = vec![0.0_f64; width * height];
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            if kind[row + x] != LAND {
                continue;
            }
            let own = column[row + x];
            let mut best = own * own;
            let mut dx: i64 = 1;
            while dx <= limit && dx * dx < best {
                let ix = x as i64;
                if ix - dx >= 0 {
                    let g = column[row + (ix - dx) as usize];
                    best = best.min(g * g + dx * dx);
                }
                if ix + dx < width as i64 {
                    let g = column[row + (ix + dx) as usize];
                    best = best.min(g * g + dx * dx);
                }
                dx += 1;
            }
            if best <= limit * limit {
                out[row + x] = (best as f64).sqrt();
            }
        }
    }
    out
}

/// The coast distance softened by two passes of a 5 x 5 box mean, so the pixel steps of the shore do
/// not print as stripes on the slope (issue 264). Water counts as 0 and land farther than `limit`
/// as `limit + 1`; the result is that value for every pixel. Fixed summation order, so it gives the
/// same bits as the TS.
pub fn soft_coast_distance(kind: &[u8], distance: &[f64], width: usize, height: usize, limit: u32) -> Vec<f64> {
    let cap = f64::from(limit) + 1.0;
    let mut field: Vec<f64> = (0..width * height)
        .map(|pixel| {
            if kind[pixel] != LAND {
                0.0
            } else if distance[pixel] > 0.0 {
                distance[pixel]
            } else {
                cap
            }
        })
        .collect();
    for _ in 0..2 {
        let mut across = vec![0.0_f64; width * height];
        for y in 0..height {
            for x in 0..width {
                let mut sum = 0.0;
                for d in -2_i64..=2 {
                    let sx = (x as i64 + d).clamp(0, width as i64 - 1) as usize;
                    sum += field[y * width + sx];
                }
                across[y * width + x] = sum / 5.0;
            }
        }
        let mut down = vec![0.0_f64; width * height];
        for y in 0..height {
            for x in 0..width {
                let mut sum = 0.0;
                for d in -2_i64..=2 {
                    let sy = (y as i64 + d).clamp(0, height as i64 - 1) as usize;
                    sum += across[sy * width + x];
                }
                down[y * width + x] = sum / 5.0;
            }
        }
        field = down;
    }
    field
}

/// Four-neighbour distance of land pixels from the nearest water pixel: 1 for land next to water,
/// up to `limit`; 0 for water and for land farther than `limit`.
pub fn land_edge_distance(kind: &[u8], width: usize, height: usize, limit: u32) -> Vec<u8> {
    let total = width * height;
    let mut distance = vec![0_u8; total];
    let mut queue = vec![0_usize; total];
    let mut head = 0;
    let mut tail = 0;
    for pixel in 0..total {
        if kind[pixel] != LAND {
            continue;
        }
        let x = pixel % width;
        let touches_water = (x > 0 && kind[pixel - 1] != LAND)
            || (x < width - 1 && kind[pixel + 1] != LAND)
            || (pixel >= width && kind[pixel - width] != LAND)
            || (pixel + width < total && kind[pixel + width] != LAND);
        if touches_water {
            distance[pixel] = 1;
            queue[tail] = pixel;
            tail += 1;
        }
    }
    while head < tail {
        let pixel = queue[head];
        head += 1;
        let next = u32::from(distance[pixel]) + 1;
        if next > limit {
            continue;
        }
        let x = pixel % width;
        let mut visit = |other: usize| {
            if kind[other] == LAND && distance[other] == 0 {
                // A `Uint8Array` store: wraps above 255 as TS does.
                distance[other] = next as u8;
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
    distance
}

/// The fields of a `MacroRelief` this stage reads.
#[derive(Debug, Clone, Copy)]
pub struct MacroReliefView<'a> {
    /// Macro grid size: half the map.
    pub width: usize,
    pub height: usize,
    /// 0 sea, 1 land, 2 lake, majority of the four map pixels of a cell.
    pub kind: &'a [u8],
    /// Final macro height of land cells (map values); 0 on water.
    pub heights: &'a [f32],
    /// 0 to 1: how much a cell belongs to a mountain, volcano or plateau edge.
    pub footprint: &'a [f32],
    /// 1 on the land cells of a cliff-edged plateau, where the coast may rise as a cliff.
    pub coast_cliff: Option<&'a [u8]>,
    /// 0 to 1: how much a cell belongs to a range or volcano body; the coast ease keeps it.
    pub range_footprint: Option<&'a [f32]>,
}

/// The TS `signal` field is dropped: the engine has its own cancellation. TS names the first
/// field `macro`, a reserved word here.
#[derive(Debug, Clone, Copy)]
pub struct FullResolutionInput<'a> {
    pub macro_relief: MacroReliefView<'a>,
    /// Full-resolution kind.
    pub kind: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub seed: f64,
    /// 0 to 1.
    pub detail: f64,
}

/// Float heights of land at full resolution, in map values. Water pixels hold 0: their heights are
/// a function of the distance to land and are written when the field is quantised.
pub fn build_full_resolution_heights(input: &FullResolutionInput) -> Vec<f32> {
    let FullResolutionInput { macro_relief, kind, width, height, seed, .. } = *input;
    let mw = macro_relief.width;
    let mh = macro_relief.height;
    let mut out = vec![0.0_f32; width * height];
    let edge = land_edge_distance(kind, width, height, COAST_RAMP_PIXELS);
    let ease = soft_coast_distance(kind, &coast_distance(kind, width, height, COAST_EASE_PIXELS), width, height, COAST_EASE_PIXELS);
    let coast_cliff = macro_relief.coast_cliff;
    let range_footprint = macro_relief.range_footprint;
    let wavelength = f64::max(12.0, 0.0046 * width as f64);
    let broad = f64::max(24.0, 0.0125 * width as f64);
    let detail_amplitude = 0.4 + 1.2 * input.detail;
    let heights = macro_relief.heights;
    let macro_kind = macro_relief.kind;
    let footprints = macro_relief.footprint;
    for strip in row_strips(RasterGrid { width, height }, 64) {
        for y in strip.y0..strip.y1 {
            let v = (y as f64 - 0.5) / 2.0;
            let vy0 = clamp(v.floor(), 0.0, mh as f64 - 1.0);
            let vy1 = if vy0 + 1.0 < mh as f64 { vy0 + 1.0 } else { vy0 };
            let ty = clamp(v - vy0, 0.0, 1.0);
            let (vy0, vy1) = (vy0 as usize, vy1 as usize);
            for x in 0..width {
                let pixel = y * width + x;
                if kind[pixel] != LAND {
                    continue;
                }
                let u = (x as f64 - 0.5) / 2.0;
                let ux0 = clamp(u.floor(), 0.0, mw as f64 - 1.0);
                let ux1 = if ux0 + 1.0 < mw as f64 { ux0 + 1.0 } else { ux0 };
                let tx = clamp(u - ux0, 0.0, 1.0);
                let (ux0, ux1) = (ux0 as usize, ux1 as usize);
                // Masked bilinear: only land cells contribute, so the coast does not sag to zero.
                let i00 = vy0 * mw + ux0;
                let i10 = vy0 * mw + ux1;
                let i01 = vy1 * mw + ux0;
                let i11 = vy1 * mw + ux1;
                let w00 = if macro_kind[i00] == LAND { (1.0 - tx) * (1.0 - ty) } else { 0.0 };
                let w10 = if macro_kind[i10] == LAND { tx * (1.0 - ty) } else { 0.0 };
                let w01 = if macro_kind[i01] == LAND { (1.0 - tx) * ty } else { 0.0 };
                let w11 = if macro_kind[i11] == LAND { tx * ty } else { 0.0 };
                let total = w00 + w10 + w01 + w11;
                let (mut level, footprint) = if total > 1e-6 {
                    let at = |field: &[f32], index: usize| f64::from(field[index]);
                    (
                        (at(heights, i00) * w00 + at(heights, i10) * w10 + at(heights, i01) * w01 + at(heights, i11) * w11) / total,
                        (at(footprints, i00) * w00 + at(footprints, i10) * w10 + at(footprints, i01) * w01 + at(footprints, i11) * w11) / total,
                    )
                } else {
                    (LAND_FLOOR + 3.0, 0.0)
                };
                let (fx, fy) = (x as f64, y as f64);
                // The coast limits the broad height before the detail goes on, so the slope keeps the
                // texture of the land around it; its steepness wanders along the shore.
                let far = ease[pixel];
                if far <= f64::from(COAST_EASE_PIXELS) {
                    let cell = (y / 2).min(mh - 1) * mw + (x / 2).min(mw - 1);
                    if coast_cliff.is_none_or(|cliff| cliff[cell] != 1) {
                        let rise = COAST_RISE_PER_PIXEL * (0.6 + 0.8 * fractal2(seed + 307.0, fx, fy, broad, 2));
                        // Fades out over the last third of its reach, so it ends without a seam. A
                        // range or volcano body keeps its height, so its passes stay lower than its
                        // flanks.
                        let reach = f64::from(COAST_EASE_PIXELS);
                        let keep = clamp(2.0 * range_footprint.map_or(0.0, |body| f64::from(body[cell])), 0.0, 1.0);
                        level = lerp(
                            soft_min(level, LAND_FLOOR + rise * f64::max(0.0, far - 1.0), COAST_EASE_SOFTNESS),
                            level,
                            f64::max(smoothstep((far - (reach * 2.0) / 3.0) / (reach / 3.0)), keep),
                        );
                    }
                }
                // Detail: ridged crests and gullies in the mountains, quiet roughness on the plains.
                let warp_x = (fractal2(seed + 211.0, fx, fy, broad, 2) - 0.5) * 2.0 * wavelength * 0.9;
                let warp_y = (fractal2(seed + 223.0, fx, fy, broad, 2) - 0.5) * 2.0 * wavelength * 0.9;
                let ridge = ridged2(seed + 101.0, fx + warp_x, fy + warp_y, wavelength, 3);
                let rolling = fractal2(seed + 131.0, fx, fy, broad, 3) - 0.5;
                let amplitude = detail_amplitude * (0.5 + 5.5 * footprint);
                let mut h = level + (ridge - 0.45) * 2.0 * amplitude + rolling * 2.0 * detail_amplitude * 0.6;
                let near = u32::from(edge[pixel]);
                if near > 0 && near <= COAST_RAMP_PIXELS {
                    h = lerp(LAND_FLOOR, f64::max(h, LAND_FLOOR), smoothstep(f64::from(near - 1) / f64::from(COAST_RAMP_PIXELS - 1)));
                }
                out[pixel] = (if h < LAND_FLOOR { LAND_FLOOR } else { h }) as f32;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_distance_counts_inward_from_water() {
        // One row: water, then eight land pixels, then water.
        let mut kind = vec![LAND; 10];
        kind[0] = 0;
        kind[9] = 2;
        assert_eq!(land_edge_distance(&kind, 10, 1, 6), vec![0, 1, 2, 3, 4, 4, 3, 2, 1, 0]);
        assert_eq!(land_edge_distance(&kind, 10, 1, 2), vec![0, 1, 2, 0, 0, 0, 0, 2, 1, 0]);
        assert_eq!(land_edge_distance(&[LAND; 4], 2, 2, 6), vec![0; 4]);
    }

    #[test]
    fn coast_distance_is_straight_line() {
        // A 7 x 7 island of land with one water pixel in the middle of the top row.
        let mut kind = vec![LAND; 49];
        kind[3] = 0;
        let d = coast_distance(&kind, 7, 7, 4);
        assert_eq!(d[3], 0.0);
        assert_eq!(d[10], 1.0);
        assert_eq!(d[2], 1.0);
        assert_eq!(d[9], 2.0_f64.sqrt());
        assert_eq!(d[7 * 3 + 5], 13.0_f64.sqrt());
        assert_eq!(d[7 * 6 + 3], 0.0, "farther than the limit");
    }

    /// The measure of issue 264: the share of shore pixels whose land rises by 30 or more within 4 px.
    fn shore_jump_share(kind: &[u8], heights: &[f32], width: usize, height: usize) -> f64 {
        let (mut shore, mut jumps) = (0usize, 0usize);
        for pixel in 0..kind.len() {
            if kind[pixel] != LAND {
                continue;
            }
            let (x, y) = (pixel % width, pixel / width);
            let beside_water = (x > 0 && kind[pixel - 1] != LAND)
                || (x + 1 < width && kind[pixel + 1] != LAND)
                || (y > 0 && kind[pixel - width] != LAND)
                || (y + 1 < height && kind[pixel + width] != LAND);
            if !beside_water {
                continue;
            }
            shore += 1;
            let mut highest = heights[pixel];
            for oy in y.saturating_sub(4)..(y + 5).min(height) {
                for ox in x.saturating_sub(4)..(x + 5).min(width) {
                    if kind[oy * width + ox] == LAND {
                        highest = highest.max(heights[oy * width + ox]);
                    }
                }
            }
            if highest - heights[pixel] >= 30.0 {
                jumps += 1;
            }
        }
        jumps as f64 / shore as f64
    }

    #[test]
    fn a_high_table_eases_down_to_the_shore_unless_a_cliff_plateau_asks_for_a_cliff() {
        // A disc of land whose macro relief stands at 200 right up to the sea (issue 264).
        let size = 256;
        let half = size / 2;
        let land = |x: usize, y: usize| (x as f64 - 128.0).powi(2) + (y as f64 - 128.0).powi(2) < 8100.0;
        let kind: Vec<u8> = (0..size * size).map(|i| if land(i % size, i / size) { LAND } else { 0 }).collect();
        let macro_kind: Vec<u8> = (0..half * half).map(|i| if land(2 * (i % half) + 1, 2 * (i / half) + 1) { LAND } else { 0 }).collect();
        let macro_heights = vec![200.0_f32; half * half];
        let footprint = vec![0.0_f32; half * half];
        let cliff = vec![1_u8; half * half];
        let build = |coast_cliff: Option<&[u8]>| {
            build_full_resolution_heights(&FullResolutionInput {
                macro_relief: MacroReliefView {
                    width: half,
                    height: half,
                    kind: &macro_kind,
                    heights: &macro_heights,
                    footprint: &footprint,
                    coast_cliff,
                    range_footprint: None,
                },
                kind: &kind,
                width: size,
                height: size,
                seed: 7.0,
                detail: 0.5,
            })
        };
        let eased = build(None);
        assert!(shore_jump_share(&kind, &eased, size, size) < 0.08);
        assert!(eased[128 * size + 39] < 100.0);
        assert!(eased[128 * size + 128] > 190.0);
        let cliff = build(Some(&cliff));
        assert!(shore_jump_share(&kind, &cliff, size, size) > 0.5);
    }

    #[test]
    fn soft_min_is_the_minimum_away_from_the_seam_and_below_both_near_it() {
        assert_eq!(soft_min(10.0, 30.0, 6.0), 10.0);
        assert_eq!(soft_min(30.0, 10.0, 6.0), 10.0);
        assert_eq!(soft_min(10.0, 10.0, 6.0), 10.0 - 1.5);
        assert!(soft_min(10.0, 12.0, 6.0) < 10.0);
    }

    #[test]
    fn heights_stay_on_land_and_above_the_floor() {
        let (width, height) = (32, 32);
        let (mw, mh) = (16, 16);
        let mut kind = vec![0_u8; width * height];
        for y in 4..28 {
            for x in 4..28 {
                kind[y * width + x] = LAND;
            }
        }
        let macro_kind: Vec<u8> = (0..mw * mh).map(|i| if (2..14).contains(&(i % mw)) && (2..14).contains(&(i / mw)) { LAND } else { 0 }).collect();
        let macro_heights = vec![150.0_f32; mw * mh];
        let footprint = vec![0.5_f32; mw * mh];
        let input = FullResolutionInput {
            macro_relief: MacroReliefView {
                width: mw,
                height: mh,
                kind: &macro_kind,
                heights: &macro_heights,
                footprint: &footprint,
                coast_cliff: None,
                range_footprint: None,
            },
            kind: &kind,
            width,
            height,
            seed: 7.0,
            detail: 0.5,
        };
        let out = build_full_resolution_heights(&input);
        assert_eq!(out, build_full_resolution_heights(&input));
        for (pixel, &h) in out.iter().enumerate() {
            if kind[pixel] == LAND {
                assert!(f64::from(h) >= LAND_FLOOR);
            } else {
                assert_eq!(h, 0.0);
            }
        }
        // The shore ring stands exactly at the floor. The centre, 12 px from the sea, rises toward
        // the macro level but is held below it by the coast ease (issue 264).
        assert_eq!(out[4 * width + 10], LAND_FLOOR as f32);
        let centre = f64::from(out[16 * width + 16]);
        assert!((110.0..170.0).contains(&centre), "{centre}");
    }
}
