//! Ported from `src/hoi4_agent_tools/map/relief/painted-relief.ts`.
//!
//! Relief from painted classes (ZR-27, ADR 0056 amended). A reference picture classified with a
//! palette says, pixel by pixel, where the mountains, hills and volcanoes are, which the polygons
//! of a geography model only approximate. This stage raises the macro relief toward those classes
//! before the hydrology runs, so the model's rivers route around the painted mountains:
//!
//! - each class is measured as its share of every macro cell and blurred over `falloff_px`, so a
//!   single painted pixel lifts nothing and a class edge becomes a slope, never a cliff;
//! - mountains rise toward `mountain_peak` under ridged noise, so ranges keep crests and saddles,
//!   hills toward `hills_peak` under gentle noise, volcanoes toward `volcano_peak`;
//! - a cell keeps the model's height where that is higher, and every other cell keeps the model's
//!   broad elevation untouched;
//! - impassable land (ZR-28) rises toward `impassable_peak`, the highest ground of the map;
//! - a declared pass keeps the saddle the macro relief carved for it: the raise is capped there
//!   as the carving capped the model's own heights, so a painted range never fills its pass;
//! - painted mountains and volcanoes get permanent snow above a height that falls from the
//!   equator toward the poles, and weight the full-resolution detail as model ranges do.

use serde::{Deserialize, Serialize};

use super::grid::LAND;
use super::macro_relief::{HEIGHT_CEILING, MacroRelief, PEAK_BASE, PEAK_SPAN, PassCaps, capped_at_pass};
use super::math::{fractal2, js_round, ridged2, smoothstep, to_uint8};

/// Reference terrain codes the stage reads (`REFERENCE_TERRAIN` of the reference interpretation).
pub const PAINTED_MOUNTAIN: u8 = 3;
pub const PAINTED_VOLCANO: u8 = 5;
pub const PAINTED_HILLS: u8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintedReliefSettings {
    /// Blur radius of the class edges in full-resolution pixels.
    pub falloff_px: f64,
    /// 0 to 1 peaks on the relief scale of model ranges (`PEAK_BASE + PEAK_SPAN * peak`).
    pub mountain_peak: f64,
    pub hills_peak: f64,
    pub volcano_peak: f64,
    /// Peak of impassable land (ZR-28), the highest ground of the map.
    pub impassable_peak: f64,
}

/// Defaults measured against the base game 1.19.4.1: mountain p99 223, hills p90 140.
pub const DEFAULT_PAINTED_RELIEF: PaintedReliefSettings =
    PaintedReliefSettings { falloff_px: 24.0, mountain_peak: 0.82, hills_peak: 0.27, volcano_peak: 0.9, impassable_peak: 0.95 };

#[derive(Debug, Clone, Copy)]
pub struct PaintedReliefInput<'a> {
    /// Full-resolution class code per pixel.
    pub classes: &'a [u8],
    /// Full-resolution mask of impassable land, which rises toward `impassable_peak`.
    pub impassable: Option<&'a [u8]>,
    pub settings: PaintedReliefSettings,
    pub seed: f64,
    /// The lowest height the painted snow line may take (`create_world.permanentSnow.paintedHeight`);
    /// 255 or more puts no painted snow line. Without it the line follows [`painted_snow_height`].
    pub snow_floor: Option<f64>,
}

/// The macro arrays the stage changes in place.
#[derive(Debug)]
pub struct PaintedReliefTarget<'a> {
    /// Macro grid size: half the map.
    pub width: usize,
    pub height: usize,
    pub kind: &'a [u8],
    pub heights: &'a mut [f32],
    pub footprint: &'a mut [f32],
    pub snow_line: &'a mut [u8],
    /// The pass saddles of the macro relief, which a raise may not fill.
    pub pass_cap: Option<&'a PassCaps>,
    pub scale: f64,
}

