//! Ported from `src/hoi4_agent_tools/map/world-noise.ts`.
//!
//! Deterministic value noise shared by world generation. Only + - * / are used, so the output is
//! identical on every platform. Seeds and coordinates stay `f64`, as in TS, because `Math.imul`
//! converts its operands with ToInt32 (wrapping) and a caller's seed can exceed the i32 range.

use super::math::to_int32;

/// `lattice`: integer hash of a lattice point to 0..1.
pub fn lattice(seed: f64, x: f64, y: f64) -> f64 {
    // The three products are i32; their sum is exact in f64 and `^` then wraps it with ToInt32.
    let sum = f64::from(to_int32(x).wrapping_mul(374_761_393))
        + f64::from(to_int32(y).wrapping_mul(668_265_263))
        + f64::from(to_int32(seed).wrapping_mul(982_451_653_u32 as i32));
    let hash = to_int32(sum);
    let hash = (hash ^ ((hash as u32) >> 13) as i32).wrapping_mul(1_274_126_177);
    f64::from((hash ^ ((hash as u32) >> 16) as i32) as u32) / 4_294_967_296.0
}

/// `smooth`: the cubic smoothstep without clamping.
pub fn smooth(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// `valueNoise`: bilinear value noise between lattice hashes, smoothed.
pub fn value_noise(seed: f64, x: f64, y: f64) -> f64 {
    let x0 = x.floor();
    let y0 = y.floor();
    let tx = smooth(x - x0);
    let ty = smooth(y - y0);
    let a = lattice(seed, x0, y0);
    let b = lattice(seed, x0 + 1.0, y0);
    let c = lattice(seed, x0, y0 + 1.0);
    let d = lattice(seed, x0 + 1.0, y0 + 1.0);
    a + (b - a) * tx + (c - a) * ty + (a - b - c + d) * tx * ty
}

/// `fractal`: octaves of value noise; `scale` is the wavelength of the first octave (TS default
/// `octaves = 5`).
pub fn fractal(seed: f64, x: f64, y: f64, scale: f64, octaves: u32) -> f64 {
    let mut total = 0.0;
    let mut amplitude = 1.0;
    let mut weight = 0.0;
    let mut frequency = 1.0 / scale;
    for octave in 0..octaves {
        total += value_noise(seed + f64::from(octave) * 101.0, x * frequency, y * frequency) * amplitude;
        weight += amplitude;
        amplitude *= 0.5;
        frequency *= 2.0;
    }
    total / weight
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lattice_matches_hand_computed_hashes() {
        // lattice(0, 0, 0): hash 0 -> 0.
        assert_eq!(lattice(0.0, 0.0, 0.0), 0.0);
        // Values printed by Node.
        assert_eq!(lattice(0.0, 1.0, 0.0), 0.508_124_460_931_867_4);
        assert_eq!(lattice(12_345.0, -7.0, 99.0), 0.095_541_662_536_561_49);
        assert_eq!(lattice(4_294_967_303.0, 3.0, -2.0), 0.817_087_806_761_264_8);
        assert_eq!(lattice(3_000_000_000.0, 1e10, -5.0), 0.240_488_027_688_115_84);
        // Seeds and coordinates wrap with ToInt32 as Math.imul does.
        assert_eq!(lattice(4_294_967_296.0 + 7.0, 3.0, -2.0), lattice(7.0, 3.0, -2.0));
        assert_eq!(lattice(1.0, -1.0, 0.0), lattice(1.0, 4_294_967_295.0, 0.0));
    }

    #[test]
    fn value_noise_hits_lattice_at_integers_and_stays_in_range() {
        assert_eq!(value_noise(5.0, 3.0, 4.0), lattice(5.0, 3.0, 4.0));
        for k in 0..200 {
            let v = value_noise(11.0, f64::from(k) * 0.37, f64::from(k) * -0.53);
            assert!((0.0..1.0).contains(&v));
        }
        let f = fractal(3.0, 10.5, 20.25, 16.0, 5);
        assert!((0.0..1.0).contains(&f));
    }
}
