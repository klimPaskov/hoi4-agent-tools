//! Ported from `src/hoi4_agent_tools/map/colormap.ts`.
//!
//! Calibrated land colour map (ADR 0054, stage A). The engine overlays the colour map on the
//! terrain atlas at strength 0.75 in gamma space, so a bright colour map leaves the pale atlas
//! almost untouched while the base game's dark, varied one darkens and saturates it. The tables
//! below are the base game's measured class means (mean value 74, 1,084 distinct 5-bit colours);
//! variation comes from deterministic low-frequency noise and a hillshade term, so one terrain
//! class is never one flat colour.

use serde::{Deserialize, Serialize};

use super::math::{js_round, to_uint8};
use super::noise::{fractal, lattice};

/// `ColourClass`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColourClass {
    Plains,
    Farmland,
    Forest,
    Hills,
    Desert,
    Mountain,
    Marsh,
    Jungle,
    Snow,
    Urban,
    Lakes,
    Ocean,
}

/// `COLOUR_CLASSES`: the class codes of `CalibratedColourMapInput::classes` are positions here.
pub const COLOUR_CLASSES: [ColourClass; 12] = [
    ColourClass::Plains,
    ColourClass::Farmland,
    ColourClass::Forest,
    ColourClass::Hills,
    ColourClass::Desert,
    ColourClass::Mountain,
    ColourClass::Marsh,
    ColourClass::Jungle,
    ColourClass::Snow,
    ColourClass::Urban,
    ColourClass::Lakes,
    ColourClass::Ocean,
];

impl ColourClass {
    /// The TS string of the class.
    pub fn name(self) -> &'static str {
        match self {
            ColourClass::Plains => "plains",
            ColourClass::Farmland => "farmland",
            ColourClass::Forest => "forest",
            ColourClass::Hills => "hills",
            ColourClass::Desert => "desert",
            ColourClass::Mountain => "mountain",
            ColourClass::Marsh => "marsh",
            ColourClass::Jungle => "jungle",
            ColourClass::Snow => "snow",
            ColourClass::Urban => "urban",
            ColourClass::Lakes => "lakes",
            ColourClass::Ocean => "ocean",
        }
    }

    /// The class of a TS string, as `COLOUR_CLASSES.includes(name)` accepts it.
    pub fn from_name(name: &str) -> Option<ColourClass> {
        COLOUR_CLASSES.iter().copied().find(|class| class.name() == name)
    }

    /// `COLOUR_CLASSES.indexOf(class)`.
    pub fn code(self) -> u8 {
        COLOUR_CLASSES.iter().position(|&class| class == self).unwrap_or(0) as u8
    }
}

/// `WorldLook`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorldLook {
    #[default]
    VanillaTemperate,
    Fertile,
    Arid,
    Custom,
}

/// `ColourMapProfile`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColourMapProfile {
    Calibrated,
    Legacy,
}

/// `Triple`: one colour as red, green and blue in 0..255 (the look adjustments make them
/// fractional).
pub type Triple = [f64; 3];

/// Means of the base game's land colour map by graphical terrain (measured on 1.19.3.0), in
/// `COLOUR_CLASSES` order.
const VANILLA_TEMPERATE: [Triple; 12] = [
    [68.0, 68.0, 41.0],
    [76.0, 74.0, 42.0],
    [47.0, 55.0, 24.0],
    [64.0, 66.0, 36.0],
    [118.0, 98.0, 64.0],
    [59.0, 60.0, 35.0],
    [51.0, 55.0, 30.0],
    [36.0, 51.0, 16.0],
    [55.0, 58.0, 35.0],
    [69.0, 73.0, 43.0],
    [82.0, 101.0, 128.0],
    [79.0, 102.0, 141.0],
];

/// Per-channel multipliers applied to the vanilla table for the other palette sets, in the TS
/// object's key order.
const FERTILE_ADJUSTMENTS: [(ColourClass, Triple); 6] = [
    (ColourClass::Plains, [0.88, 1.1, 0.92]),
    (ColourClass::Farmland, [0.9, 1.1, 0.9]),
    (ColourClass::Hills, [0.92, 1.06, 0.95]),
    (ColourClass::Forest, [0.95, 1.08, 0.95]),
    (ColourClass::Desert, [0.9, 0.97, 0.96]),
    (ColourClass::Marsh, [0.95, 1.05, 0.95]),
];
const ARID_ADJUSTMENTS: [(ColourClass, Triple); 6] = [
    (ColourClass::Plains, [1.18, 1.05, 0.95]),
    (ColourClass::Farmland, [1.12, 1.03, 0.95]),
    (ColourClass::Hills, [1.15, 1.02, 0.95]),
    (ColourClass::Forest, [1.15, 1.0, 0.95]),
    (ColourClass::Marsh, [1.1, 1.0, 0.95]),
    (ColourClass::Desert, [1.04, 1.0, 0.98]),
];

