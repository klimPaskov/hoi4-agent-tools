// Public API: `partition_provinces(&FeaturePartitionInput) -> Result<FeaturePartitionResult, MapError>`, `province_statistics(kind: &[u8], size: &[usize], expected_provinces: usize) -> PartitionStatistics`, `build_barrier_field(&PartitionFields, &ResolvedPartitionTuning, Option<&[u8]>) -> Vec<u8>`, `build_step_field(&PartitionFields, &[u8], &ResolvedPartitionTuning, f64) -> Vec<u16>`.
//! Ported from `src/hoi4_agent_tools/map/partition-provinces.ts`.
//!
//! Feature-aware provinces (ADR 0058). The land is cut by a marker-controlled watershed whose
//! cost rises on rivers, ridges, steep slopes, walls and shores, so borders prefer natural lines;
//! seeds are drawn at a density that follows terrain, fertility, coast and river proximity and the
//! density of the geography region, so provinces are small in rich valleys and on coasts and large
//! in wilderness. Sea provinces are small near coasts and large in the open sea, and a narrow
//! channel keeps two sea provinces across it. The result goes through the same finishing passes as
//! the legacy partition, so every engine rule it keeps (connected provinces, the bounding box
//! limit, no four-province corner, 65,000 provinces) holds here too.
//!
//! The TS `signal` (abort) field of `FeaturePartitionInput` is dropped, as in the relief ports:
//! the engine has its own cancellation.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::fields::{PARTITION_KIND, PARTITION_TERRAIN, PartitionFields, WALL_SIDE, assert_partition_fields};
use super::tuning::{PARTITION_PROVINCE_ERROR, ResolvedPartitionTuning, area_row_factor};
use super::watershed::{STEP_UNIT, SeedRequest, WatershedInput, hash32, place_seeds, unit32, weighted_watershed};
use crate::model::MapError;
use crate::relief::math::js_round;
use crate::relief::provinces::{ProvinceGeometryInput, WorldProvinces, assemble_world_provinces, assert_province_mask_feasible};

/// A piece cut off by a river smaller than this rejoins the province it was cut from.
const MIN_PIECE_PIXELS: i32 = 8;

const SEA: u8 = PARTITION_KIND.sea;
const LAND: u8 = PARTITION_KIND.land;
const LAKE: u8 = PARTITION_KIND.lake;

/// No pixel (`-1` of the TS neighbour lists).
const NONE: usize = usize::MAX;

/// `FeaturePartitionInput`: the fields, the resolved tuning and the seed of one partition.
#[derive(Clone, Copy)]
pub struct FeaturePartitionInput<'a> {
    pub fields: &'a PartitionFields,
    pub tuning: &'a ResolvedPartitionTuning,
    /// A safe integer (a fractional or huge seed is refused with `MAP_PARTITION_FIELDS_INVALID`).
    pub seed: f64,
    /// Land pixels that each get a province seed of their own, with the generated land seeds nearby
    /// dropped, so each pinned point lies in a province centred on it (ADR 0073).
    pub pins: Option<&'a [usize]>,
}

/// `SizeStatistics`: the size distribution of the provinces of one kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct SizeStatistics {
    pub count: usize,
    pub min: usize,
    pub p10: usize,
    pub median: usize,
    pub p90: usize,
    pub max: usize,
    pub mean: f64,
}

/// `PartitionStatistics`: the size distributions of the three kinds and the planned count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionStatistics {
    pub land: SizeStatistics,
    pub sea: SizeStatistics,
    pub lake: SizeStatistics,
    /// Provinces the planned densities expected before the finishing passes.
    pub expected_provinces: usize,
}

/// `FeatureProvinces`: the provinces, the cost field their borders followed and their statistics.
#[derive(Clone, Debug)]
pub struct FeatureProvinces {
    pub provinces: WorldProvinces,
    /// Natural-line strength 0 to 255 at every pixel: the cost field the borders followed.
    pub barrier: Vec<u8>,
    pub statistics: PartitionStatistics,
}

/// The severity of a partition note (`'warning' | 'info'`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FeaturePartitionSeverity {
    Warning,
    Info,
}

/// `FeaturePartitionDiagnostics`: a note of the partition.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FeaturePartitionDiagnostics {
    pub code: String,
    pub severity: FeaturePartitionSeverity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

/// `FeaturePartitionResult` (which extends `FeatureProvinces` with the notes).
#[derive(Clone, Debug)]
pub struct FeaturePartitionResult {
    pub provinces: WorldProvinces,
    pub barrier: Vec<u8>,
    pub statistics: PartitionStatistics,
    pub notes: Vec<FeaturePartitionDiagnostics>,
}

fn statistics_of(sizes: &[usize]) -> SizeStatistics {
    if sizes.is_empty() {
        return SizeStatistics::default();
    }
    let mut sorted: Vec<usize> = sizes.to_vec();
    sorted.sort_unstable();
    let len = sorted.len();
    let at = |q: f64| sorted[(len - 1).min((q * len as f64).floor() as usize)];
    let mut sum = 0.0f64;
    for &value in &sorted {
        sum += value as f64;
    }
    SizeStatistics {
        count: len,
        min: sorted[0],
        p10: at(0.1),
        median: at(0.5),
        p90: at(0.9),
        max: sorted[len - 1],
        mean: js_round((sum / len as f64) * 100.0) / 100.0,
    }
}

