//! Ported from `src/hoi4_agent_tools/map/relief/checks.ts`.
//!
//! Self-checks of the synthesised terrain (ADR 0056). They read only the finished rasters and the
//! resolved model, so they would also catch a regression in the generator. Findings are notes with
//! `MAP_RELIEF_*`, `MAP_RANGE_*`, `MAP_PASS_*`, `MAP_VOLCANO_*` and `MAP_RIVER_*` codes.
//!
//! The checks read range tables through `RangeTableView` (borrowed slices of the fields they
//! read); `RangeTable::view` in `macro_relief` builds one from a synthesised table.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::fields::ReliefStatistics;
use super::geography::{RasterGrid, ResolvedGeography, sample_along};
use super::grid::LAND;
use super::macro_relief::CREST_WANDER_SHARE;
use super::math::js_round;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReliefSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReliefNote {
    pub code: String,
    pub severity: ReliefSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// One pass saddle of a `RangeTable` (`RangeTable.passes[]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangePassView<'a> {
    pub id: &'a str,
    pub at: f64,
    pub half_length: f64,
    pub depth: f64,
}

/// The fields of a macro-relief `RangeTable` the checks read.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeTableView<'a> {
    pub id: &'a str,
    /// Number of entries in every table; entry `k` is at arc fraction `k / (count - 1)`.
    pub count: usize,
    /// Length of the path in map widths.
    pub length: f64,
    /// Requested crest height (map values) along the path.
    pub crest: &'a [f32],
    /// Mean base height under the path before the range was added.
    pub base: &'a [f32],
    pub passes: Vec<RangePassView<'a>>,
}

/// The quantised heights and kinds of the map.
#[derive(Debug, Clone, Copy)]
pub struct HeightRaster<'a> {
    pub width: usize,
    pub height: usize,
    pub kind: &'a [u8],
    pub heights: &'a [u8],
}

/// Highest quantised height within `radius` pixels of a point; -1 when the point is not land.
fn max_around(raster: &HeightRaster, cx: f64, cy: f64, radius: f64) -> i32 {
    let (width, height) = (raster.width as i64, raster.height as i64);
    let px = (width - 1).min((cx.floor() as i64).max(0));
    let py = (height - 1).min((cy.floor() as i64).max(0));
    if raster.kind[(py * width + px) as usize] != LAND {
        return -1;
    }
    let mut best = 0_i32;
    let r = radius.ceil() as i64;
    for dy in -r..=r {
        let y = py + dy;
        if y < 0 || y >= height {
            continue;
        }
        for dx in -r..=r {
            let x = px + dx;
            if x < 0 || x >= width || ((dx * dx + dy * dy) as f64) > radius * radius {
                continue;
            }
            let index = (y * width + x) as usize;
            if raster.kind[index] != LAND {
                continue;
            }
            if i32::from(raster.heights[index]) > best {
                best = i32::from(raster.heights[index]);
            }
        }
    }
    best
}

/// True where a pass saddle lies within `margin` of arc fraction `t`.
fn in_pass_window(table: &RangeTableView, t: f64, margin: f64) -> bool {
    table.passes.iter().any(|pass| (t - pass.at).abs() * table.length <= pass.half_length * margin)
}