/// `colourTable`: the colour of every class, indexed by its code. `overrides` are applied in
/// order (a later entry for the same class wins, as with the TS object).
pub fn colour_table(look: WorldLook, overrides: Option<&[(ColourClass, Triple)]>) -> [Triple; 12] {
    let mut table = VANILLA_TEMPERATE;
    let adjustments: &[(ColourClass, Triple)] = match look {
        WorldLook::Fertile => &FERTILE_ADJUSTMENTS,
        WorldLook::Arid => &ARID_ADJUSTMENTS,
        WorldLook::VanillaTemperate | WorldLook::Custom => &[],
    };
    for &(name, factor) in adjustments {
        let base = VANILLA_TEMPERATE[usize::from(name.code())];
        table[usize::from(name.code())] = [(base[0] * factor[0]).min(255.0), (base[1] * factor[1]).min(255.0), (base[2] * factor[2]).min(255.0)];
    }
    if let Some(overrides) = overrides {
        for &(name, color) in overrides {
            table[usize::from(name.code())] = color;
        }
    }
    table
}

/// `CalibratedColourMapInput`.
#[derive(Clone, Copy, Debug)]
pub struct CalibratedColourMapInput<'a> {
    pub width: usize,
    pub height: usize,
    pub seed: f64,
    /// Colour class of every full-resolution pixel, as an index into `COLOUR_CLASSES`.
    pub classes: &'a [u8],
    /// Wetness in 0..1 per full-resolution pixel.
    pub moisture: &'a [f32],
    /// The written heightmap, for the hillshade term.
    pub heights: &'a [u8],
    /// City-light alpha per full-resolution pixel (0 or the light strength).
    pub lights: &'a [u8],
    pub look: WorldLook,
    pub overrides: Option<&'a [(ColourClass, Triple)]>,
}

/// Number of standard deviations of the value noise that one unit of `fractal()` spans.
const NOISE_SIGMA: f64 = 0.1;

/// `calibratedColourMap`: the half-resolution colour map as BGRA bytes, rows top to bottom.
/// Deterministic: the noise is integer-hash based and every operation is addition, subtraction,
/// multiplication or division. Map sizes are even (TS refuses an odd one with a `RangeError`
/// from the typed-array length).
pub fn calibrated_colour_map(input: &CalibratedColourMapInput) -> Vec<u8> {
    let CalibratedColourMapInput { width, height, seed, classes, moisture, heights, lights, .. } = *input;
    let half_width = width / 2;
    let half_height = height / 2;
    let colours = colour_table(input.look, input.overrides);
    let mut output = vec![0u8; half_width * half_height * 4];
    let large = 40f64.max(width as f64 / 14.0);
    let medium = 16f64.max(width as f64 / 70.0);
    let height_at = |x: i64, y: i64| -> f64 {
        let row = y.max(0).min(height as i64 - 1) as usize;
        let column = x.max(0).min(width as i64 - 1) as usize;
        f64::from(heights[row * width + column])
    };
    for y in 0..half_height {
        for x in 0..half_width {
            let sx = x * 2;
            let sy = y * 2;
            let source = sy * width + sx;
            let class = classes[source];
            // An out-of-range code reads `undefined` in TS and throws; codes come from
            // `ColourClass::code`.
            let base = colours[usize::from(class)];
            let water = class == 10 || class == 11;
            let offset = (y * half_width + x) * 4;
            let (fx, fy) = (sx as f64, sy as f64);
            let mut factor: f64;
            let mut wet = 0.0;
            let mut hue = 0.0;
            if water {
                // The sea floor under the water layer is nearly uniform in the base game.
                factor = 1.0 + (lattice(seed + 17.0, fx, fy) - 0.5) * 2.0 * 0.03;
            } else {
                let low = (fractal(seed + 4201.0, fx, fy, large, 4) - 0.5) / NOISE_SIGMA;
                let mid = (fractal(seed + 6007.0, fx, fy, medium, 3) - 0.5) / NOISE_SIGMA;
                hue = (fractal(seed + 8803.0, fx, fy, large * 0.5, 3) - 0.5) / NOISE_SIGMA;
                let (ix, iy) = (sx as i64, sy as i64);
                let dx = height_at(ix + 2, iy) - height_at(ix - 2, iy);
                let dy = height_at(ix, iy + 2) - height_at(ix, iy - 2);
                // 0.7071 is the TS literal, not `FRAC_1_SQRT_2`: the output must match it bit for bit.
                #[allow(clippy::approx_constant)]
                let shade = (-0.22f64).max(0.22f64.min((0.7071 * (dx + dy)) / 14.0));
                factor = 1.0 + 0.14 * low + 0.07 * mid + shade;
                wet = (f64::from(moisture[source]) - 0.5) * 2.0;
            }
            factor = 1.75f64.min(0.5f64.max(factor));
            let jitter = |channel: f64| -> f64 { 1.0 + (lattice(seed + 29.0 + channel, fx, fy) - 0.5) * if water { 0.06 } else { 0.16 } };
            // Wet ground is greener, dry ground warmer; the hue drifts slowly across the land.
            let red = base[0] * factor * jitter(0.0) * (1.0 - 0.06 * wet) * (1.0 + 0.06 * hue);
            let green = base[1] * factor * jitter(1.0) * (1.0 + 0.03 * wet);
            let blue = base[2] * factor * jitter(2.0) * (1.0 - 0.08 * hue);
            output[offset] = channel_byte(blue);
            output[offset + 1] = channel_byte(green);
            output[offset + 2] = channel_byte(red);
            output[offset + 3] = lights[source];
        }
    }
    output
}

