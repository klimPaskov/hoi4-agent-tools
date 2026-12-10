//! Ported from `src/hoi4_agent_tools/map/relief/math.ts`, plus the JS number conversions
//! (ToInt32, ToUint32, typed-array stores, `Math.round`) the relief ports share.
//!
//! Platform-stable numeric helpers for relief and hydrology synthesis (ADR 0056). Only `+ - * /`,
//! `sqrt`, `floor` and integer arithmetic are used: `Math.exp`, `Math.pow` and `Math.sin` may differ
//! between Node builds, which would change the world a seed produces.

// The clamps mirror the TS comparisons and `Math.min`/`Math.max` one for one: `f64::clamp`
// panics when the bounds cross, which the TS expressions tolerate.
#![allow(clippy::manual_clamp)]

use super::noise::{fractal, lattice, value_noise};

pub const SQRT2: f64 = std::f64::consts::SQRT_2;

// ---------------------------------------------------------------------------------------------
// JS number semantics

/// ECMAScript ToInt32: truncate toward zero and wrap modulo 2^32; NaN and infinities give 0.
pub fn to_int32(value: f64) -> i32 {
    to_uint32(value) as i32
}

/// ECMAScript ToUint32 (`x >>> 0`).
pub fn to_uint32(value: f64) -> u32 {
    if !value.is_finite() {
        return 0;
    }
    // `rem_euclid` of an integral value by 2^32 is exact.
    value.trunc().rem_euclid(4_294_967_296.0) as u32
}

/// A store into a `Uint8Array`: ToUint8 (truncate, wrap modulo 256, NaN gives 0).
pub fn to_uint8(value: f64) -> u8 {
    to_uint32(value) as u8
}

/// A store into a `Uint16Array`: ToUint16.
pub fn to_uint16(value: f64) -> u16 {
    to_uint32(value) as u16
}

/// A store into an `Int8Array`: ToInt8.
pub fn to_int8(value: f64) -> i8 {
    to_uint32(value) as i8
}

/// A store into a `Uint8ClampedArray`: clamp to 0..255 and round half to even; NaN gives 0.
pub fn to_uint8_clamped(value: f64) -> u8 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    if value >= 255.0 {
        return 255;
    }
    value.round_ties_even() as u8
}

/// `Math.round`: the nearest integer, halves toward +infinity. Equal to `(x + 0.5).floor()`
/// except for the values just below one half where that sum rounds up in floating point.
pub fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

// ---------------------------------------------------------------------------------------------
// math.ts

pub fn clamp(value: f64, low: f64, high: f64) -> f64 {
    if value < low {
        low
    } else if value > high {
        high
    } else {
        value
    }
}

pub fn clamp01(value: f64) -> f64 {
    if value < 0.0 {
        0.0
    } else if value > 1.0 {
        1.0
    } else {
        value
    }
}

pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Cubic smoothstep of `t` clamped to 0..1.
pub fn smoothstep(t: f64) -> f64 {
    let clamped = if t < 0.0 {
        0.0
    } else if t > 1.0 {
        1.0
    } else {
        t
    };
    clamped * clamped * (3.0 - 2.0 * clamped)
}

/// `u ** 1.5` for `u >= 0`.
pub fn pow15(u: f64) -> f64 {
    u * u.sqrt()
}

/// `u ** 1.25` for `u >= 0`.
pub fn pow125(u: f64) -> f64 {
    u * u.sqrt().sqrt()
}

/// Piecewise-linear base two logarithm for `x >= 1`: exact at powers of two.
pub fn log2_approx(x: f64) -> f64 {
    if x <= 1.0 {
        return 0.0;
    }
    let mut mantissa = x;
    let mut exponent = 0.0;
    while mantissa >= 2.0 {
        mantissa /= 2.0;
        exponent += 1.0;
    }
    exponent + (mantissa - 1.0)
}

/// Integer hash to 0..1 for pairs of integers (TS default `b = 0`).
pub fn hash01(seed: f64, a: f64, b: f64) -> f64 {
    lattice(seed, a, b)
}

/// Smooth value noise in 0..1.
pub fn noise2(seed: f64, x: f64, y: f64) -> f64 {
    value_noise(seed, x, y)
}

/// Fractal value noise in about 0.2..0.8; `scale` is the wavelength of the first octave (TS
/// default `octaves = 4`).
pub fn fractal2(seed: f64, x: f64, y: f64, scale: f64, octaves: u32) -> f64 {
    fractal(seed, x, y, scale, octaves)
}