/// Crest, pass and volcano checks against the quantised heights. `MAP_PASS_NOT_LOWER` is an error:
/// a gate that is not a gap would block a route the model declares.
pub fn check_ranges_and_features(
    geography: &ResolvedGeography,
    tables: &[RangeTableView],
    raster: &HeightRaster,
    peak_of: &dyn Fn(f64) -> f64,
    volcano_peak: &dyn Fn(f64) -> f64,
) -> Vec<ReliefNote> {
    let mut notes = Vec::new();
    let frame = RasterGrid { width: raster.width, height: raster.height };
    let model_frame = RasterGrid::from(geography.frame);
    let (rw, rh) = (raster.width as f64, raster.height as f64);
    for range in &geography.ranges {
        let Some(table) = tables.iter().find(|candidate| candidate.id == range.id) else { continue };
        let samples = 8.max(64.min(table.count / 8));
        let mut measured = 0_u32;
        let mut low = 0_u32;
        let mut worst = 1.0;
        let mut worst_at = 0.0;
        for k in 0..samples {
            let t = 0.04 + (0.92 * k as f64) / (samples - 1) as f64;
            if in_pass_window(table, t, 1.5) {
                continue;
            }
            let sample = sample_along(&range.path, model_frame, t);
            let radius = f64::max(3.0, CREST_WANDER_SHARE * 1.2 * sample.half_width * rw);
            let found = max_around(raster, sample.x * rw, sample.y * rh, radius);
            if found < 0 {
                continue;
            }
            let target = peak_of(sample.peak);
            measured += 1;
            let ratio = f64::from(found) / target;
            if ratio < 0.9 {
                low += 1;
            }
            if ratio < worst {
                worst = ratio;
                worst_at = t;
            }
        }
        if measured >= 4 && f64::from(low) / f64::from(measured) > 0.2 {
            notes.push(ReliefNote {
                code: "MAP_RANGE_CREST_LOW".into(),
                severity: ReliefSeverity::Warning,
                message: format!(
                    "Range {} reaches less than 90% of its requested crest height along {low} of {measured} sampled points (worst {}% at {}% of its length); a plateau, lake or the coast may overlap it",
                    range.id,
                    js_round(worst * 100.0),
                    js_round(worst_at * 100.0)
                ),
                details: Some(json!({
                    "rangeId": range.id,
                    "sampled": measured,
                    "low": low,
                    "worstRatio": js_round(worst * 100.0) / 100.0,
                })),
            });
        }
    }
    for pass in &geography.passes {
        let range = geography.get_range(&pass.range_id);
        let table = tables.iter().find(|candidate| candidate.id == pass.range_id);
        let (Some(range), Some(table)) = (range, table) else { continue };
        if pass.depth < 0.15 {
            continue;
        }
        let Some(entry) = table.passes.iter().find(|candidate| candidate.id == pass.id) else { continue };
        let reach = (entry.half_length * 1.5) / table.length;
        let at = pass.at;
        let probe = |t: f64| {
            let sample = sample_along(&range.path, frame, t);
            let radius = f64::max(3.0, CREST_WANDER_SHARE * 1.2 * sample.half_width * rw);
            max_around(raster, sample.x * rw, sample.y * rh, radius)
        };
        if at - reach < 0.0 || at + reach > 1.0 {
            continue;
        }
        let center = probe(at);
        let before = probe(at - reach);
        let after = probe(at + reach);
        if center < 0 || before < 0 || after < 0 {
            continue;
        }
        let last = table.count as f64 - 1.0;
        let kmid = f64::min(last, js_round(at * last)) as usize;
        let expected = f64::max(0.0, f64::from(table.crest[kmid]) - f64::from(table.base[kmid])) * pass.depth;
        if f64::from(center) >= f64::from(before.min(after)) - 0.25 * expected {
            notes.push(ReliefNote {
                code: "MAP_PASS_NOT_LOWER".into(),
                severity: ReliefSeverity::Error,
                message: format!(
                    "Pass {} through range {} is not lower than the crest either side of it ({center} against {before} and {after})",
                    pass.id, pass.range_id
                ),
                details: Some(json!({
                    "passId": pass.id,
                    "rangeId": pass.range_id,
                    "passHeight": center,
                    "flanks": [before, after],
                })),
            });
        }
    }
    // `volcanoPeak` is unused in TS too (`void volcanoPeak`).
    let _ = volcano_peak;
    let (width, height) = (raster.width as i64, raster.height as i64);
    for volcano in &geography.volcanoes {
        let cx = volcano.at.x * rw;
        let cy = volcano.at.y * rh;
        let (fx, fy) = (cx.floor() as i64, cy.floor() as i64);
        // An index outside the raster reads `undefined` in TS: the volcano is not on land.
        let centre_index = fy * width + fx;
        let centre_index = (0..raster.heights.len() as i64).contains(&centre_index).then_some(centre_index as usize);
        let crater = volcano.crater * rw;
        let mut ring = 0_i32;
        let r = (crater * 1.6).ceil() as i64;
        for dy in -r..=r {
            for dx in -r..=r {
                let d = ((dx * dx + dy * dy) as f64).sqrt();
                if d < crater * 0.8 || d > crater * 1.6 {
                    continue;
                }
                let x = fx + dx;
                let y = fy + dy;
                if x < 0 || y < 0 || x >= width || y >= height {
                    continue;
                }
                let value = i32::from(raster.heights[(y * width + x) as usize]);
                if value > ring {
                    ring = value;
                }
            }
        }
        let Some(centre_index) = centre_index else { continue };
        let centre = i32::from(raster.heights[centre_index]);
        if raster.kind[centre_index] == LAND && ring - centre < 3 {
            notes.push(ReliefNote {
                code: "MAP_VOLCANO_NO_CRATER".into(),
                severity: ReliefSeverity::Warning,
                message: format!("Volcano {} has no crater at its centre ({centre} against a rim of {ring}); widen its crater or its radius", volcano.id),
                details: Some(json!({ "volcanoId": volcano.id, "centre": centre, "rim": ring })),
            });
        }
    }
    notes
}

