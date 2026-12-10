//! Ported from `src/hoi4_agent_tools/map/relief/land.ts`.
//!
//! Land, sea and lake raster from the resolved geography model (ADR 0056). Lands and lakes are
//! rasterised from their polygons with a seeded fractal displacement bounded by the land's
//! `coastDetail`, so a coast gets bays and headlands the model's few vertices cannot hold. Land
//! beats sea and a lake carves land, as `ResolvedGeography.surfaceAt` defines.

use super::geography::{RasterGrid, ResolvedArea, ResolvedGeography, RowStrip, scan_area_strip, typed_fill};
use super::grid::{LAKE, LAND, SEA, label_components};
use super::math::{clamp, fractal2};

/// The TS `signal` option is dropped: the engine has its own cancellation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KindRasterOptions {
    pub width: usize,
    pub height: usize,
    pub seed: f64,
}

/// Displacement of a full-detail coast in map widths; scaled by the land's `coastDetail`.
pub const COAST_DISPLACEMENT: f64 = 0.005;
/// Lakes follow their outline closely: they use this share of the default displacement.
const LAKE_DISPLACEMENT_SHARE: f64 = 0.3;
/// Land fragments below this size sink; enclosed sea below it fills (pixels).
pub const SPECK_PIXELS: usize = 24;

struct AreaMask {
    x0: i64,
    y0: i64,
    width: i64,
    height: i64,
    mask: Vec<u8>,
}

fn area_mask(area: &ResolvedArea, grid: RasterGrid) -> AreaMask {
    let (gw, gh) = (grid.width as f64, grid.height as f64);
    let x0 = f64::max(0.0, (area.bounds.x0 * gw).floor() - 1.0) as i64;
    let y0 = f64::max(0.0, (area.bounds.y0 * gh).floor() - 1.0) as i64;
    let x1 = f64::min(gw, (area.bounds.x1 * gw).ceil() + 1.0) as i64;
    let y1 = f64::min(gh, (area.bounds.y1 * gh).ceil() + 1.0) as i64;
    let width = (x1 - x0).max(0);
    let height = (y1 - y0).max(0);
    let mut mask = vec![0_u8; (width * height) as usize];
    if width > 0 && height > 0 {
        scan_area_strip(area, grid, RowStrip { y0: y0 as usize, y1: y1 as usize }, |y, xa, xb| {
            let row = (y as i64 - y0) * width - x0;
            typed_fill(&mut mask, 1, row + (xa as i64).max(x0), row + (xb as i64).min(x1));
        });
    }
    AreaMask { x0, y0, width, height, mask }
}

/// Stamp `value` where the displaced sample of the area is inside it.
fn stamp(target: &mut [u8], area: &ResolvedArea, grid: RasterGrid, value: u8, amplitude: f64, seed: f64) {
    let raster = area_mask(area, grid);
    if raster.width == 0 || raster.height == 0 {
        return;
    }
    let (gw, gh) = (grid.width as i64, grid.height as i64);
    let reach = amplitude.ceil() as i64;
    let xa = (raster.x0 - reach).max(0);
    let ya = (raster.y0 - reach).max(0);
    let xb = gw.min(raster.x0 + raster.width + reach);
    let yb = gh.min(raster.y0 + raster.height + reach);
    let wavelength = f64::max(24.0, 0.04 * grid.width as f64);
    for y in ya..yb {
        for x in xa..xb {
            let mut sx = x;
            let mut sy = y;
            if amplitude > 0.0 {
                let (fx, fy) = (x as f64, y as f64);
                let dx = clamp((fractal2(seed + 501.0, fx, fy, wavelength, 5) - 0.5) * 2.6, -1.0, 1.0);
                let dy = clamp((fractal2(seed + 503.0, fx, fy, wavelength, 5) - 0.5) * 2.6, -1.0, 1.0);
                sx = (fx + 0.5 + dx * amplitude).floor() as i64;
                sy = (fy + 0.5 + dy * amplitude).floor() as i64;
            }
            let mx = sx - raster.x0;
            let my = sy - raster.y0;
            if mx < 0 || my < 0 || mx >= raster.width || my >= raster.height {
                continue;
            }
            if raster.mask[(my * raster.width + mx) as usize] == 0 {
                continue;
            }
            target[(y * gw + x) as usize] = value;
        }
    }
}

/// Sink land fragments and fill enclosed sea below `SPECK_PIXELS`; lakes are untouched.
pub fn remove_specks(kind: &mut [u8], width: usize, height: usize) {
    let lands = label_components(width, height, |index| kind[index] == LAND);
    for (cell, &id) in kind.iter_mut().zip(&lands.label) {
        if id >= 0 && lands.sizes[id as usize] < SPECK_PIXELS {
            *cell = SEA;
        }
    }
    let seas = label_components(width, height, |index| kind[index] == SEA);
    // Components touching the border; -1 (not sea) is never consulted below.
    let mut open = vec![false; seas.sizes.len()];
    let mut mark = |label: i32| {
        if label >= 0 {
            open[label as usize] = true;
        }
    };
    for x in 0..width {
        mark(seas.label[x]);
        mark(seas.label[(height - 1) * width + x]);
    }
    for y in 0..height {
        mark(seas.label[y * width]);
        mark(seas.label[y * width + width - 1]);
    }
    for (cell, &id) in kind.iter_mut().zip(&seas.label) {
        if id >= 0 && !open[id as usize] && seas.sizes[id as usize] < SPECK_PIXELS {
            *cell = LAND;
        }
    }
}

