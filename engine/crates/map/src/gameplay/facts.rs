//! Facts about the provinces of a generated world that the geography-driven stages share
//! (ADR 0062, 0063), ported from `src/hoi4_agent_tools/map/gameplay/facts.ts`.
//!
//! Which model land, region, sea or lake each province belongs to, how the provinces border each
//! other, and where they lie. Computed from the province raster in single passes, no randomness.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::geo::{GameplayGeography, WorldProvinces};
use crate::relief::geography::{RasterGrid, ResolvedArea, RowStrip, scan_area_strip};

pub const SEA: u8 = 0;
pub const LAND: u8 = 1;
pub const LAKE: u8 = 2;

/// The coarse grid the model's areas are painted on for containment votes.
pub const FACT_GRID_WIDTH: usize = 1_024;

/// `factGrid`: `Math.round` is round-half-up.
pub fn fact_grid(width: usize, height: usize) -> RasterGrid {
    let scale = f64::min(1.0, FACT_GRID_WIDTH as f64 / width as f64);
    RasterGrid {
        width: usize::max(1, (width as f64 * scale + 0.5).floor() as usize),
        height: usize::max(1, (height as f64 * scale + 0.5).floor() as usize),
    }
}

/// `paintAreas`: each cell holds the 1-based position of the last area that covers it (0 for
/// none), so later entries win where areas overlap.
pub fn paint_areas(areas: &[&ResolvedArea], grid: RasterGrid) -> Vec<u16> {
    let mut data = vec![0u16; grid.width * grid.height];
    let strip = RowStrip { y0: 0, y1: grid.height };
    for (position, area) in areas.iter().enumerate() {
        let value = (position + 1) as u16;
        scan_area_strip(area, grid, strip, |y, x0, x1| {
            data[y * grid.width + x0..y * grid.width + x1].fill(value);
        });
    }
    data
}

/// `ProvinceRasterView`.
#[derive(Debug, Clone)]
pub struct ProvinceRasterView {
    pub width: usize,
    pub height: usize,
    /// Province index (0-based) of every pixel.
    pub pixel: Arc<[i32]>,
    pub count: usize,
}

/// `provinceModes`: for every province the value its sampled pixels most often take in a painted
/// raster; 0 when no sample falls on a painted cell. Ties go to the smaller value.
pub fn province_modes(
    view: &ProvinceRasterView,
    raster: &[u16],
    grid: RasterGrid,
    stride: usize,
    only: Option<&dyn Fn(usize) -> bool>,
    min_share: f64,
) -> Vec<i32> {
    let mut votes: HashMap<u64, i32> = HashMap::new();
    let mut samples = vec![0i32; view.count];
    let (width, height) = (view.width, view.height);
    let mut y = 0;
    while y < height {
        let gy = usize::min(grid.height - 1, (((y as f64 + 0.5) * grid.height as f64) / height as f64).floor() as usize);
        let mut x = 0;
        while x < width {
            let gx = usize::min(grid.width - 1, (((x as f64 + 0.5) * grid.width as f64) / width as f64).floor() as usize);
            let value = raster[gy * grid.width + gx];
            let province = view.pixel[y * width + x] as usize;
            x += stride;
            if let Some(only) = only {
                if !only(province) {
                    continue;
                }
            }
            samples[province] += 1;
            if value == 0 {
                continue;
            }
            *votes.entry(province as u64 * 65_536 + u64::from(value)).or_insert(0) += 1;
        }
        y += stride;
    }
    let mut best = vec![0i32; view.count];
    let mut best_votes = vec![0i32; view.count];
    let mut ordered: Vec<(u64, i32)> = votes.into_iter().collect();
    ordered.sort_by_key(|entry| entry.0);
    for (key, count) in ordered {
        let province = (key / 65_536) as usize;
        if count > best_votes[province] && f64::from(count) >= min_share * f64::from(samples[province]) {
            best_votes[province] = count;
            best[province] = (key - province as u64 * 65_536) as i32;
        }
    }
    best
}