/// Percentiles and the mean central step of the land heights.
pub fn relief_statistics(raster: &HeightRaster) -> ReliefStatistics {
    let HeightRaster { width, height, kind, heights } = *raster;
    let mut histogram = [0.0_f64; 256];
    let mut land_pixels = 0.0;
    let mut maximum = 0_u8;
    let mut step_sum = 0.0;
    let mut step_count = 0.0;
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            if kind[index] != LAND {
                continue;
            }
            land_pixels += 1.0;
            let value = heights[index];
            histogram[usize::from(value)] += 1.0;
            if value > maximum {
                maximum = value;
            }
            // Central height step of the half-resolution map: four full-resolution pixels apart.
            if x & 1 == 0 && y & 1 == 0 && x >= 2 && x + 2 < width && y >= 2 && y + 2 < height {
                let gx = f64::from(heights[index + 2]) - f64::from(heights[index - 2]);
                let gy = f64::from(heights[index + 2 * width]) - f64::from(heights[index - 2 * width]);
                step_sum += (gx.abs() + gy.abs()) / 2.0;
                step_count += 1.0;
            }
        }
    }
    let percentile = |share: f64| -> f64 {
        let target = land_pixels * share;
        let mut seen = 0.0;
        for (value, count) in histogram.iter().enumerate() {
            seen += count;
            if seen >= target {
                return value as f64;
            }
        }
        255.0
    };
    ReliefStatistics {
        land_pixels,
        median: if land_pixels == 0.0 { 0.0 } else { percentile(0.5) },
        p99: if land_pixels == 0.0 { 0.0 } else { percentile(0.99) },
        maximum: f64::from(maximum),
        mean_step: if step_count == 0.0 { 0.0 } else { step_sum / step_count },
    }
}

/// `straightRiverShare`'s result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiverShare {
    pub river: usize,
    pub straight: usize,
}