/// Rasterise lands and lakes of the model: 0 sea, 1 land, 2 lake. Seas need no raster: water is
/// what no land claims.
pub fn rasterize_geography_kind(geography: &ResolvedGeography, options: &KindRasterOptions) -> Vec<u8> {
    let grid = RasterGrid { width: options.width, height: options.height };
    let mut kind = vec![0_u8; grid.width * grid.height];
    for land in &geography.lands {
        let amplitude = land.coast_detail * COAST_DISPLACEMENT * grid.width as f64;
        stamp(&mut kind, &land.area, grid, LAND, amplitude, options.seed);
    }
    remove_specks(&mut kind, grid.width, grid.height);
    overlay_geography_lakes(&mut kind, geography, options);
    kind
}

/// Lakes of the model carve whatever surface lies under them (a reference picture's land too).
pub fn overlay_geography_lakes(kind: &mut [u8], geography: &ResolvedGeography, options: &KindRasterOptions) {
    let grid = RasterGrid { width: options.width, height: options.height };
    let amplitude = 0.5 * COAST_DISPLACEMENT * LAKE_DISPLACEMENT_SHARE * grid.width as f64;
    for lake in &geography.lakes {
        stamp(kind, &lake.area, grid, LAKE, amplitude, options.seed + 17.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relief::geography::{GeoPoint, GeographyFrame, LakeGameplay, LakeShape, LakeTag, LandTag, ResolvedLake, ResolvedLand, ResolvedRing};

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> ResolvedArea {
        ResolvedArea::from_rings(vec![ResolvedRing::oriented(vec![x0, x1, x1, x0], vec![y0, y0, y1, y1], true)], Vec::new()).unwrap()
    }

    fn land(id: &str, area: ResolvedArea, coast_detail: f64) -> ResolvedLand {
        ResolvedLand {
            id: id.into(),
            kind: LandTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area,
            land_kind: None,
            region_id: None,
            region_source: None,
            biome: None,
            fertility: None,
            elevation_base: 0.2,
            coast_detail,
        }
    }

    #[test]
    fn specks_sink_and_enclosed_puddles_fill() {
        let (width, height) = (12, 12);
        let mut kind = vec![SEA; width * height];
        // A 2 x 2 islet sinks.
        kind[13] = LAND;
        kind[14] = LAND;
        kind[25] = LAND;
        kind[26] = LAND;
        // A 6 x 6 block with a one-pixel hole: the hole fills.
        for y in 5..11 {
            for x in 5..11 {
                kind[y * width + x] = LAND;
            }
        }
        kind[7 * width + 7] = SEA;
        kind[0] = LAKE;
        remove_specks(&mut kind, width, height);
        assert_eq!(kind[13], SEA);
        assert_eq!(kind[7 * width + 7], LAND);
        assert_eq!(kind[0], LAKE);
        assert_eq!(kind.iter().filter(|&&k| k == LAND).count(), 36);
    }

    #[test]
    fn rasterises_land_without_displacement_exactly() {
        let frame = GeographyFrame { width: 40, height: 40 };
        let mut geography = ResolvedGeography::empty(frame);
        geography.lands.push(land("a", square(0.25, 0.25, 0.75, 0.75), 0.0));
        geography.lakes.push(ResolvedLake {
            id: "l".into(),
            kind: LakeTag,
            name: None,
            tags: Vec::new(),
            note: None,
            area: ResolvedArea::disc(GeoPoint { x: 0.5, y: 0.5 }, 0.1, frame),
            shape: LakeShape::Disc,
            depth_class: "shallow".into(),
            outflow_id: None,
            gameplay: LakeGameplay::Lake,
            land_id: None,
        });
        let kind = rasterize_geography_kind(&geography, &KindRasterOptions { width: 40, height: 40, seed: 3.0 });
        // The square covers pixel centres 10..30 on each axis.
        assert_eq!(kind[10 * 40 + 10], LAND);
        assert_eq!(kind[9 * 40 + 10], SEA);
        assert_eq!(kind[29 * 40 + 29], LAND);
        assert_eq!(kind[30 * 40 + 29], SEA);
        assert_eq!(kind[20 * 40 + 20], LAKE);
        let lake = kind.iter().filter(|&&k| k == LAKE).count();
        assert!((40..=60).contains(&lake), "a disc of radius 4 pixels, displaced slightly: {lake}");
    }

    #[test]
    fn displaced_coasts_stay_within_the_amplitude_and_are_seeded() {
        let frame = GeographyFrame { width: 200, height: 100 };
        let mut geography = ResolvedGeography::empty(frame);
        geography.lands.push(land("a", square(0.3, 0.3, 0.7, 0.7), 1.0));
        let options = KindRasterOptions { width: 200, height: 100, seed: 9.0 };
        let kind = rasterize_geography_kind(&geography, &options);
        assert_eq!(kind, rasterize_geography_kind(&geography, &options));
        // Amplitude is 1 pixel: rows and columns two pixels outside the square are sea.
        for (index, &k) in kind.iter().enumerate() {
            let (x, y) = (index % 200, index / 200);
            if !(58..142).contains(&x) || !(28..72).contains(&y) {
                assert_eq!(k, SEA, "pixel {x},{y}");
            }
        }
        assert_eq!(kind[50 * 200 + 100], LAND);
    }
}