/// Ridged multifractal noise in 0..1: sharp crests where the underlying noise crosses its middle,
/// squared per octave so the crests stand out from broad flanks (TS default `octaves = 3`).
pub fn ridged2(seed: f64, x: f64, y: f64, scale: f64, octaves: u32) -> f64 {
    let mut total = 0.0;
    let mut amplitude = 1.0;
    let mut weight = 0.0;
    let mut frequency = 1.0 / scale;
    for octave in 0..octaves {
        let n = value_noise(seed + f64::from(octave) * 131.0, x * frequency, y * frequency) * 2.0 - 1.0;
        let ridge = 1.0 - if n < 0.0 { -n } else { n };
        total += ridge * ridge * amplitude;
        weight += amplitude;
        amplitude *= 0.5;
        frequency *= 2.03;
    }
    total / weight
}

/// A deterministic generator for sequences (mulberry32).
#[derive(Debug, Clone)]
pub struct Rng {
    state: u32,
}

impl Rng {
    pub fn new(seed: f64) -> Self {
        Self { state: (to_int32(seed) ^ 0x9e37_79b9_u32 as i32) as u32 }
    }

    #[allow(clippy::should_implement_trait)] // `next` mirrors the TS method; the stream never ends.
    pub fn next(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x6d2b_79f5);
        let value = self.state;
        let mut value = ((value ^ (value >> 15)) as i32).wrapping_mul((value | 1) as i32);
        // `value + Math.imul(...)` is an exact f64 sum of two i32 that `^=` wraps with ToInt32.
        value ^= value.wrapping_add((value ^ ((value as u32) >> 7) as i32).wrapping_mul(value | 61));
        f64::from((value ^ ((value as u32) >> 14) as i32) as u32) / 4_294_967_296.0
    }
}

/// Mix a string into a seed so every feature gets its own stable stream. Characters are UTF-16
/// code units, as `charCodeAt` reads them.
pub fn seed_from_string(base: f64, text: &str) -> f64 {
    let mut hash = (to_int32(base) ^ 0x811c_9dc5_u32 as i32).wrapping_mul(0x0100_0193);
    for unit in text.encode_utf16() {
        hash = (hash ^ i32::from(unit)).wrapping_mul(0x0100_0193);
    }
    f64::from((hash ^ ((hash as u32) >> 15) as i32) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_conversions_wrap_like_typed_arrays() {
        assert_eq!(to_int32(2_147_483_648.0), i32::MIN);
        assert_eq!(to_int32(-1.5), -1);
        assert_eq!(to_int32(f64::NAN), 0);
        assert_eq!(to_uint32(-1.0), u32::MAX);
        assert_eq!(to_uint8(256.7), 0);
        assert_eq!(to_uint8(-1.2), 255);
        assert_eq!(to_uint8(f64::INFINITY), 0);
        assert_eq!(to_uint16(65_537.0), 1);
        assert_eq!(to_uint8_clamped(2.5), 2);
        assert_eq!(to_uint8_clamped(3.5), 4);
        assert_eq!(to_uint8_clamped(-4.0), 0);
        assert_eq!(to_uint8_clamped(300.0), 255);
    }

    #[test]
    fn math_round_rounds_halves_up() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(-2.6), -3.0);
        assert_eq!(js_round(0.499_999_999_999_999_94), 0.0);
    }

    #[test]
    fn helpers_match_their_definitions() {
        assert_eq!(log2_approx(8.0), 3.0);
        assert_eq!(log2_approx(12.0), 3.5);
        assert_eq!(log2_approx(0.5), 0.0);
        assert_eq!(pow15(4.0), 8.0);
        assert_eq!(pow125(16.0), 32.0);
        assert_eq!(smoothstep(0.5), 0.5);
        assert_eq!(smoothstep(2.0), 1.0);
        assert_eq!(clamp(5.0, 0.0, 3.0), 3.0);
        let r = ridged2(3.0, 10.0, 12.0, 8.0, 3);
        assert!((0.0..=1.0).contains(&r));
    }

    #[test]
    fn rng_and_string_seeds_match_node() {
        // Values printed by Node for `new Rng(1)` and `seedFromString(7, 'ab')`.
        let mut rng = Rng::new(1.0);
        assert_eq!(rng.next(), RNG_1_FIRST);
        assert_eq!(rng.next(), RNG_1_SECOND);
        assert_eq!(seed_from_string(7.0, "ab"), SEED_7_AB);
        assert_eq!(seed_from_string(4_294_967_303.0, "ab"), SEED_7_AB);
    }

    const RNG_1_FIRST: f64 = 0.189_677_288_522_943_85;
    const RNG_1_SECOND: f64 = 0.317_787_635_605_782_27;
    const SEED_7_AB: f64 = 3_574_833_409.0;
}