impl MacroRelief {
    /// The arrays of this relief that [`apply_painted_relief`] changes, borrowed.
    pub fn painted_target(&mut self) -> PaintedReliefTarget<'_> {
        PaintedReliefTarget {
            width: self.width,
            height: self.height,
            kind: &self.kind,
            heights: &mut self.heights,
            footprint: &mut self.footprint,
            snow_line: &mut self.snow_line,
            pass_cap: self.pass_cap.as_ref(),
            scale: self.scale,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintedReliefSummary {
    /// Macro cells the painted classes raised above the model.
    pub raised_cells: usize,
    /// Highest painted target in map values.
    pub highest: f64,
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

/// Three passes of a separable box blur, about a Gaussian with the given radius in cells.
fn blur(field: Vec<f32>, width: usize, height: usize, radius: f64) -> Vec<f32> {
    let mut source = field;
    let pass_radius = js_max(1.0, js_round(radius / 3f64.sqrt())) as i64;
    let span = (pass_radius * 2 + 1) as f64;
    let (w, h) = (width as i64, height as i64);
    let clamp_x = |x: i64| (w - 1).min(x.max(0)) as usize;
    let clamp_y = |y: i64| (h - 1).min(y.max(0)) as usize;
    for _ in 0..3 {
        let mut across = vec![0f32; width * height];
        for y in 0..height {
            let row = y * width;
            let mut sum = 0.0;
            for x in -pass_radius..=pass_radius {
                sum += f64::from(source[row + clamp_x(x)]);
            }
            for x in 0..w {
                across[row + x as usize] = (sum / span) as f32;
                sum += f64::from(source[row + clamp_x(x + pass_radius + 1)]) - f64::from(source[row + clamp_x(x - pass_radius)]);
            }
        }
        let mut down = vec![0f32; width * height];
        for x in 0..width {
            let mut sum = 0.0;
            for y in -pass_radius..=pass_radius {
                sum += f64::from(across[clamp_y(y) * width + x]);
            }
            for y in 0..h {
                down[y as usize * width + x] = (sum / span) as f32;
                sum += f64::from(across[clamp_y(y + pass_radius + 1) * width + x]) - f64::from(across[clamp_y(y - pass_radius) * width + x]);
            }
        }
        source = down;
    }
    source
}

/// Permanent-snow height in map values at a row: 232 at the equator, 140 at the poles.
pub fn painted_snow_height(y: f64, height: f64) -> f64 {
    let latitude = ((y + 0.5) / height - 0.5).abs() * 2.0;
    js_round(232.0 - 92.0 * latitude.powf(1.5))
}

pub fn apply_painted_relief(target: &mut PaintedReliefTarget, input: &PaintedReliefInput) -> PaintedReliefSummary {
    let (mw, mh) = (target.width, target.height);
    let full_width = mw * 2;
    // Share of each macro cell's four pixels holding `code`; a pixel past the end of a short
    // source reads `undefined` in TS and matches nothing.
    let share = |code: u8, source: &[u8]| -> Vec<f32> {
        let mut field = vec![0f32; mw * mh];
        for y in 0..mh {
            for x in 0..mw {
                let top = 2 * y * full_width + 2 * x;
                let mut count = 0.0;
                for offset in [0, 1, full_width, full_width + 1] {
                    if source.get(top + offset) == Some(&code) {
                        count += 1.0;
                    }
                }
                field[y * mw + x] = (count / 4.0) as f32;
            }
        }
        field
    };
    let settings = input.settings;
    let radius = js_max(1.0, settings.falloff_px / 2.0);
    let mountain = blur(share(PAINTED_MOUNTAIN, input.classes), mw, mh, radius);
    let hills = blur(share(PAINTED_HILLS, input.classes), mw, mh, radius);
    // Volcanoes are cones: a narrower falloff keeps them peaked.
    let volcano = blur(share(PAINTED_VOLCANO, input.classes), mw, mh, js_max(1.0, radius / 2.0));
    let blocked = input.impassable.map(|impassable| blur(share(1, impassable), mw, mh, radius));
    let scale = target.scale;
    let lift = |peak: f64| PEAK_SPAN * peak * scale;
    let wavelength = js_max(6.0, radius * 3.0);
    let mut raised_cells = 0;
    let mut highest = 0.0;
    for y in 0..mh {
        for x in 0..mw {
            let cell = y * mw + x;
            if target.kind[cell] != LAND {
                continue;
            }
            // Coverage saturates inside a painted area, so its interior reaches the peak.
            let m = smoothstep(f64::from(mountain[cell]) * 1.6);
            let h = smoothstep(f64::from(hills[cell]) * 1.6);
            let v = smoothstep(f64::from(volcano[cell]) * 2.0);
            let i = blocked.as_ref().map_or(0.0, |blocked| smoothstep(f64::from(blocked[cell]) * 1.6));
            if m <= 0.001 && h <= 0.001 && v <= 0.001 && i <= 0.001 {
                continue;
            }
            let (xf, yf) = (x as f64, y as f64);
            let ridges = 0.55 + 0.45 * ridged2(input.seed + 4111.0, xf, yf, wavelength, 3);
            let swell = 0.7 + 0.3 * fractal2(input.seed + 4127.0, xf, yf, wavelength, 3);
            let goal = js_min(
                HEIGHT_CEILING,
                js_max(
                    js_max(PEAK_BASE + lift(settings.mountain_peak) * m * ridges, PEAK_BASE + lift(settings.hills_peak) * h * swell),
                    js_max(
                        PEAK_BASE + lift(settings.volcano_peak) * v,
                        // Impassable land keeps its crests but never sinks below most of its peak.
                        PEAK_BASE + lift(settings.impassable_peak) * i * (0.8 + 0.2 * ridges),
                    ),
                ),
            );
            let raised = capped_at_pass(target.pass_cap, cell, goal);
            if raised > f64::from(target.heights[cell]) {
                target.heights[cell] = raised as f32;
                raised_cells += 1;
                if raised > highest {
                    highest = raised;
                }
            }
            let weight = js_max(js_max(m, 0.6 * h), js_max(v, i));
            if weight > f64::from(target.footprint[cell]) {
                target.footprint[cell] = weight as f32;
            }
            if js_max(js_max(m, v), i) > 0.25 {
                let snow = js_max(painted_snow_height(yf, mh as f64), input.snow_floor.unwrap_or(0.0));
                if snow < 255.0 && snow < f64::from(target.snow_line[cell]) {
                    target.snow_line[cell] = to_uint8(snow);
                }
            }
        }
    }
    PaintedReliefSummary { raised_cells, highest: js_round(highest) }
}

/// The overrides of `relief.painted` given as an object; an absent field takes the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintedReliefOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falloff_px: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mountain_peak: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hills_peak: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volcano_peak: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impassable_peak: Option<f64>,
}

/// The TS input `true | { ...overrides }` of `relief.painted`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PaintedReliefRequest {
    /// `true`: the defaults.
    Defaults,
    Overrides(PaintedReliefOverrides),
}

/// Settings for `relief.painted`: `true` takes the defaults, an object overrides some of them.
pub fn resolve_painted_relief(input: &PaintedReliefRequest) -> PaintedReliefSettings {
    let PaintedReliefRequest::Overrides(input) = input else { return DEFAULT_PAINTED_RELIEF };
    let d = DEFAULT_PAINTED_RELIEF;
    PaintedReliefSettings {
        falloff_px: input.falloff_px.unwrap_or(d.falloff_px),
        mountain_peak: input.mountain_peak.unwrap_or(d.mountain_peak),
        hills_peak: input.hills_peak.unwrap_or(d.hills_peak),
        volcano_peak: input.volcano_peak.unwrap_or(d.volcano_peak),
        impassable_peak: input.impassable_peak.unwrap_or(d.impassable_peak),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snow_height_falls_from_equator_to_poles() {
        // Row 49.5 of 100 is exactly the equator: 232. Row 0 of 100: latitude 0.99.
        assert_eq!(painted_snow_height(49.5, 100.0), 232.0);
        assert_eq!(painted_snow_height(0.0, 100.0), js_round(232.0 - 92.0 * 0.99f64.powf(1.5)));
        assert_eq!(painted_snow_height(0.0, 100.0), painted_snow_height(99.0, 100.0));
    }

    #[test]
    fn blur_keeps_a_constant_field_and_spreads_a_spike() {
        let flat = blur(vec![0.5; 20 * 10], 20, 10, 4.0);
        assert!(flat.iter().all(|&v| (v - 0.5).abs() < 1e-6));
        let mut spike = vec![0f32; 21 * 21];
        spike[10 * 21 + 10] = 1.0;
        let blurred = blur(spike, 21, 21, 3.0);
        let sum: f64 = blurred.iter().map(|&v| f64::from(v)).sum();
        assert!((sum - 1.0).abs() < 1e-5);
        assert!(blurred[10 * 21 + 10] < 1.0 && blurred[10 * 21 + 12] > 0.0);
        // The blur is symmetric about the spike.
        assert!((blurred[10 * 21 + 8] - blurred[10 * 21 + 12]).abs() < 1e-6);
    }

    fn painted_case(cap: Option<&PassCaps>) -> (Vec<f32>, Vec<f32>, Vec<u8>, PaintedReliefSummary) {
        let (mw, mh) = (24, 24);
        let kind = vec![LAND; mw * mh];
        let mut heights = vec![110f32; mw * mh];
        let mut footprint = vec![0f32; mw * mh];
        let mut snow_line = vec![255u8; mw * mh];
        // A painted mountain block in the middle of the full-resolution map.
        let mut classes = vec![0u8; mw * 2 * mh * 2];
        for y in 16..32 {
            for x in 16..32 {
                classes[y * mw * 2 + x] = PAINTED_MOUNTAIN;
            }
        }
        let mut target = PaintedReliefTarget {
            width: mw,
            height: mh,
            kind: &kind,
            heights: &mut heights,
            footprint: &mut footprint,
            snow_line: &mut snow_line,
            pass_cap: cap,
            scale: 1.0,
        };
        let input = PaintedReliefInput {
            classes: &classes,
            impassable: None,
            settings: PaintedReliefSettings { falloff_px: 4.0, ..DEFAULT_PAINTED_RELIEF },
            seed: 7.0,
            snow_floor: None,
        };
        let summary = apply_painted_relief(&mut target, &input);
        (heights, footprint, snow_line, summary)
    }

    #[test]
    fn painted_mountains_raise_the_relief_and_set_snow() {
        let (heights, footprint, snow_line, summary) = painted_case(None);
        let centre = 12 * 24 + 12;
        assert!(summary.raised_cells > 0);
        assert!(summary.highest <= HEIGHT_CEILING && summary.highest > 110.0);
        assert!(f64::from(heights[centre]) > 150.0);
        assert!(footprint[centre] > 0.9);
        assert_eq!(f64::from(snow_line[centre]), painted_snow_height(12.0, 24.0));
        // A far corner is untouched.
        assert_eq!(heights[0], 110.0);
        assert_eq!(snow_line[0], 255);
    }

    #[test]
    fn a_pass_cap_keeps_the_saddle() {
        let centre = 12 * 24 + 12;
        let mut caps = PassCaps { level: vec![f32::INFINITY; 24 * 24], weight: vec![0.0; 24 * 24] };
        caps.level[centre] = 120.0;
        caps.weight[centre] = 1.0;
        let (heights, ..) = painted_case(Some(&caps));
        assert_eq!(heights[centre], 120.0);
    }

    #[test]
    fn resolve_takes_defaults_and_overrides() {
        assert_eq!(resolve_painted_relief(&PaintedReliefRequest::Defaults), DEFAULT_PAINTED_RELIEF);
        let request = PaintedReliefRequest::Overrides(PaintedReliefOverrides { hills_peak: Some(0.4), ..Default::default() });
        let resolved = resolve_painted_relief(&request);
        assert_eq!(resolved.hills_peak, 0.4);
        assert_eq!(resolved.falloff_px, 24.0);
    }

    #[test]
    fn js_min_max_propagate_nan() {
        assert!(js_max(1.0, f64::NAN).is_nan());
        assert!(js_min(f64::NAN, 1.0).is_nan());
        assert!(js_max(-0.0, 0.0).is_sign_positive());
        assert!(js_min(0.0, -0.0).is_sign_negative());
    }
}