/// Size distribution of the provinces of each kind.
pub fn province_statistics(kind: &[u8], size: &[usize], expected_provinces: usize) -> PartitionStatistics {
    let mut by: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (id, &k) in kind.iter().enumerate() {
        if let Some(list) = by.get_mut(k as usize) {
            list.push(size[id]);
        }
    }
    PartitionStatistics {
        land: statistics_of(&by[LAND as usize]),
        sea: statistics_of(&by[SEA as usize]),
        lake: statistics_of(&by[LAKE as usize]),
        expected_provinces,
    }
}

// ---------------------------------------------------------------------------------------------
// Distances to the coast

/// `Shore`: distances to the coast and the nearest land mass.
struct Shore {
    /// Land: pixels to the nearest water. Water: pixels to the nearest land. Capped at 255.
    distance: Vec<u8>,
    /// Water: id of the nearest land mass (1 and up, 65,535 for the overflow). Land: its own mass.
    mass: Vec<u16>,
}

/// The four-neighbours of `p` (west, east, north, south), `NONE` where there is no pixel; the
/// east-west seam wraps.
fn neighbours(p: usize, width: usize, total: usize) -> [usize; 4] {
    let x = p % width;
    [
        if x > 0 { p - 1 } else { p + width - 1 },
        if x + 1 < width { p + 1 } else { p + 1 - width },
        if p >= width { p - width } else { NONE },
        if p + width < total { p + width } else { NONE },
    ]
}

/// Land masses (eight-connected, wrapping east-west) numbered from 1 in raster order.
fn label_land_masses(kind: &[u8], width: usize, height: usize, queue: &mut [i32]) -> Vec<u16> {
    let total = width * height;
    let mut mass = vec![0u16; total];
    let mut next: u32 = 0;
    for start in 0..total {
        if kind[start] != LAND || mass[start] != 0 {
            continue;
        }
        next = 65_535.min(next + 1);
        let mut head = 0;
        let mut tail = 0;
        queue[tail] = start as i32;
        tail += 1;
        mass[start] = next as u16;
        while head < tail {
            let p = queue[head] as usize;
            head += 1;
            let x = p % width;
            let y = (p - x) / width;
            for dy in -1i64..=1 {
                let ny = y as i64 + dy;
                if ny < 0 || ny >= height as i64 {
                    continue;
                }
                for dx in -1i64..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let sx = x as i64 + dx;
                    let nx = if sx < 0 {
                        width as i64 - 1
                    } else if sx >= width as i64 {
                        0
                    } else {
                        sx
                    };
                    let q = ny as usize * width + nx as usize;
                    if kind[q] != LAND || mass[q] != 0 {
                        continue;
                    }
                    mass[q] = next as u16;
                    queue[tail] = q as i32;
                    tail += 1;
                }
            }
        }
    }
    mass
}

/// Breadth-first distance (four neighbours) from the land into the water, carrying the land mass.
fn water_shore(kind: &[u8], land_mass: &[u16], width: usize, height: usize, queue: &mut [i32]) -> Shore {
    let total = width * height;
    let mut distance = vec![255u8; total];
    let mut mass = vec![0u16; total];
    let mut head = 0;
    let mut tail = 0;
    for p in 0..total {
        if kind[p] == LAND {
            distance[p] = 0;
            mass[p] = land_mass[p];
            queue[tail] = p as i32;
            tail += 1;
        }
    }
    let _ = height;
    while head < tail {
        let p = queue[head] as usize;
        head += 1;
        let d = distance[p];
        if d >= 254 {
            continue;
        }
        for q in neighbours(p, width, total) {
            if q == NONE || distance[q] != 255 || kind[q] == LAND {
                continue;
            }
            distance[q] = d + 1;
            mass[q] = mass[p];
            queue[tail] = q as i32;
            tail += 1;
        }
    }
    Shore { distance, mass }
}

/// Breadth-first distance (four neighbours) from the water into the land.
fn land_coast_distance(kind: &[u8], width: usize, height: usize, queue: &mut [i32]) -> Vec<u8> {
    let total = width * height;
    let mut distance = vec![255u8; total];
    let mut head = 0;
    let mut tail = 0;
    for p in 0..total {
        if kind[p] != LAND {
            distance[p] = 0;
            queue[tail] = p as i32;
            tail += 1;
        }
    }
    let _ = height;
    while head < tail {
        let p = queue[head] as usize;
        head += 1;
        let d = distance[p];
        if d >= 254 {
            continue;
        }
        for q in neighbours(p, width, total) {
            if q == NONE || distance[q] != 255 {
                continue;
            }
            distance[q] = d + 1;
            queue[tail] = q as i32;
            tail += 1;
        }
    }
    distance
}

// ---------------------------------------------------------------------------------------------
// Cost fields