/// `BorderStat`: statistics of the border between two provinces over 4-connected pixel pairs.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BorderStat {
    /// Pixel pairs across the border.
    pub count: f64,
    /// Pairs where either pixel is a river pixel.
    pub rivers: f64,
    /// Sum of the absolute height differences across the pairs.
    pub step: f64,
    /// Sum of the larger of the two heights over the pairs.
    pub top: f64,
    pub sum_x: f64,
    pub sum_y: f64,
}

/// `pairKey`.
pub fn pair_key(a: usize, b: usize, count: usize) -> usize {
    if a < b { a * count + b } else { b * count + a }
}

/// `pairOf`.
pub fn pair_of(key: usize, count: usize) -> (usize, usize) {
    let a = key / count;
    (a, key - a * count)
}

/// The border table in insertion order, as a TypeScript `Map<number, BorderStat>` iterates.
#[derive(Debug, Clone, Default)]
pub struct BorderTable {
    index: HashMap<usize, usize>,
    entries: Vec<(usize, BorderStat)>,
}

impl BorderTable {
    pub fn get(&self, key: usize) -> Option<&BorderStat> {
        self.index.get(&key).map(|&at| &self.entries[at].1)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    /// `(key, stat)` in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &BorderStat)> {
        self.entries.iter().map(|(key, stat)| (*key, stat))
    }
    fn entry(&mut self, key: usize) -> &mut BorderStat {
        let at = *self.index.entry(key).or_insert_with(|| {
            self.entries.push((key, BorderStat::default()));
            self.entries.len() - 1
        });
        &mut self.entries[at].1
    }
}

/// `buildBorderTable`: every border between two provinces, wrapping across the east-west seam.
/// Pixel pairs are the right-hand and lower neighbours of each pixel. `rivers` holds `rivers.bmp`
/// indices: 0 to 11 are river pixels.
pub fn build_border_table(view: &ProvinceRasterView, heights: &[u8], rivers: &[u8]) -> BorderTable {
    let (width, height, count) = (view.width, view.height, view.count);
    let pixel = &view.pixel;
    let mut table = BorderTable::default();
    let mut visit = |a: usize, b: usize, p: usize, q: usize| {
        let stat = table.entry(pair_key(a, b, count));
        stat.count += 1.0;
        if rivers[p] <= 11 || rivers[q] <= 11 {
            stat.rivers += 1.0;
        }
        let hp = f64::from(heights[p]);
        let hq = f64::from(heights[q]);
        stat.step += if hp > hq { hp - hq } else { hq - hp };
        stat.top += if hp > hq { hp } else { hq };
        stat.sum_x += (p % width) as f64;
        stat.sum_y += (p / width) as f64;
    };
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let p = row + x;
            let a = pixel[p] as usize;
            let right = row + if x + 1 == width { 0 } else { x + 1 };
            let b = pixel[right] as usize;
            if a != b {
                visit(a, b, p, right);
            }
            if y + 1 < height {
                let c = pixel[p + width] as usize;
                if a != c {
                    visit(a, c, p, p + width);
                }
            }
        }
    }
    table
}

/// `CenterSource`: province sizes and coordinate sums.
pub trait CenterSource {
    fn size(&self, id: usize) -> f64;
    fn sum_x(&self, id: usize) -> f64;
    fn sum_y(&self, id: usize) -> f64;
}

impl CenterSource for WorldProvinces {
    fn size(&self, id: usize) -> f64 {
        self.size[id]
    }
    fn sum_x(&self, id: usize) -> f64 {
        self.sum_x[id]
    }
    fn sum_y(&self, id: usize) -> f64 {
        self.sum_y[id]
    }
}

/// `centerOf`: province centre in pixels.
pub fn center_of(source: &dyn CenterSource, id: usize) -> (f64, f64) {
    let size = source.size(id);
    (source.sum_x(id) / size, source.sum_y(id) / size)
}

/// `wrapDelta`: horizontal difference on a wrapping map.
pub fn wrap_delta(a: f64, b: f64, width: f64) -> f64 {
    let delta = a - b;
    let half = width / 2.0;
    if delta > half {
        delta - width
    } else if delta < -half {
        delta + width
    } else {
        delta
    }
}