/// Share of river pixels whose neighbourhood of 20 pixels either way along the river lies within
/// `tolerance` pixels of one straight line: the measure of rivers that run as if drawn with a ruler.
/// The base game measures 1.1% (staircase diagonals count as straight, as they look it). Only pixels
/// with exactly two river neighbours are walked, so confluences and mouths are never counted.
/// TS defaults: `tolerance = 1.5`, `half = 20`.
pub fn straight_river_share(bitmap: &[u8], width: usize, height: usize, tolerance: f64, half: usize) -> RiverShare {
    let is_river = |x: usize, y: usize| bitmap[y * width + x] <= 11;
    let neighbours = |x: usize, y: usize, out: &mut [usize; 4]| -> usize {
        let mut count = 0;
        if x + 1 < width && is_river(x + 1, y) {
            out[count] = y * width + x + 1;
            count += 1;
        }
        if x > 0 && is_river(x - 1, y) {
            out[count] = y * width + x - 1;
            count += 1;
        }
        if y + 1 < height && is_river(x, y + 1) {
            out[count] = (y + 1) * width + x;
            count += 1;
        }
        if y > 0 && is_river(x, y - 1) {
            out[count] = (y - 1) * width + x;
            count += 1;
        }
        count
    };
    let mut river = 0;
    let mut straight = 0;
    let mut around = [0_usize; 4];
    let mut ahead = [0_usize; 4];
    let mut points = vec![0_usize; 2 * half + 1];
    for y in 0..height {
        for x in 0..width {
            if !is_river(x, y) {
                continue;
            }
            river += 1;
            if neighbours(x, y, &mut around) != 2 {
                continue;
            }
            points[half] = y * width + x;
            let mut complete = true;
            let mut side = 0;
            while side < 2 && complete {
                let mut previous = y * width + x;
                let mut current = around[side];
                for step in 1..=half {
                    points[if side == 0 { half - step } else { half + step }] = current;
                    if step == half {
                        break;
                    }
                    let cx = current % width;
                    let cy = (current - cx) / width;
                    let found = neighbours(cx, cy, &mut ahead);
                    let mut next = None;
                    let mut others = 0;
                    for &candidate in &ahead[..found] {
                        if candidate != previous {
                            next = Some(candidate);
                            others += 1;
                        }
                    }
                    let (1, Some(next)) = (others, next) else {
                        complete = false;
                        break;
                    };
                    previous = current;
                    current = next;
                }
                side += 1;
            }
            if !complete {
                continue;
            }
            let (a, b) = (points[0], points[2 * half]);
            let ax = (a % width) as f64;
            let ay = ((a - a % width) / width) as f64;
            let dx = (b % width) as f64 - ax;
            let dy = (b / width) as f64 - ay;
            let length = (dx * dx + dy * dy).sqrt();
            if length < half as f64 * 1.2 {
                continue;
            }
            let line = (1..2 * half).all(|k| {
                let p = points[k];
                let px = (p % width) as f64;
                let py = ((p - p % width) / width) as f64;
                ((px - ax) * dy - (py - ay) * dx).abs() / length <= tolerance
            });
            if line {
                straight += 1;
            }
        }
    }
    RiverShare { river, straight }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relief::geography::{
        GeoPoint, GeographyFrame, PassPositionSource, PassTag, RangeBarrier, RangeProfile, RangeTag, ResolvedPass, ResolvedPolyline, ResolvedRange,
        ResolvedVolcano, VolcanoTag,
    };

    fn geography_with_range(frame: GeographyFrame) -> ResolvedGeography {
        let mut geography = ResolvedGeography::empty(frame);
        let path = ResolvedPolyline::new(vec![0.1, 0.9], vec![0.5, 0.5], vec![0.02; 2], vec![1.0; 2], false, frame);
        geography.ranges.push(ResolvedRange {
            id: "spine".into(),
            kind: RangeTag,
            name: None,
            tags: Vec::new(),
            note: None,
            path,
            profile: RangeProfile::Ridge,
            asymmetry: 0.0,
            snowline: None,
            spurs: 0.0,
            barrier: RangeBarrier::None,
            pass_ids: vec!["gap".into()],
        });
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
        geography
    }

    #[test]
    fn flat_land_raises_crest_pass_and_volcano_notes() {
        let frame = GeographyFrame { width: 100, height: 50 };
        let mut geography = geography_with_range(frame);
        geography.volcanoes.push(ResolvedVolcano {
            id: "fire".into(),
            kind: VolcanoTag,
            name: None,
            tags: Vec::new(),
            note: None,
            at: GeoPoint { x: 0.5, y: 0.2 },
            radius: 0.05,
            peak: 0.5,
            crater: 0.02,
            active: true,
            land_id: None,
        });
        let kind = vec![LAND; 100 * 50];
        let heights = vec![120_u8; 100 * 50];
        let raster = HeightRaster { width: 100, height: 50, kind: &kind, heights: &heights };
        let crest = vec![200.0_f32; 32];
        let base = vec![100.0_f32; 32];
        let tables = [RangeTableView {
            id: "spine",
            count: 32,
            length: 0.8,
            crest: &crest,
            base: &base,
            passes: vec![RangePassView { id: "gap", at: 0.5, half_length: 0.05, depth: 0.8 }],
        }];
        let notes = check_ranges_and_features(&geography, &tables, &raster, &|peak| 100.0 + 148.0 * peak, &|_| 0.0);
        let codes: Vec<&str> = notes.iter().map(|note| note.code.as_str()).collect();
        assert_eq!(codes, vec!["MAP_RANGE_CREST_LOW", "MAP_PASS_NOT_LOWER", "MAP_VOLCANO_NO_CRATER"]);
        assert_eq!(notes[1].severity, ReliefSeverity::Error);
        assert_eq!(notes[1].message, "Pass gap through range spine is not lower than the crest either side of it (120 against 120 and 120)");
        assert!(notes[0].message.contains("(worst 48% at 4% of its length)"), "{}", notes[0].message);
        assert_eq!(notes[0].details.as_ref().unwrap()["worstRatio"], 0.48);
        assert_eq!(notes[2].details.as_ref().unwrap()["rim"], 120);
    }

    #[test]
    fn a_volcano_off_the_raster_is_skipped() {
        let frame = GeographyFrame { width: 10, height: 10 };
        let mut geography = ResolvedGeography::empty(frame);
        geography.volcanoes.push(ResolvedVolcano {
            id: "edge".into(),
            kind: VolcanoTag,
            name: None,
            tags: Vec::new(),
            note: None,
            at: GeoPoint { x: 0.5, y: 1.2 },
            radius: 0.05,
            peak: 0.5,
            crater: 0.1,
            active: false,
            land_id: None,
        });
        let kind = vec![LAND; 100];
        let heights = vec![100_u8; 100];
        let raster = HeightRaster { width: 10, height: 10, kind: &kind, heights: &heights };
        assert!(check_ranges_and_features(&geography, &[], &raster, &|p| p, &|p| p).is_empty());
    }

    #[test]
    fn statistics_of_a_ramp() {
        let (width, height) = (8, 8);
        let kind: Vec<u8> = (0..64).map(|i| if i % 8 < 6 { LAND } else { 0 }).collect();
        let heights: Vec<u8> = (0..64).map(|i| (100 + i % 8) as u8).collect();
        let stats = relief_statistics(&HeightRaster { width, height, kind: &kind, heights: &heights });
        assert_eq!(stats.land_pixels, 48.0);
        assert_eq!(stats.median, 102.0);
        assert_eq!(stats.p99, 105.0);
        assert_eq!(stats.maximum, 105.0);
        // Steps at x = 2 and 4 on rows 2 and 4: |gx| = 4, gy = 0.
        assert_eq!(stats.mean_step, 2.0);
        let empty = relief_statistics(&HeightRaster { width: 1, height: 1, kind: &[0], heights: &[0] });
        assert_eq!((empty.median, empty.p99, empty.mean_step), (0.0, 0.0, 0.0));
    }

    #[test]
    fn straight_rivers_are_counted_and_bends_are_not() {
        let (width, height) = (60, 5);
        let mut bitmap = vec![255_u8; width * height];
        for x in 5..55 {
            bitmap[2 * width + x] = 3;
        }
        let share = straight_river_share(&bitmap, width, height, 1.5, 20);
        // 50 river pixels; those with 20 two-neighbour pixels either way: x from 25 to 34.
        assert_eq!(share, RiverShare { river: 50, straight: 10 });
        // An L bend: every pixel is counted as river, and only walks that stay on one leg are straight.
        let mut bent = vec![255_u8; 50 * 50];
        for x in 0..25 {
            bent[10 * 50 + x] = 3;
        }
        for y in 10..50 {
            bent[y * 50 + 24] = 3;
        }
        let share = straight_river_share(&bent, 50, 50, 1.5, 20);
        assert_eq!(share.river, 64);
        assert!(share.straight < 64);
    }
}