/// River, ridge, slope, shore and wall strength at every pixel (the plan's barrier field B).
pub fn build_barrier_field(fields: &PartitionFields, tuning: &ResolvedPartitionTuning, sea_shore: Option<&[u8]>) -> Vec<u8> {
    let (width, height) = (fields.width, fields.height);
    let kind = &fields.kind;
    let total = width * height;
    let mut barrier = vec![0u8; total];
    let shelf = js_round(tuning.sea_area.open.sqrt() * 1.1);
    let shelf_line = tuning.sea_area.open > tuning.sea_area.coastal * 1.5 && sea_shore.is_some();
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let p = row + x;
            let k = kind[p];
            if k == SEA {
                // A faint contour along the shelf edge: sea borders follow the coast.
                if shelf_line && (f64::from(sea_shore.map_or(0, |shore| shore[p])) - shelf).abs() <= 1.0 {
                    barrier[p] = 110;
                }
                continue;
            }
            if k == LAKE {
                continue;
            }
            let river = fields.river_distance[p];
            let mut value: i32 = match river {
                0 => 255,
                1 => 170,
                2 => 70,
                _ => 0,
            };
            let slope = i32::from(fields.slope[p]);
            if slope > 16 {
                let s = if slope >= 64 { 255 } else { js_round(f64::from((slope - 16) * 255) / 48.0) as i32 };
                if s > value {
                    value = s;
                }
            }
            let ridge = js_round(f64::from(fields.ridge[p]) * 0.65) as i32;
            if ridge > value {
                value = ridge;
            }
            let wall = i32::from(fields.barrier[p]);
            if wall > value {
                value = wall;
            }
            if value < 90 {
                let left = if x == 0 { width - 1 } else { x - 1 };
                let right = if x == width - 1 { 0 } else { x + 1 };
                if kind[row + left] == LAKE || kind[row + right] == LAKE || (y > 0 && kind[p - width] == LAKE) || (y < height - 1 && kind[p + width] == LAKE) {
                    value = 90;
                }
            }
            barrier[p] = value as u8;
        }
    }
    barrier
}

/// Periodic value noise on a coarse lattice, interpolated per pixel; `[-1, 1]`.
fn coarse_noise(seed: i64, width: usize, height: usize, cell: f64, write: &mut dyn FnMut(usize, f64), wanted: &dyn Fn(usize) -> bool) {
    let columns = 2.0f64.max(js_round(width as f64 / cell)) as usize;
    let gx = width as f64 / columns as f64;
    let gy = 2.0f64.max(cell);
    let mut row_a = vec![0f32; columns + 1];
    let mut row_b = vec![0f32; columns + 1];
    let mut last_row = -1i64;
    for y in 0..height {
        let fy = y as f64 / gy;
        let iy = fy.floor() as i64;
        if iy != last_row {
            for c in 0..=columns {
                row_a[c] = unit32(hash32(seed, ((c % columns) + 1) as i64, iy)) as f32;
                row_b[c] = unit32(hash32(seed, ((c % columns) + 1) as i64, iy + 1)) as f32;
            }
            last_row = iy;
        }
        let ty = fy - iy as f64;
        let sy = ty * ty * (3.0 - 2.0 * ty);
        let row = y * width;
        for x in 0..width {
            if !wanted(row + x) {
                continue;
            }
            let fx = x as f64 / gx;
            let ix = fx.floor();
            let tx = fx - ix;
            let sx = tx * tx * (3.0 - 2.0 * tx);
            let ix = ix as usize;
            let a = f64::from(row_a[ix]) + (f64::from(row_a[ix + 1]) - f64::from(row_a[ix])) * sx;
            let b = f64::from(row_b[ix]) + (f64::from(row_b[ix + 1]) - f64::from(row_b[ix])) * sx;
            write(row + x, (a + (b - a) * sy) * 2.0 - 1.0);
        }
    }
}

/// Cost multiplier of entering each pixel, 256 for a plain step.
pub fn build_step_field(fields: &PartitionFields, barrier: &[u8], tuning: &ResolvedPartitionTuning, seed: f64) -> Vec<u16> {
    let (width, height) = (fields.width, fields.height);
    let kind = &fields.kind;
    let mut step = vec![0u16; width * height];
    let beta = tuning.barrier_strength;
    for p in 0..step.len() {
        let value = f64::from(STEP_UNIT) * (1.0 + (beta * f64::from(barrier[p])) / 255.0);
        step[p] = if value > 65_000.0 { 65_000 } else { js_round(value) as u16 };
    }
    // Jitter keeps borders between featureless cells from being straight bisectors.
    let land_cell = 4.0f64.max(js_round(0.6 * tuning.land_area.plains.sqrt()));
    let sea_cell = 4.0f64.max(js_round(0.5 * tuning.sea_area.open.sqrt()));
    let jitter = |step: &mut [u16], amplitude: f64, pixel: usize, value: f64| {
        let next = js_round(f64::from(step[pixel]) * (1.0 + amplitude * value));
        step[pixel] = if next < 32.0 {
            32
        } else if next > 65_000.0 {
            65_000
        } else {
            next as u16
        };
    };
    coarse_noise(seed as i64 + 101, width, height, land_cell, &mut |pixel, value| jitter(&mut step, 0.12, pixel, value), &|p| kind[p] == LAND);
    coarse_noise(seed as i64 + 211, width, height, sea_cell, &mut |pixel, value| jitter(&mut step, 0.3, pixel, value), &|p| kind[p] != LAND);
    step
}

// ---------------------------------------------------------------------------------------------
// Planned areas

fn smoothstep(t: f64) -> f64 {
    let c = if t < 0.0 {
        0.0
    } else if t > 1.0 {
        1.0
    } else {
        t
    };
    c * c * (3.0 - 2.0 * c)
}