/// `distanceOnMap`.
pub fn distance_on_map(ax: f64, ay: f64, bx: f64, by: f64, width: f64) -> f64 {
    let dx = wrap_delta(ax, bx, width);
    let dy = ay - by;
    (dx * dx + dy * dy).sqrt()
}

/// `ProvinceFeatures`: which land, region, sea or lake of the model each province belongs to.
/// Each entry is an index or -1.
#[derive(Debug, Clone)]
pub struct ProvinceFeatures {
    /// Index into `geography.lands` of the land holding most of the province, or -1.
    pub land: Vec<i32>,
    /// Index into `geography.regions` (those with an area), or -1.
    pub region: Vec<i32>,
    /// Index into `geography.seas` for sea provinces, or -1.
    pub sea: Vec<i32>,
    /// Index into `geography.lakes` for lake and inland-sea provinces, or -1.
    pub lake: Vec<i32>,
}

/// `provinceFeatures`.
pub fn province_features(geography: &GameplayGeography, view: &ProvinceRasterView, kind: &[u8]) -> ProvinceFeatures {
    let grid = fact_grid(view.width, view.height);
    let land_areas: Vec<&ResolvedArea> = geography.lands.iter().map(|land| &land.area).collect();
    let land_raster = paint_areas(&land_areas, grid);
    let mut region_index = Vec::new();
    let mut region_areas: Vec<&ResolvedArea> = Vec::new();
    for (position, region) in geography.regions.iter().enumerate() {
        if let Some(area) = &region.area {
            region_index.push(position);
            region_areas.push(area);
        }
    }
    let region_raster = paint_areas(&region_areas, grid);
    let sea_areas: Vec<&ResolvedArea> = geography.seas.iter().map(|sea| &sea.area).collect();
    let sea_raster = paint_areas(&sea_areas, grid);
    let lake_areas: Vec<&ResolvedArea> = geography.lakes.iter().map(|lake| &lake.area).collect();
    let lake_raster = paint_areas(&lake_areas, grid);
    let is_land = |province: usize| kind[province] == LAND;
    let is_sea = |province: usize| kind[province] == SEA;
    let lands = province_modes(view, &land_raster, grid, 3, Some(&is_land), 0.0);
    let regions = province_modes(view, &region_raster, grid, 3, Some(&is_land), 0.0);
    let seas = province_modes(view, &sea_raster, grid, 3, Some(&is_sea), 0.0);
    let not_land = |province: usize| kind[province] != LAND;
    let lakes = province_modes(view, &lake_raster, grid, 3, Some(&not_land), 0.5);
    let mut out = ProvinceFeatures {
        land: vec![-1; view.count],
        region: vec![-1; view.count],
        sea: vec![-1; view.count],
        lake: vec![-1; view.count],
    };
    for province in 0..view.count {
        if lands[province] > 0 {
            out.land[province] = lands[province] - 1;
        }
        if regions[province] > 0 {
            out.region[province] = region_index[(regions[province] - 1) as usize] as i32;
        }
        // Water inside a lake polygon belongs to the lake (an inland sea), not to the sea drawn under it.
        if seas[province] > 0 && lakes[province] == 0 {
            out.sea[province] = seas[province] - 1;
        }
        if lakes[province] > 0 {
            out.lake[province] = lakes[province] - 1;
        }
    }
    out
}

/// `nearestProvince`: the nearest province to a pixel position among `candidates`, by centre
/// distance (the first on a tie).
pub fn nearest_province(source: &dyn CenterSource, width: f64, candidates: &[usize], x: f64, y: f64) -> Option<usize> {
    let mut best = None;
    let mut best_distance = f64::INFINITY;
    for &id in candidates {
        let (cx, cy) = center_of(source, id);
        let d = distance_on_map(cx, cy, x, y, width);
        if d < best_distance {
            best_distance = d;
            best = Some(id);
        }
    }
    best
}

/// `provinceViewOf`.
pub fn province_view_of(provinces: &WorldProvinces, width: usize, height: usize) -> ProvinceRasterView {
    ProvinceRasterView { width, height, pixel: Arc::clone(&provinces.pixel), count: provinces.kind.len() }
}

