//! Per-province measurements the development, port and naming stages read, ported from
//! `src/hoi4_agent_tools/map/gameplay/metrics.ts`: heights, rivers, the share of valley and
//! mountain, and the fertility the model states (or the terrain implies). One pass over the
//! pixels; no randomness.

use super::facts::{LAND, ProvinceRasterView, SEA, fact_grid};
use super::prepare::PrepareInput;
use crate::relief::geography::{RowStrip, scan_area_strip};

/// `ProvinceMetrics`. The `f32` fields are `Float32Array`s in TypeScript.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvinceMetrics {
    /// Mean heightmap value of the province's pixels.
    pub mean_height: Vec<f32>,
    /// River pixels (index 0 to 11) inside the province.
    pub river_pixels: Vec<u32>,
    /// Widest river index (3 to 11) inside the province, 0 for none.
    pub river_width: Vec<u8>,
    /// Widest river index of a river pixel next to sea, 0 for none (a river mouth).
    pub mouth_width: Vec<u8>,
    /// Mean valley cut, 0 to 1.
    pub valley: Vec<f32>,
    /// Mean mountain share, 0 to 1.
    pub mountain: Vec<f32>,
    /// Fertility 0 to 1 the model states; NaN where it states none.
    pub stated: Vec<f32>,
}

/// `BIOME_FERTILITY`: fertility of a biome kind when the model gives none.
pub fn biome_fertility(biome: &str) -> f64 {
    match biome {
        "farmland" => 0.9,
        "plains" => 0.7,
        "steppe" => 0.5,
        "forest" => 0.5,
        "hills" => 0.4,
        "jungle" => 0.35,
        "marsh" => 0.25,
        "tundra" => 0.15,
        "desert" => 0.1,
        "ice" => 0.02,
        _ => f64::NAN,
    }
}

/// `TERRAIN_FERTILITY`: fertility of a province terrain when nothing else is known.
pub fn terrain_fertility(terrain: &str) -> Option<f64> {
    Some(match terrain {
        "plains" => 0.7,
        "urban" => 0.6,
        "forest" => 0.55,
        "hills" => 0.4,
        "jungle" => 0.35,
        "marsh" => 0.25,
        "desert" => 0.12,
        "mountain" => 0.15,
        "lakes" => 0.0,
        "ocean" => 0.0,
        _ => return None,
    })
}

/// `computeMetrics`.
pub fn compute_metrics(input: &PrepareInput, view: &ProvinceRasterView) -> ProvinceMetrics {
    let (width, height) = (input.width, input.height);
    let count = view.count;
    let kind = &input.provinces.kind;
    let mut height_sum = vec![0f64; count];
    let mut size = vec![0f64; count];
    let mut river_pixels = vec![0u32; count];
    let mut river_width = vec![0u8; count];
    let mut mouth_width = vec![0u8; count];
    let mut valley_sum = vec![0f64; count];
    let mut mountain_sum = vec![0f64; count];
    let valley = input.fields.as_ref().map(|f| &f.valley);
    let mountain = input.fields.as_ref().map(|f| &f.mountain);
    let rivers = &input.river_bitmap;
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let p = row + x;
            let id = view.pixel[p] as usize;
            size[id] += 1.0;
            height_sum[id] += f64::from(input.heights[p]);
            if let Some(valley) = valley {
                valley_sum[id] += f64::from(valley.data[(y >> 1) * valley.width + (x >> 1)]);
            }
            if let Some(mountain) = mountain {
                mountain_sum[id] += f64::from(mountain.data[(y >> 1) * mountain.width + (x >> 1)]);
            }
            let river = rivers[p];
            if river > 11 {
                continue;
            }
            river_pixels[id] += 1;
            let index = if river < 3 { 3 } else { river };
            if index > river_width[id] {
                river_width[id] = index;
            }
            let touching = (x > 0 && kind[view.pixel[p - 1] as usize] == SEA)
                || (x + 1 < width && kind[view.pixel[p + 1] as usize] == SEA)
                || (y > 0 && kind[view.pixel[p - width] as usize] == SEA)
                || (y + 1 < height && kind[view.pixel[p + width] as usize] == SEA);
            if touching && index > mouth_width[id] {
                mouth_width[id] = index;
            }
        }
    }
    let mut mean_height = vec![0f32; count];
    let mut valley_mean = vec![0f32; count];
    let mut mountain_mean = vec![0f32; count];
    for id in 0..count {
        let n = f64::max(1.0, size[id]);
        mean_height[id] = (height_sum[id] / n) as f32;
        valley_mean[id] = (valley_sum[id] / n / 255.0) as f32;
        mountain_mean[id] = (mountain_sum[id] / n / 255.0) as f32;
    }
    // Fertility the model states: land defaults, then biomes from low to high priority.
    let grid = fact_grid(width, height);
    let mut cells = vec![f32::NAN; grid.width * grid.height];
    let whole = RowStrip { y0: 0, y1: grid.height };
    let mut paint = |area: &crate::relief::geography::ResolvedArea, value: f64| {
        scan_area_strip(area, grid, whole, |y, x0, x1| {
            cells[y * grid.width + x0..y * grid.width + x1].fill(value as f32);
        });
    };
    for land in &input.geography.lands {
        if let Some(fertility) = land.fertility {
            paint(&land.area, fertility);
        }
    }
    for biome in &input.geography.biomes {
        paint(&biome.area, biome.fertility.unwrap_or_else(|| biome_fertility(&biome.biome)));
    }
    let mut samples = vec![0u32; count];
    let mut valued = vec![0u32; count];
    let mut total = vec![0f64; count];
    let stride = 3;
    let mut y = 0;
    while y < height {
        let gy = usize::min(grid.height - 1, (((y as f64 + 0.5) * grid.height as f64) / height as f64).floor() as usize);
        let mut x = 0;
        while x < width {
            let id = view.pixel[y * width + x] as usize;
            if kind[id] == LAND {
                samples[id] += 1;
                let gx = usize::min(grid.width - 1, (((x as f64 + 0.5) * grid.width as f64) / width as f64).floor() as usize);
                let value = cells[gy * grid.width + gx];
                if !value.is_nan() {
                    valued[id] += 1;
                    total[id] += f64::from(value);
                }
            }
            x += stride;
        }
        y += stride;
    }
    let mut stated = vec![f32::NAN; count];
    for id in 0..count {
        if kind[id] == LAND && samples[id] > 0 && valued[id] * 2 >= samples[id] {
            stated[id] = (total[id] / f64::from(valued[id])) as f32;
        }
    }
    ProvinceMetrics { mean_height, river_pixels, river_width, mouth_width, valley: valley_mean, mountain: mountain_mean, stated }
}

/// `fertilityOf`: the model's statement, else the terrain's, plus valley and slope.
pub fn fertility_of(metrics: &ProvinceMetrics, province: usize, terrain: &str) -> f64 {
    let stated = f64::from(metrics.stated[province]);
    let mut value = if stated.is_nan() { terrain_fertility(terrain).unwrap_or(0.4) } else { stated };
    value += 0.2 * f64::from(metrics.valley[province]);
    let high = f64::from(metrics.mean_height[province]) - 140.0;
    if high > 0.0 {
        value -= f64::min(0.3, high / 300.0);
    }
    f64::max(0.0, f64::min(1.0, value))
}