/// `AreaPlanner`: the planned province area at a land or water pixel, and the plan's totals.
struct AreaPlanner<'a> {
    fields: &'a PartitionFields,
    coast_distance: &'a [u8],
    sea_distance: &'a [u8],
    class_sqrt: [f64; 256],
    sqrt_fertile: f64,
    coast_reach: f64,
    river_reach: f64,
    region_scale: Vec<f32>,
    near: f64,
    far: f64,
    sqrt_coastal: f64,
    sqrt_open: f64,
    land_scale: f64,
    sea_scale: f64,
    row_factor: Vec<f64>,
    min_pixels: f64,
    max_pixels: f64,
    lake_area: f64,
    min_land: f64,
    min_sea: f64,
    expected: f64,
}

impl AreaPlanner<'_> {
    fn clamp_area(&self, area: f64) -> f64 {
        if area < self.min_pixels {
            self.min_pixels
        } else if area > self.max_pixels {
            self.max_pixels
        } else {
            area
        }
    }

    fn land_raw(&self, pixel: usize) -> f64 {
        let fields = self.fields;
        let mut s = self.class_sqrt[fields.terrain_class[pixel] as usize];
        let f = f64::from(fields.fertility[pixel]) / 255.0;
        if f > 0.4 && s > self.sqrt_fertile {
            s += (self.sqrt_fertile - s) * 0.7 * smoothstep((f - 0.4) / 0.5);
        }
        let mut area = s * s;
        let coast = f64::from(self.coast_distance[pixel]);
        if coast < self.coast_reach {
            area *= 1.0 - 0.25 * (1.0 - coast / self.coast_reach);
        }
        let river = f64::from(fields.river_distance[pixel]);
        if river < self.river_reach {
            area *= 1.0 - 0.2 * (1.0 - river / self.river_reach);
        }
        let region = fields.region_id[pixel];
        if region != 0 {
            area *= f64::from(self.region_scale[region as usize]);
        }
        area
    }

    fn sea_raw(&self, pixel: usize) -> f64 {
        let w = smoothstep((f64::from(self.sea_distance[pixel]) - self.near) / (self.far - self.near));
        let s = self.sqrt_coastal + (self.sqrt_open - self.sqrt_coastal) * w;
        s * s
    }

    /// The planned area of a land pixel.
    fn land(&self, pixel: usize) -> f64 {
        self.clamp_area(self.land_raw(pixel) * self.land_scale * self.row_factor[pixel / self.fields.width])
    }

    /// The planned area of a sea or lake pixel.
    fn sea(&self, pixel: usize) -> f64 {
        if self.fields.kind[pixel] == LAKE { self.lake_area } else { self.clamp_area(self.sea_raw(pixel) * self.sea_scale) }
    }
}

fn plan_areas<'a>(fields: &'a PartitionFields, tuning: &ResolvedPartitionTuning, coast_distance: &'a [u8], sea_distance: &'a [u8]) -> AreaPlanner<'a> {
    let (width, height) = (fields.width, fields.height);
    let kind = &fields.kind;
    let t = tuning;
    let mut class_sqrt = [t.land_area.plains.sqrt(); 256];
    let mut set = |value: f64, classes: &[u8]| {
        for &c in classes {
            class_sqrt[c as usize] = value.sqrt();
        }
    };
    set(t.land_area.fertile, &[PARTITION_TERRAIN.farmland]);
    set(t.land_area.fertile * 0.7, &[PARTITION_TERRAIN.urban]);
    set(t.land_area.hills, &[PARTITION_TERRAIN.hills]);
    set(t.land_area.mountain, &[PARTITION_TERRAIN.mountain]);
    set(t.land_area.waste, &[PARTITION_TERRAIN.desert, PARTITION_TERRAIN.snow]);
    let sqrt_fertile = t.land_area.fertile.sqrt();
    let coast_reach = 2.0 * sqrt_fertile;
    let river_reach = 1.2 * sqrt_fertile;
    let mut region_scale = vec![1f32; 65_536];
    for region in fields.regions.iter().flatten() {
        if let Some(area) = region.province_area_px {
            region_scale[region.id as usize] = (area / t.land_area.plains) as f32;
        }
    }
    let near = t.sea_area.coastal.sqrt() * 0.5;
    let far = near + 2.2 * t.sea_area.open.sqrt();
    let mut rows = vec![0f64; height];
    for (y, row) in rows.iter_mut().enumerate() {
        *row = area_row_factor(t.area_by_row.as_deref(), y as f64, height as f64);
    }
    let mut plan = AreaPlanner {
        fields,
        coast_distance,
        sea_distance,
        class_sqrt,
        sqrt_fertile,
        coast_reach,
        river_reach,
        region_scale,
        near,
        far,
        sqrt_coastal: t.sea_area.coastal.sqrt(),
        sqrt_open: t.sea_area.open.sqrt(),
        land_scale: 1.0,
        sea_scale: 1.0,
        row_factor: rows,
        min_pixels: t.min_province_pixels,
        max_pixels: t.max_province_pixels,
        lake_area: t.lake_area,
        min_land: 0.0,
        min_sea: 0.0,
        expected: 0.0,
    };
    // Sample the plan on a coarse grid: the mean planned areas, then the smallest areas and the
    // expected province count once the plan is scaled to the request's base areas.
    let mut land_samples = 0.0f64;
    let mut sea_samples = 0.0f64;
    let mut land_inverse = 0.0f64;
    let mut sea_inverse = 0.0f64;
    let mut y = 2;
    while y < height {
        let mut x = 2;
        while x < width {
            let p = y * width + x;
            if kind[p] == LAND {
                land_samples += 1.0;
                land_inverse += 1.0 / plan.land_raw(p).max(1.0);
            } else if kind[p] == SEA {
                sea_samples += 1.0;
                sea_inverse += 1.0 / plan.sea_raw(p).max(1.0);
            }
            x += 4;
        }
        y += 4;
    }
    // The mean count is samples / area, so a scale of (sum of 1/raw) * base / samples gives the base.
    plan.land_scale = if t.normalize_land && land_samples > 0.0 { (land_inverse * t.land_base) / land_samples } else { 1.0 };
    plan.sea_scale = if t.normalize_sea && sea_samples > 0.0 { (sea_inverse * t.sea_base) / sea_samples } else { 1.0 };
    let mut min_land = f64::INFINITY;
    let mut min_sea = f64::INFINITY;
    let mut expected = 0.0f64;
    let mut y = 2;
    while y < height {
        let mut x = 2;
        while x < width {
            let p = y * width + x;
            if kind[p] == LAND {
                let a = plan.land(p);
                if a < min_land {
                    min_land = a;
                }
                expected += 16.0 / a;
            } else {
                let a = plan.sea(p);
                if kind[p] == SEA && a < min_sea {
                    min_sea = a;
                }
                expected += 16.0 / a;
            }
            x += 4;
        }
        y += 4;
    }
    plan.min_land = if min_land.is_finite() { min_land } else { t.min_province_pixels };
    plan.min_sea = if min_sea.is_finite() { min_sea } else { t.min_province_pixels };
    plan.expected = expected;
    plan
}