/// `collectContacts`: pixels of province `a` that touch province `b` (4-connected), for each
/// requested ordered key `a * count + b`. One pass over the raster.
pub fn collect_contacts(view: &ProvinceRasterView, wanted: &HashSet<usize>) -> HashMap<usize, Vec<usize>> {
    let (width, height, count) = (view.width, view.height, view.count);
    let pixel = &view.pixel;
    let mut out: HashMap<usize, Vec<usize>> = HashMap::new();
    if wanted.is_empty() {
        return out;
    }
    let mut touch = |own: usize, other: usize, at: usize| {
        let key = own * count + other;
        if !wanted.contains(&key) {
            return;
        }
        let list = out.entry(key).or_default();
        if list.last() != Some(&at) {
            list.push(at);
        }
    };
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let p = row + x;
            let a = pixel[p] as usize;
            let right = row + if x + 1 == width { 0 } else { x + 1 };
            let b = pixel[right] as usize;
            if a != b {
                touch(a, b, p);
                touch(b, a, right);
            }
            if y + 1 < height {
                let q = p + width;
                let c = pixel[q] as usize;
                if a != c {
                    touch(a, c, p);
                    touch(c, a, q);
                }
            }
        }
    }
    out
}

/// `ClosestApproach`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClosestApproach {
    /// Pixel distance between the nearest pair.
    pub gap: f64,
    pub from: (usize, usize),
    pub to: (usize, usize),
}

/// `closestApproach`: the nearest pair of pixels between two contact lists, subsampled to at
/// most `limit` each (TS default 300).
pub fn closest_approach(left: &[usize], right: &[usize], width: usize, limit: usize) -> Option<ClosestApproach> {
    if left.is_empty() || right.is_empty() {
        return None;
    }
    let step_l = usize::max(1, left.len().div_ceil(limit));
    let step_r = usize::max(1, right.len().div_ceil(limit));
    let mut best = f64::INFINITY;
    let (mut best_l, mut best_r) = (0usize, 0usize);
    let mut i = 0;
    while i < left.len() {
        let lx = (left[i] % width) as f64;
        let ly = (left[i] / width) as f64;
        let mut j = 0;
        while j < right.len() {
            let dx = wrap_delta(lx, (right[j] % width) as f64, width as f64);
            let dy = ly - (right[j] / width) as f64;
            let d = dx * dx + dy * dy;
            if d < best {
                best = d;
                best_l = left[i];
                best_r = right[j];
            }
            j += step_r;
        }
        i += step_l;
    }
    Some(ClosestApproach { gap: best.sqrt(), from: (best_l % width, best_l / width), to: (best_r % width, best_r / width) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_delta_takes_the_short_way_round() {
        assert_eq!(wrap_delta(1.0, 9.0, 10.0), 2.0);
        assert_eq!(wrap_delta(9.0, 1.0, 10.0), -2.0);
        assert_eq!(wrap_delta(4.0, 2.0, 10.0), 2.0);
    }

    #[test]
    fn border_table_counts_pairs_across_the_seam() {
        // 4x1 raster: provinces 0 0 1 1; the seam joins the last pixel (1) to the first (0).
        let view = ProvinceRasterView { width: 4, height: 1, pixel: Arc::from(vec![0, 0, 1, 1]), count: 2 };
        let table = build_border_table(&view, &[10, 10, 30, 50], &[255, 255, 255, 0]);
        let stat = table.get(pair_key(0, 1, 2)).expect("border");
        assert_eq!(stat.count, 2.0);
        assert_eq!(stat.rivers, 1.0);
        assert_eq!(stat.step, 20.0 + 40.0);
    }

    #[test]
    fn closest_approach_measures_across_the_seam() {
        let found = closest_approach(&[0], &[9], 10, 300).expect("pair");
        assert_eq!(found.gap, 1.0);
        assert_eq!(closest_approach(&[], &[1], 10, 300), None);
    }

    #[test]
    fn fact_grid_scales_wide_maps_down() {
        assert_eq!(fact_grid(2_048, 1_024), RasterGrid { width: 1_024, height: 512 });
        assert_eq!(fact_grid(100, 50), RasterGrid { width: 100, height: 50 });
    }
}