/// `Math.min(255, Math.max(0, Math.round(value)))` stored into a `Uint8Array`.
fn channel_byte(value: f64) -> u8 {
    to_uint8(js_min(255.0, js_max(0.0, js_round(value))))
}

/// `Math.min` of two numbers: NaN wins.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// `Math.max` of two numbers: NaN wins.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_follow_the_look() {
        let vanilla = colour_table(WorldLook::VanillaTemperate, None);
        assert_eq!(vanilla[0], [68.0, 68.0, 41.0]);
        assert_eq!(vanilla[11], [79.0, 102.0, 141.0]);
        let arid = colour_table(WorldLook::Arid, None);
        assert_eq!(arid[0], [68.0 * 1.18, 68.0 * 1.05, 41.0 * 0.95]);
        assert_eq!(arid[ColourClass::Jungle.code() as usize], vanilla[ColourClass::Jungle.code() as usize]);
        let custom = colour_table(WorldLook::Custom, Some(&[(ColourClass::Snow, [1.0, 2.0, 3.0]), (ColourClass::Snow, [4.0, 5.0, 6.0])]));
        assert_eq!(custom[8], [4.0, 5.0, 6.0]);
        assert_eq!(ColourClass::from_name("lakes"), Some(ColourClass::Lakes));
        assert_eq!(ColourClass::from_name("urban").map(ColourClass::code), Some(9));
        assert_eq!(ColourClass::from_name("tundra"), None);
    }

    #[test]
    fn colour_map_is_half_size_bgra_with_lights() {
        let (width, height) = (8, 6);
        let mut classes = vec![0u8; width * height];
        classes[0] = 11;
        let moisture = vec![0.5f32; width * height];
        let heights = vec![100u8; width * height];
        let mut lights = vec![0u8; width * height];
        lights[2] = 200;
        let input = CalibratedColourMapInput {
            width,
            height,
            seed: 7.0,
            classes: &classes,
            moisture: &moisture,
            heights: &heights,
            lights: &lights,
            look: WorldLook::VanillaTemperate,
            overrides: None,
        };
        let output = calibrated_colour_map(&input);
        assert_eq!(output.len(), 4 * 3 * 4);
        assert_eq!(output[7], 200);
        assert_eq!(output[3], 0);
        // Ocean: within the 3% floor factor and the 3% jitter of its mean.
        let blue = f64::from(output[0]);
        assert!((blue - 141.0).abs() <= 141.0 * 0.07, "{blue}");
        assert_eq!(output, calibrated_colour_map(&input));
    }
}