// ---------------------------------------------------------------------------------------------
// Seeds for components the dart throwing missed

/// One seed in every connected piece of one kind (eight neighbours, wrapping) that has none.
fn seed_missed_components(kind: &[u8], width: usize, height: usize, seeded: &[u8], queue: &mut [i32]) -> Vec<i32> {
    let total = width * height;
    let mut visited = vec![0u8; total];
    let mut extra: Vec<i32> = Vec::new();
    for start in 0..total {
        if visited[start] != 0 {
            continue;
        }
        let here = kind[start];
        let mut head = 0;
        let mut tail = 0;
        let mut has_seed = false;
        queue[tail] = start as i32;
        tail += 1;
        visited[start] = 1;
        while head < tail {
            let p = queue[head] as usize;
            head += 1;
            if seeded[p] != 0 {
                has_seed = true;
            }
            let x = p % width;
            let y = (p - x) / width;
            for dy in -1i64..=1 {
                let ny = y as i64 + dy;
                if ny < 0 || ny >= height as i64 {
                    continue;
                }
                for dx in -1i64..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let sx = x as i64 + dx;
                    let nx = if sx < 0 {
                        width as i64 - 1
                    } else if sx >= width as i64 {
                        0
                    } else {
                        sx
                    };
                    let q = ny as usize * width + nx as usize;
                    if visited[q] != 0 || kind[q] != here {
                        continue;
                    }
                    visited[q] = 1;
                    queue[tail] = q as i32;
                    tail += 1;
                }
            }
        }
        if !has_seed {
            extra.push(start as i32);
        }
    }
    extra
}

// ---------------------------------------------------------------------------------------------
// Splitting along rivers and narrow straits

/// `find` of the small-piece union: path halving.
fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// A province that still straddles a river or wall is cut along it: its pieces (four-connected
/// once the line is removed) each become a province, unless a piece is smaller than the minimum,
/// which stays with its larger neighbour. Returns the number of provinces added.
fn split_across_lines(fields: &PartitionFields, labels: &mut [i32], min_pixels: i32, queue: &mut [i32]) -> i64 {
    let (width, height) = (fields.width, fields.height);
    let kind = &fields.kind;
    let total = width * height;
    let hard = |p: usize| -> bool { kind[p] == LAND && (fields.river_distance[p] == 0 || fields.barrier[p] >= 200) };
    let mut piece = vec![-1i32; total];
    let mut sizes: Vec<i32> = Vec::new();
    for start in 0..total {
        if piece[start] != -1 || kind[start] != LAND || hard(start) {
            continue;
        }
        let id = sizes.len() as i32;
        let label = labels[start];
        let mut head = 0;
        let mut tail = 0;
        queue[tail] = start as i32;
        tail += 1;
        piece[start] = id;
        while head < tail {
            let p = queue[head] as usize;
            head += 1;
            for q in neighbours(p, width, total) {
                if q != NONE && piece[q] == -1 && labels[q] == label && kind[q] == LAND && !hard(q) {
                    piece[q] = id;
                    queue[tail] = q as i32;
                    tail += 1;
                }
            }
        }
        sizes.push(tail as i32);
    }
    // A wall's barrier band can be many pixels wide. Its pixels go to the nearest piece on their
    // own side of the wall line, whatever its province (a pixel on the line to either side), so the
    // province border runs on the line, where the crossings look for it, never at the far edge of
    // the band or along a strip that one piece pushed down the band.
    let side = fields.wall_side.as_deref();
    let in_wall = |p: usize| -> bool { side.is_some_and(|s| s[p] != WALL_SIDE.none) };
    let joins = |p: usize, q: usize| -> bool {
        let s = side.expect("wall sides");
        let sp = s[p];
        let sq = s[q];
        sp == WALL_SIDE.none || sq == WALL_SIDE.none || sp == sq || sp == WALL_SIDE.line
    };
    let straddles = |p: usize, q: usize| -> bool {
        let Some(s) = side else { return false };
        let sp = s[p];
        let sq = s[q];
        sp != WALL_SIDE.none && sq != WALL_SIDE.none && sp != sq
    };
    // Other line pixels (rivers, and walls without a side field) join the smallest-numbered
    // neighbouring piece of the same province.
    let join_lines = |piece: &mut [i32], sizes: &mut [i32], labels: &[i32]| -> bool {
        let mut any = false;
        for _pass in 0..8 {
            let mut changed = false;
            for p in 0..total {
                if piece[p] != -1 || kind[p] != LAND || in_wall(p) {
                    continue;
                }
                let mut best = -1i32;
                for q in neighbours(p, width, total) {
                    if q != NONE && piece[q] >= 0 && labels[q] == labels[p] && (best == -1 || piece[q] < best) {
                        best = piece[q];
                    }
                }
                if best >= 0 {
                    piece[p] = best;
                    sizes[best as usize] += 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
            any = true;
        }
        any
    };
    // Wall pixels: a breadth-first fill from the pieces, which takes the province of the piece.
    let fill_walls = |piece: &mut [i32], sizes: &mut [i32], labels: &mut [i32], queue: &mut [i32]| -> bool {
        if side.is_none() {
            return false;
        }
        let mut tail = 0;
        for p in 0..total {
            if piece[p] != -1 || kind[p] != LAND || !in_wall(p) {
                continue;
            }
            let mut best = -1i32;
            let mut from = NONE;
            for q in neighbours(p, width, total) {
                if q != NONE && piece[q] >= 0 && joins(p, q) && (best == -1 || piece[q] < best) {
                    best = piece[q];
                    from = q;
                }
            }
            if best < 0 {
                continue;
            }
            queue[tail] = p as i32;
            tail += 1;
            piece[p] = -2 - from as i32;
        }
        // Assigned after the scan, so the first ring does not depend on the scan order.
        for index in 0..tail {
            let p = queue[index] as usize;
            let from = (-2 - piece[p]) as usize;
            piece[p] = piece[from];
            labels[p] = labels[from];
            sizes[piece[p] as usize] += 1;
        }
        let mut head = 0;
        while head < tail {
            let p = queue[head] as usize;
            head += 1;
            for q in neighbours(p, width, total) {
                if q != NONE && piece[q] == -1 && kind[q] == LAND && in_wall(q) && joins(q, p) {
                    piece[q] = piece[p];
                    labels[q] = labels[p];
                    sizes[piece[p] as usize] += 1;
                    queue[tail] = q as i32;
                    tail += 1;
                }
            }
        }
        tail > 0
    };
    if side.is_none() {
        join_lines(&mut piece, &mut sizes, labels);
    } else {
        for _round in 0..8 {
            let lines = join_lines(&mut piece, &mut sizes, labels);
            let walls = fill_walls(&mut piece, &mut sizes, labels, queue);
            if !lines && !walls {
                break;
            }
        }
    }
    for p in 0..total {
        if piece[p] == -1 && kind[p] == LAND {
            piece[p] = sizes.len() as i32;
            sizes.push(1);
        }
    }
    // A small piece next to another piece of its province joins the largest such neighbour.
    let mut parent: Vec<usize> = (0..sizes.len()).collect();
    let mut best = vec![-1i32; sizes.len()];
    for p in 0..total {
        if kind[p] != LAND {
            continue;
        }
        let x = p % width;
        for q in [if x + 1 < width { p + 1 } else { NONE }, if p + width < total { p + width } else { NONE }] {
            if q == NONE || kind[q] != LAND || labels[q] != labels[p] || piece[q] == piece[p] {
                continue;
            }
            // A small piece never joins a piece across a wall line.
            if straddles(p, q) {
                continue;
            }
            let a = piece[p] as usize;
            let b = piece[q] as usize;
            if sizes[a] < min_pixels && (best[a] == -1 || sizes[b] > sizes[best[a] as usize]) {
                best[a] = b as i32;
            }
            if sizes[b] < min_pixels && (best[b] == -1 || sizes[a] > sizes[best[b] as usize]) {
                best[b] = a as i32;
            }
        }
    }
    let mut order: Vec<usize> = (0..sizes.len()).filter(|&i| sizes[i] < min_pixels && best[i] != -1).collect();
    order.sort_by(|&a, &b| sizes[a].cmp(&sizes[b]).then(a.cmp(&b)));
    for i in order {
        let target = find(&mut parent, best[i] as usize);
        let source = find(&mut parent, i);
        if target == source {
            continue;
        }
        parent[source] = target;
        sizes[target] += sizes[source];
        sizes[source] = 0;
    }
    let mut max_label = 0i32;
    for &label in labels.iter() {
        if label > max_label {
            max_label = label;
        }
    }
    let mut distinct: HashMap<usize, i32> = HashMap::new();
    let mut added: i64 = 0;
    let mut original: HashSet<i32> = HashSet::new();
    for p in 0..total {
        if kind[p] != LAND {
            continue;
        }
        let root = find(&mut parent, piece[p] as usize);
        let id = match distinct.get(&root) {
            Some(&id) => id,
            None => {
                let id = max_label + 1 + distinct.len() as i32;
                distinct.insert(root, id);
                added += 1;
                id
            }
        };
        original.insert(labels[p]);
        labels[p] = id;
    }
    added - original.len() as i64
}

/// A sea province that fills a narrow channel between two land masses is cut along the middle of
/// the channel by the nearest land mass, so crossing the strait takes two sea provinces. Provinces
/// with more than three significant shores (island groups) are left whole.
fn split_narrow_straits(fields: &PartitionFields, labels: &mut [i32], shore: &Shore, narrow_px: f64, min_side: f64) -> i64 {
    let (width, height) = (fields.width, fields.height);
    let kind = &fields.kind;
    let total = width * height;
    let half = narrow_px / 2.0 + 1.0;
    let mut widest: HashMap<i32, u8> = HashMap::new();
    for p in 0..total {
        if kind[p] != SEA {
            continue;
        }
        let label = labels[p];
        let d = shore.distance[p];
        match widest.get(&label) {
            Some(&previous) if d <= previous => {}
            _ => {
                widest.insert(label, d);
            }
        }
    }
    let _ = height;
    let mut counts: HashMap<i64, i64> = HashMap::new();
    for p in 0..total {
        if kind[p] != SEA {
            continue;
        }
        let label = labels[p];
        if f64::from(widest[&label]) > half {
            continue;
        }
        let key = i64::from(label) * 65_536 + i64::from(shore.mass[p]);
        *counts.entry(key).or_insert(0) += 1;
    }
    let mut significant: HashMap<i32, Vec<i64>> = HashMap::new();
    for (&key, &count) in &counts {
        if (count as f64) < min_side {
            continue;
        }
        let label = key.div_euclid(65_536) as i32;
        significant.entry(label).or_default().push(key % 65_536);
    }
    let mut split: HashMap<i32, Vec<i64>> = HashMap::new();
    for (label, mut masses) in significant {
        if masses.len() >= 2 && masses.len() <= 3 {
            masses.sort();
            split.insert(label, masses);
        }
    }
    if split.is_empty() {
        return 0;
    }
    let mut max_label = 0i32;
    for &label in labels.iter() {
        if label > max_label {
            max_label = label;
        }
    }
    let mut fresh: HashMap<i64, i32> = HashMap::new();
    let mut created: i64 = 0;
    for p in 0..total {
        if kind[p] != SEA {
            continue;
        }
        let label = labels[p];
        let Some(masses) = split.get(&label) else { continue };
        let own = i64::from(shore.mass[p]);
        let mass = if masses.contains(&own) { own } else { masses[0] };
        if mass == masses[0] {
            continue;
        }
        let key = i64::from(label) * 65_536 + mass;
        let id = match fresh.get(&key) {
            Some(&id) => id,
            None => {
                let id = max_label + 1 + fresh.len() as i32;
                fresh.insert(key, id);
                created += 1;
                id
            }
        };
        labels[p] = id;
    }
    created
}

// ---------------------------------------------------------------------------------------------
// The partition

/// V8's `Math.hypot(a, b)`: scaled by the larger magnitude with a compensated sum, which can differ
/// in the last digit from a correctly rounded hypotenuse.
fn js_hypot(a: f64, b: f64) -> f64 {
    let max = a.abs().max(b.abs());
    if max == 0.0 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    let mut compensation = 0.0f64;
    for value in [a, b] {
        let n = value.abs() / max;
        let summand = n * n - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * max
}

/// Cut the map into provinces along its natural lines. Refuses with `MAP_PARTITION_*` for fields
/// that are inconsistent or a plan that needs more than 21,000 provinces, and with the legacy
/// `MAP_WORLD_*` codes when the exact mask cannot be represented.
pub fn partition_provinces(input: &FeaturePartitionInput) -> Result<FeaturePartitionResult, MapError> {
    let FeaturePartitionInput { fields, tuning, .. } = *input;
    assert_partition_fields(fields)?;
    if !(input.seed.is_finite() && input.seed.fract() == 0.0 && input.seed.abs() <= 9_007_199_254_740_991.0) {
        return Err(MapError::plain("MAP_PARTITION_FIELDS_INVALID", "The partition seed must be a safe integer"));
    }
    assert_province_mask_feasible(&ProvinceGeometryInput { width: fields.width, height: fields.height, kind: &fields.kind, ..Default::default() })?;
    let (width, height) = (fields.width, fields.height);
    let kind = &fields.kind;
    let total = width * height;
    let mut queue = vec![0i32; total];
    let land_mass = label_land_masses(kind, width, height, &mut queue);
    let shore = water_shore(kind, &land_mass, width, height, &mut queue);
    let coast_distance = land_coast_distance(kind, width, height, &mut queue);
    let plan = plan_areas(fields, tuning, &coast_distance, &shore.distance);
    let mut notes: Vec<FeaturePartitionDiagnostics> = Vec::new();
    let expected = js_round(plan.expected);
    if expected > PARTITION_PROVINCE_ERROR as f64 {
        return Err(MapError::new(
            "MAP_PARTITION_PROVINCE_COUNT_HIGH",
            format!(
                "The planned province areas give about {} provinces, above the 21,000 the wiki advises and the text tables allow; raise landProvincePixels, seaProvincePixels or partitionTuning.landArea and seaArea",
                expected
            ),
            json!({ "expectedProvinces": expected as i64, "maximum": PARTITION_PROVINCE_ERROR }),
        ));
    }
    let barrier = build_barrier_field(fields, tuning, Some(&shore.distance));
    let step = build_step_field(fields, &barrier, tuning, input.seed);
    // Seeds: land, sea and lakes each at their own density.
    let mut seeded = vec![0u8; total];
    let mut seeds: Vec<i32> = Vec::new();
    let land_min_area = tuning.min_province_pixels.max(plan.min_land * 0.85);
    let pins: Vec<usize> = input.pins.unwrap_or(&[]).iter().copied().filter(|&pixel| kind.get(pixel) == Some(&LAND)).collect();
    for &pixel in &pins {
        seeds.push(pixel as i32);
        seeded[pixel] = 1;
    }
    // Land seeds within a province radius of a pin would cut the pinned province in two.
    let pin_radius = 4.0f64.max(0.6 * land_min_area.sqrt());
    let pin_points: Vec<(f64, f64)> = pins.iter().map(|&pixel| ((pixel % width) as f64, (pixel / width) as f64)).collect();
    let land_seeds = place_seeds(&SeedRequest {
        width,
        height,
        kind,
        wanted: LAND,
        area_at: &|pixel| plan.land(pixel),
        min_area: land_min_area,
        barrier: Some(&barrier),
        avoid_barrier_above: None,
        seed: input.seed as i64,
        salt: 17,
    })?;
    for &pixel in &land_seeds {
        if !pins.is_empty() {
            let x = (pixel as usize % width) as f64;
            let y = (pixel as usize / width) as f64;
            if pin_points.iter().any(|&(px, py)| js_hypot(px - x, py - y) < pin_radius) {
                continue;
            }
        }
        seeds.push(pixel);
        seeded[pixel as usize] = 1;
    }
    let sea_seeds = place_seeds(&SeedRequest {
        width,
        height,
        kind,
        wanted: SEA,
        area_at: &|pixel| plan.sea(pixel),
        min_area: tuning.min_province_pixels.max(plan.min_sea * 0.85),
        barrier: None,
        avoid_barrier_above: None,
        seed: input.seed as i64,
        salt: 29,
    })?;
    for &pixel in &sea_seeds {
        seeds.push(pixel);
        seeded[pixel as usize] = 1;
    }
    let lake_seeds = place_seeds(&SeedRequest {
        width,
        height,
        kind,
        wanted: LAKE,
        area_at: &|pixel| plan.sea(pixel),
        min_area: tuning.lake_area,
        barrier: None,
        avoid_barrier_above: None,
        seed: input.seed as i64,
        salt: 43,
    })?;
    for &pixel in &lake_seeds {
        seeds.push(pixel);
        seeded[pixel as usize] = 1;
    }
    for pixel in seed_missed_components(kind, width, height, &seeded, &mut queue) {
        seeds.push(pixel);
    }
    if seeds.len() > 65_000 {
        return Err(MapError::new(
            "MAP_WORLD_TOO_MANY_PROVINCES",
            "The planned densities need more than 65,000 provinces; raise the province target areas",
            json!({ "provinces": seeds.len() }),
        ));
    }
    let lines: Vec<u8> = (0..total).map(|p| u8::from(kind[p] == LAND && (fields.river_distance[p] == 0 || fields.barrier[p] >= 200))).collect();
    let uses_regions = fields.regions.is_some() || fields.region_id.iter().any(|&v| v != 0);
    let mut labels = weighted_watershed(&WatershedInput {
        width,
        height,
        kind,
        step: &step,
        region_id: if uses_regions { Some(&fields.region_id) } else { None },
        region_penalty: if uses_regions { Some(3_000) } else { None },
        terrain_class: Some(&fields.terrain_class),
        terrain_penalty: Some(30),
        seeds: &seeds,
    });
    let rivers = split_across_lines(fields, &mut labels, MIN_PIECE_PIXELS, &mut queue);
    let straits = split_narrow_straits(fields, &mut labels, &shore, tuning.narrow_strait_px, 12.0f64.max(js_round(tuning.min_province_pixels / 2.0)));
    if rivers > 0 || straits > 0 {
        let mut details = Map::new();
        details.insert("riverSplits".into(), json!(rivers));
        details.insert("straitSplits".into(), json!(straits));
        notes.push(FeaturePartitionDiagnostics {
            code: "MAP_PARTITION_SPLITS".into(),
            severity: FeaturePartitionSeverity::Info,
            message: format!("Cut {rivers} province(s) along rivers or walls and {straits} sea province(s) along narrow straits"),
            details: Some(details),
        });
    }
    let provinces = assemble_world_provinces(
        &ProvinceGeometryInput {
            width,
            height,
            kind,
            group: if uses_regions { Some(&fields.region_id) } else { None },
            line: Some(&lines),
            wall_side: fields.wall_side.as_deref(),
        },
        &labels,
    )?;
    let statistics = province_statistics(&provinces.kind, &provinces.size, expected as usize);
    Ok(FeaturePartitionResult { provinces, barrier, statistics, notes })
}
