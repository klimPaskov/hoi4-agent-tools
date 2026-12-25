//! Seeded Monte Carlo simulation of a weighted surface: the mulberry32 stream, Latin hypercube and
//! pseudo-random sampling, declared Gaussian correlations, input distributions, selection by the
//! adapter's rule, Wilson intervals, timing reservoirs with order-statistic intervals and the
//! global importance of each uncertain input.
//!
//! Ported from `src/hoi4_agent_tools/probability/simulation.ts` (`DeterministicRandom`,
//! `normalCdf`, `inverseNormal`, `sampleDistribution`, `cholesky`, `continuousSamples`,
//! `sampledScenario`, `wilsonInterval`, `quantile`, `orderStatisticInterval`,
//! `sampledMtthWaitDays`, `importanceScore`, `chooseWinner`, `candidateSelectionSupported`,
//! `simulateSurface`), commit `a21e67d8`.
//!
//! The seeded results follow the TypeScript floating-point operation by operation. `Math.log`,
//! `Math.exp` and `Math.log1p` of V8 are the fdlibm routines, so the module carries ports of
//! them ([`fdlibm`]) instead of the platform `libm`, whose last bit can differ. The one routine
//! left to the platform is the cosine of [`DeterministicRandom::normal`], which no analysis uses.
//!
//! Differences from the TypeScript, none of which changes an answer:
//! - The cancellation signal is a `cancelled: &dyn Fn() -> bool` and the abort a [`Cancelled`] error.
//! - `samples` is an unsigned integer and `seed` a double (a JavaScript number).
//! - `localeCompare` of the importance tie-break is [`locale_compare`], an approximation of the ICU
//!   root collation that is exact for names of ASCII letters, digits and punctuation.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use indexmap::IndexMap;
use serde_json::Value;

use crate::definitions::Definitions;
use crate::evaluation::{ExactCandidateEvaluation, evaluate_exact_candidates, js_sort_by};
use crate::model::{
    Distribution, GlobalImportance, LowHigh, Map, SamplingMethod, Scenario, ScenarioScalar, ScenarioValue, SelectionRule, SimulationCandidate,
    SimulationConvergence, SimulationSummary, TimingQuantileIntervals, TimingQuantiles, TriState, UncertainInput, Unresolved, WeightedSurface,
};
use crate::rational::json_number;
use crate::scenario_state::set_scenario_path_value;

/// `signal.throwIfAborted()`: the caller asked to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The operation was cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// `SimulationResult`.
#[derive(Clone, Debug, PartialEq)]
pub struct SimulationResult {
    pub summaries: Vec<SimulationSummary>,
    pub unresolved: Vec<Unresolved>,
}

/// `CorrelationMoments`: running sums of one (input, candidate) pair.
#[derive(Clone, Copy, Debug, Default)]
struct CorrelationMoments {
    observations: f64,
    sum_x: f64,
    sum_y: f64,
    sum_xx: f64,
    sum_yy: f64,
    sum_xy: f64,
}

/// The routines of V8's `ieee754` namespace that the simulation uses, from FreeBSD's fdlibm.
#[allow(clippy::excessive_precision, clippy::approx_constant)]
pub mod fdlibm {
    const LN2_HI: f64 = 6.931_471_803_691_238_164_90e-01;
    const LN2_LO: f64 = 1.908_214_929_270_587_700_02e-10;
    const TWO54: f64 = 1.801_439_850_948_198_400_00e+16;
    const LG1: f64 = 6.666_666_666_666_735_130e-01;
    const LG2: f64 = 3.999_999_999_940_941_908e-01;
    const LG3: f64 = 2.857_142_874_366_239_149e-01;
    const LG4: f64 = 2.222_219_843_214_978_396e-01;
    const LG5: f64 = 1.818_357_216_161_805_012e-01;
    const LG6: f64 = 1.531_383_769_920_937_332e-01;
    const LG7: f64 = 1.479_819_860_511_658_591e-01;

    fn high_word(x: f64) -> i32 {
        (x.to_bits() >> 32) as u32 as i32
    }

    fn low_word(x: f64) -> u32 {
        x.to_bits() as u32
    }

    fn with_high_word(x: f64, high: i32) -> f64 {
        f64::from_bits((u64::from(high as u32) << 32) | u64::from(low_word(x)))
    }

    /// `Math.log`.
    pub fn log(mut x: f64) -> f64 {
        let mut hx = high_word(x);
        let lx = low_word(x);
        let mut k: i32 = 0;
        if hx < 0x0010_0000 {
            if ((hx & 0x7fff_ffff) as u32 | lx) == 0 {
                return f64::NEG_INFINITY;
            }
            if hx < 0 {
                return f64::NAN;
            }
            k -= 54;
            x *= TWO54;
            hx = high_word(x);
        }
        if hx >= 0x7ff0_0000 {
            return x + x;
        }
        k += (hx >> 20) - 1023;
        hx &= 0x000f_ffff;
        let i = (hx + 0x95f64) & 0x0010_0000;
        x = with_high_word(x, hx | (i ^ 0x3ff0_0000));
        k += i >> 20;
        let f = x - 1.0;
        if (0x000f_ffff & (2 + hx)) < 3 {
            if f == 0.0 {
                if k == 0 {
                    return 0.0;
                }
                let dk = f64::from(k);
                return dk * LN2_HI + dk * LN2_LO;
            }
            let r = f * f * (0.5 - 0.333_333_333_333_333_33 * f);
            if k == 0 {
                return f - r;
            }
            let dk = f64::from(k);
            return dk * LN2_HI - ((r - dk * LN2_LO) - f);
        }
        let s = f / (2.0 + f);
        let dk = f64::from(k);
        let z = s * s;
        let mut i = hx - 0x6147a;
        let w = z * z;
        let j = 0x6b851 - hx;
        let t1 = w * (LG2 + w * (LG4 + w * LG6));
        let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
        i |= j;
        let r = t2 + t1;
        if i > 0 {
            let hfsq = 0.5 * f * f;
            if k == 0 { f - (hfsq - s * (hfsq + r)) } else { dk * LN2_HI - ((hfsq - (s * (hfsq + r) + dk * LN2_LO)) - f) }
        } else if k == 0 {
            f - s * (f - r)
        } else {
            dk * LN2_HI - ((s * (f - r) - dk * LN2_LO) - f)
        }
    }

    /// `Math.exp`.
    pub fn exp(mut x: f64) -> f64 {
        const HALF: [f64; 2] = [0.5, -0.5];
        const O_THRESHOLD: f64 = 7.097_827_128_933_839_730_96e+02;
        const U_THRESHOLD: f64 = -7.451_332_191_019_411_084_20e+02;
        const LN2_HI_SIGNED: [f64; 2] = [6.931_471_803_691_238_164_90e-01, -6.931_471_803_691_238_164_90e-01];
        const LN2_LO_SIGNED: [f64; 2] = [1.908_214_929_270_587_700_02e-10, -1.908_214_929_270_587_700_02e-10];
        const INVLN2: f64 = 1.442_695_040_888_963_387_00e+00;
        const P1: f64 = 1.666_666_666_666_660_190_37e-01;
        const P2: f64 = -2.777_777_777_701_559_338_42e-03;
        const P3: f64 = 6.613_756_321_437_934_361_17e-05;
        const P4: f64 = -1.653_390_220_546_525_153_90e-06;
        const P5: f64 = 4.138_136_797_057_238_460_39e-08;
        const E: f64 = std::f64::consts::E;
        const HUGE: f64 = 1.0e+300;
        const TWOM1000: f64 = 9.332_636_185_032_188_789_90e-302;
        const TWO1023: f64 = 8.988_465_674_311_579_539e307;

        let high = high_word(x) as u32;
        let xsb = ((high >> 31) & 1) as usize;
        let hx = high & 0x7fff_ffff;
        if hx >= 0x4086_2e42 {
            if hx >= 0x7ff0_0000 {
                if ((hx & 0xf_ffff) | low_word(x)) != 0 {
                    return x + x;
                }
                return if xsb == 0 { x } else { 0.0 };
            }
            if x > O_THRESHOLD {
                return HUGE * HUGE;
            }
            if x < U_THRESHOLD {
                return TWOM1000 * TWOM1000;
            }
        }
        let mut hi = 0.0;
        let mut lo = 0.0;
        let mut k: i32 = 0;
        if hx > 0x3fd6_2e42 {
            if hx < 0x3ff0_a2b2 {
                if x == 1.0 {
                    return E;
                }
                hi = x - LN2_HI_SIGNED[xsb];
                lo = LN2_LO_SIGNED[xsb];
                k = 1 - xsb as i32 - xsb as i32;
            } else {
                k = (INVLN2 * x + HALF[xsb]) as i32;
                let t = f64::from(k);
                hi = x - t * LN2_HI_SIGNED[0];
                lo = t * LN2_LO_SIGNED[0];
            }
            x = hi - lo;
        } else if hx < 0x3e30_0000 {
            if HUGE + x > 1.0 {
                return 1.0 + x;
            }
        } else {
            k = 0;
        }
        let t = x * x;
        let twopk = if k >= -1021 {
            f64::from_bits(((0x3ff0_0000 + (k << 20)) as u32 as u64) << 32)
        } else {
            f64::from_bits(((0x3ff0_0000 + ((k + 1000) << 20)) as u32 as u64) << 32)
        };
        let c = x - t * (P1 + t * (P2 + t * (P3 + t * (P4 + t * P5))));
        if k == 0 {
            return 1.0 - ((x * c) / (c - 2.0) - x);
        }
        let y = 1.0 - ((lo - (x * c) / (2.0 - c)) - hi);
        if k >= -1021 {
            if k == 1024 {
                return y * 2.0 * TWO1023;
            }
            y * twopk
        } else {
            y * twopk * TWOM1000
        }
    }

    /// `Math.log1p`.
    pub fn log1p(x: f64) -> f64 {
        const LP1: f64 = 6.666_666_666_666_735_130e-01;
        const LP2: f64 = 3.999_999_999_940_941_908e-01;
        const LP3: f64 = 2.857_142_874_366_239_149e-01;
        const LP4: f64 = 2.222_219_843_214_978_396e-01;
        const LP5: f64 = 1.818_357_216_161_805_012e-01;
        const LP6: f64 = 1.531_383_769_920_937_332e-01;
        const LP7: f64 = 1.479_819_860_511_658_591e-01;

        let hx = high_word(x);
        let ax = hx & 0x7fff_ffff;
        let mut k: i32 = 1;
        let mut f = 0.0;
        let mut hu: i32 = 0;
        if hx < 0x3fda_827a {
            if ax >= 0x3ff0_0000 {
                if x == -1.0 {
                    return f64::NEG_INFINITY;
                }
                return f64::NAN;
            }
            if ax < 0x3e20_0000 {
                if TWO54 + x > 0.0 && ax < 0x3c90_0000 {
                    return x;
                }
                return x - x * x * 0.5;
            }
            if hx > 0 || hx <= 0xbfd2_bec4_u32 as i32 {
                k = 0;
                f = x;
                hu = 1;
            }
        }
        if hx >= 0x7ff0_0000 {
            return x + x;
        }
        let mut c = 0.0;
        if k != 0 {
            let mut u;
            if hx < 0x4340_0000 {
                u = 1.0 + x;
                hu = high_word(u);
                k = (hu >> 20) - 1023;
                c = if k > 0 { 1.0 - (u - x) } else { x - (u - 1.0) };
                c /= u;
            } else {
                u = x;
                hu = high_word(u);
                k = (hu >> 20) - 1023;
                c = 0.0;
            }
            hu &= 0x000f_ffff;
            if hu < 0x6a09e {
                u = with_high_word(u, hu | 0x3ff0_0000);
            } else {
                k += 1;
                u = with_high_word(u, hu | 0x3fe0_0000);
                hu = (0x0010_0000 - hu) >> 2;
            }
            f = u - 1.0;
        }
        let hfsq = 0.5 * f * f;
        let dk = f64::from(k);
        if hu == 0 {
            if f == 0.0 {
                if k == 0 {
                    return 0.0;
                }
                c += dk * LN2_LO;
                return dk * LN2_HI + c;
            }
            let r = hfsq * (1.0 - 0.666_666_666_666_666_66 * f);
            if k == 0 {
                return f - r;
            }
            return dk * LN2_HI - ((r - (dk * LN2_LO + c)) - f);
        }
        let s = f / (2.0 + f);
        let z = s * s;
        let r = z * (LP1 + z * (LP2 + z * (LP3 + z * (LP4 + z * (LP5 + z * (LP6 + z * LP7))))));
        if k == 0 { f - (hfsq - s * (hfsq + r)) } else { dk * LN2_HI - ((hfsq - (s * (hfsq + r) + (dk * LN2_LO + c))) - f) }
    }
}

/// `Math.max(a, b)`: a `NaN` wins and `+0` beats `-0`.
pub fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}

/// `Math.min(a, b)`: a `NaN` wins and `-0` beats `+0`.
pub fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { a } else { b }
    } else if a < b {
        a
    } else {
        b
    }
}

/// `value >>> 0` for a JavaScript number.
pub fn to_uint32(value: f64) -> u32 {
    if !value.is_finite() {
        return 0;
    }
    value.trunc().rem_euclid(4_294_967_296.0) as u32
}

/// The comparator `(left, right) => left - right`; a `NaN` difference counts as equal, as
/// `Array.prototype.sort` treats it.
pub fn numeric_order(left: f64, right: f64) -> Ordering {
    let difference = left - right;
    if difference < 0.0 {
        Ordering::Less
    } else if difference > 0.0 {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// The element `list[index]` for a JavaScript index: `None` unless the index is a whole number
/// inside the list.
fn element_at<T>(list: &[T], index: f64) -> Option<&T> {
    if index.is_finite() && index >= 0.0 && index.fract() == 0.0 && index < list.len() as f64 { list.get(index as usize) } else { None }
}

/// `DeterministicRandom`: mulberry32.
#[derive(Clone, Debug)]
pub struct DeterministicRandom {
    state: u32,
}

impl DeterministicRandom {
    /// `new DeterministicRandom(seed)`: the seed is taken modulo 2^32.
    pub fn new(seed: f64) -> DeterministicRandom {
        DeterministicRandom { state: to_uint32(seed) }
    }

    /// The next double in `[0, 1)`.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x6d2b_79f5);
        let mut value = self.state;
        value = (value ^ (value >> 15)).wrapping_mul(value | 1);
        value ^= value.wrapping_add((value ^ (value >> 7)).wrapping_mul(value | 61));
        f64::from(value ^ (value >> 14)) / 4_294_967_296.0
    }

    /// A standard normal draw by the Box-Muller transform (the cosine is the platform's).
    pub fn normal(&mut self) -> f64 {
        let left = js_max(f64::from_bits(1), self.next());
        let right = self.next();
        (-2.0 * fdlibm::log(left)).sqrt() * (2.0 * std::f64::consts::PI * right).cos()
    }
}

fn normal_cdf(value: f64) -> f64 {
    let sign = if value < 0.0 { -1.0 } else { 1.0 };
    let x = value.abs() / 2f64.sqrt();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let erf = 1.0 - ((((1.061_405_429 * t - 1.453_152_027) * t + 1.421_413_741) * t - 0.284_496_736) * t + 0.254_829_592) * t * fdlibm::exp(-x * x);
    0.5 * (1.0 + sign * erf)
}

fn inverse_normal(probability: f64) -> f64 {
    let p = js_min(1.0 - 1e-15, js_max(1e-15, probability));
    const A: [f64; 6] =
        [-39.696_830_286_653_76, 220.946_098_424_520_5, -275.928_510_446_968_7, 138.357_751_867_269, -30.664_798_066_147_16, 2.506_628_277_459_239];
    const B: [f64; 5] = [-54.476_098_798_224_06, 161.585_836_858_040_9, -155.698_979_859_886_6, 66.801_311_887_719_72, -13.280_681_552_885_72];
    const C: [f64; 6] =
        [-0.007_784_894_002_430_293, -0.322_396_458_041_136_5, -2.400_758_277_161_838, -2.549_732_539_343_734, 4.374_664_141_464_968, 2.938_163_982_698_783];
    const D: [f64; 4] = [0.007_784_695_709_041_462, 0.322_467_129_070_039_8, 2.445_134_137_142_996, 3.754_408_661_907_416];
    if p < 0.02425 {
        let q = (-2.0 * fdlibm::log(p)).sqrt();
        return (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5]) / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0);
    }
    if p > 1.0 - 0.02425 {
        return -inverse_normal(1.0 - p);
    }
    let q = p - 0.5;
    let r = q * q;
    ((((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q) / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
}

/// `sampleDistribution`: `None` is an incomplete or invalid distribution (`undefined`).
fn sample_distribution(distribution: &Distribution, uniform: f64, normal: f64) -> Option<ScenarioScalar> {
    match distribution.kind.as_str() {
        "uniform" => {
            let (min, max) = (distribution.min?, distribution.max?);
            Some(ScenarioScalar::Number(min + uniform * (max - min)))
        }
        "triangular" => {
            let (min, max, mode) = (distribution.min?, distribution.max?, distribution.mode?);
            if max <= min {
                return None;
            }
            let ratio = (mode - min) / (max - min);
            Some(ScenarioScalar::Number(if uniform < ratio {
                min + (uniform * (max - min) * (mode - min)).sqrt()
            } else {
                max - ((1.0 - uniform) * (max - min) * (max - mode)).sqrt()
            }))
        }
        "normal" => Some(ScenarioScalar::Number(distribution.mean? + normal * distribution.stddev?)),
        "lognormal" => Some(ScenarioScalar::Number(fdlibm::exp(distribution.mean? + normal * distribution.stddev?))),
        "categorical" | "empirical" => {
            let values = distribution.values.as_ref().filter(|values| !values.is_empty())?;
            let Some(probabilities) = &distribution.probabilities else {
                let count = values.len() as f64;
                return element_at(values, js_min(count - 1.0, (uniform * count).floor())).cloned();
            };
            let mut cumulative = 0.0;
            for (index, probability) in probabilities.iter().enumerate() {
                cumulative += probability;
                if uniform <= cumulative {
                    return values.get(index).cloned();
                }
            }
            values.last().cloned()
        }
        _ => None,
    }
}

/// `cholesky`: the lower factor, or `None` when the matrix is not positive semidefinite.
fn cholesky(matrix: &[Vec<f64>]) -> Option<Vec<Vec<f64>>> {
    let size = matrix.len();
    let mut result = vec![vec![0.0f64; size]; size];
    for row in 0..size {
        for column in 0..=row {
            let mut sum = matrix[row][column];
            for (left, right) in result[row][..column].iter().zip(&result[column][..column]) {
                sum -= left * right;
            }
            if row == column {
                if sum < -1e-10 {
                    return None;
                }
                result[row][column] = js_max(0.0, sum).sqrt();
            } else {
                let divisor = result[column][column];
                if divisor == 0.0 {
                    return None;
                }
                result[row][column] = sum / divisor;
            }
        }
    }
    Some(result)
}

fn continuous_input(input: &UncertainInput) -> bool {
    input.range.is_some() || input.distribution.as_ref().is_some_and(|distribution| distribution.kind != "categorical" && distribution.kind != "empirical")
}

fn greatest_common_divisor(left: f64, right: f64) -> f64 {
    let mut a = left.trunc().abs();
    let mut b = right.trunc().abs();
    while b != 0.0 && b.is_finite() {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

/// `mixedUnit`: a hash of the seed and the sample number as a double in `[0, 1)`.
fn mixed_unit(seed: u32, sample: u64) -> f64 {
    let mut value = seed.wrapping_add((sample.wrapping_add(1) as u32).wrapping_mul(0x9e37_79b1));
    value ^= value >> 16;
    value = value.wrapping_mul(0x85eb_ca6b);
    value ^= value >> 13;
    value = value.wrapping_mul(0xc2b2_ae35);
    value ^= value >> 16;
    f64::from(value) / 4_294_967_296.0
}

/// `recordUnresolved`: an issue is kept once, by code, path, candidate and message.
fn record_unresolved(unresolved: &mut Vec<Unresolved>, issue: &Unresolved) {
    if unresolved.iter().any(|existing| {
        existing.code == issue.code && existing.path == issue.path && existing.candidate_id == issue.candidate_id && existing.message == issue.message
    }) {
        return;
    }
    unresolved.push(issue.clone());
}

fn issue(code: &str, message: String) -> Unresolved {
    Unresolved { code: code.to_string(), message, path: None, candidate_id: None, provenance: None, details: None }
}

#[derive(Clone, Copy, Debug)]
struct StratumParameters {
    multiplier: f64,
    offset: f64,
    jitter_seed: u32,
}

/// The planned uniform draws of the continuous inputs of one scenario (`continuousSamples`).
struct ContinuousPlan {
    paths: Vec<String>,
    parameters: Vec<StratumParameters>,
    method: SamplingMethod,
    samples: f64,
    decomposition: Option<Vec<Vec<f64>>>,
}

impl ContinuousPlan {
    fn base_for(&self, path_index: usize, sample: u64) -> f64 {
        let Some(parameter) = self.parameters.get(path_index) else { return f64::NAN };
        if self.method == SamplingMethod::PseudoRandom {
            return mixed_unit(parameter.jitter_seed, sample);
        }
        let stratum = (parameter.multiplier * sample as f64 + parameter.offset) % self.samples;
        (stratum + mixed_unit(parameter.jitter_seed, sample)) / self.samples
    }

    /// The uniform draw of every continuous input path for one sample.
    fn draw(&self, sample: u64) -> HashMap<&str, f64> {
        let mut planned = HashMap::with_capacity(self.paths.len());
        match &self.decomposition {
            None => {
                for (index, path) in self.paths.iter().enumerate() {
                    planned.insert(path.as_str(), self.base_for(index, sample));
                }
            }
            Some(decomposition) => {
                let independent: Vec<f64> = (0..self.paths.len()).map(|index| inverse_normal(self.base_for(index, sample))).collect();
                for (row, path) in self.paths.iter().enumerate() {
                    let sum = decomposition.get(row).map_or(0.0, |coefficients| {
                        coefficients.iter().enumerate().fold(0.0, |sum, (index, coefficient)| sum + coefficient * independent[index])
                    });
                    planned.insert(path.as_str(), normal_cdf(sum));
                }
            }
        }
        planned
    }
}

fn correlation_details(left: &str, right: &str, coefficient: f64) -> Map<Value> {
    let mut details = Map::new();
    details.insert("left".to_string(), Value::from(left));
    details.insert("right".to_string(), Value::from(right));
    details.insert("coefficient".to_string(), json_number(coefficient));
    details
}

fn continuous_samples(
    scenario: &Scenario,
    samples: u64,
    method: SamplingMethod,
    random: &mut DeterministicRandom,
    unresolved: &mut Vec<Unresolved>,
) -> ContinuousPlan {
    let sample_count = samples as f64;
    let inputs: Vec<&UncertainInput> = scenario.uncertain_inputs.iter().flatten().filter(|input| continuous_input(input)).collect();
    let paths: Vec<String> = inputs.iter().map(|input| input.path.clone()).collect();
    let path_set: HashSet<String> = paths.iter().cloned().collect();
    let parameters: Vec<StratumParameters> = paths
        .iter()
        .map(|_| {
            let mut multiplier = js_max(1.0, (random.next() * sample_count).floor());
            while greatest_common_divisor(multiplier, sample_count) != 1.0 {
                multiplier = if multiplier == sample_count { 1.0 } else { multiplier + 1.0 };
            }
            let offset = (random.next() * sample_count).floor();
            let jitter_seed = to_uint32((random.next() * 4_294_967_296.0).floor());
            StratumParameters { multiplier, offset, jitter_seed }
        })
        .collect();
    let mut plan = ContinuousPlan { paths, parameters, method, samples: sample_count, decomposition: None };
    let correlations = scenario.correlations.as_deref().unwrap_or(&[]);
    for correlation in correlations.iter().filter(|correlation| !path_set.contains(correlation.left.as_str()) || !path_set.contains(correlation.right.as_str()))
    {
        let details = correlation_details(&correlation.left, &correlation.right, correlation.coefficient);
        let mut unsupported = issue(
            "CATEGORICAL_CORRELATION_UNSUPPORTED",
            format!("Correlation {} <-> {} includes a discrete or unresolved input and is not modeled", correlation.left, correlation.right),
        );
        unsupported.details = Some(details.clone());
        record_unresolved(unresolved, &unsupported);
        let mut independent = issue(
            "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY",
            format!("Correlation {} <-> {} is declared but its unsupported endpoint is sampled independently", correlation.left, correlation.right),
        );
        independent.details = Some(details);
        record_unresolved(unresolved, &independent);
    }
    let numeric: Vec<_> =
        correlations.iter().filter(|correlation| path_set.contains(correlation.left.as_str()) && path_set.contains(correlation.right.as_str())).collect();
    if numeric.is_empty() {
        return plan;
    }
    let matrix: Vec<Vec<f64>> = plan
        .paths
        .iter()
        .enumerate()
        .map(|(row, left)| {
            plan.paths
                .iter()
                .enumerate()
                .map(|(column, right)| {
                    if row == column {
                        return 1.0;
                    }
                    numeric
                        .iter()
                        .find(|correlation| {
                            (correlation.left == *left && correlation.right == *right) || (correlation.left == *right && correlation.right == *left)
                        })
                        .map_or(0.0, |correlation| correlation.coefficient)
                })
                .collect()
        })
        .collect();
    match cholesky(&matrix) {
        Some(decomposition) => plan.decomposition = Some(decomposition),
        None => {
            record_unresolved(
                unresolved,
                &issue("CORRELATION_MATRIX_INVALID", format!("Scenario {} correlation matrix is not positive semidefinite", scenario.id)),
            );
            record_unresolved(
                unresolved,
                &issue(
                    "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY",
                    format!("Scenario {} declares an invalid correlation matrix; numeric inputs are sampled independently", scenario.id),
                ),
            );
        }
    }
    plan
}

/// `sampledScenario`: the scenario with every uncertain input replaced by one drawn value.
fn sampled_scenario(scenario: &Scenario, continuous: &HashMap<&str, f64>, random: &mut DeterministicRandom, unresolved: &mut Vec<Unresolved>) -> Scenario {
    let mut sampled = scenario.clone();
    for input in scenario.uncertain_inputs.iter().flatten() {
        let planned = continuous.get(input.path.as_str()).copied();
        let value: Option<ScenarioScalar> = if let (Some(range), Some(uniform)) = (&input.range, planned) {
            Some(ScenarioScalar::Number(range.min + uniform * (range.max - range.min)))
        } else if let Some(alternatives) = &input.alternatives {
            let count = alternatives.len() as f64;
            let index = js_min(count - 1.0, (random.next() * count).floor());
            element_at(alternatives, index).cloned()
        } else if let Some(distribution) = &input.distribution {
            let uniform = match planned {
                Some(uniform) => uniform,
                None => random.next(),
            };
            let normal = inverse_normal(uniform);
            sample_distribution(distribution, uniform, normal)
        } else {
            None
        };
        match value {
            None => {
                let mut missing = issue("DISTRIBUTION_PARAMETERS_INVALID", format!("Distribution parameters for {} are incomplete or invalid", input.path));
                missing.path = Some(input.path.clone());
                record_unresolved(unresolved, &missing);
            }
            Some(value) => set_scenario_path_value(&mut sampled, &input.path, &ScenarioValue::Scalar(value)),
        }
    }
    sampled.uncertain_inputs = Some(Vec::new());
    sampled
}

fn quantile_for_confidence(confidence: f64) -> f64 {
    inverse_normal(0.5 + confidence / 2.0)
}

/// `wilsonInterval`: the Wilson score interval of `successes` out of `samples`.
pub fn wilson_interval(successes: f64, samples: f64, confidence: f64) -> LowHigh {
    if samples <= 0.0 {
        return LowHigh { low: 0.0, high: 1.0 };
    }
    let z = quantile_for_confidence(confidence);
    let probability = successes / samples;
    let denominator = 1.0 + (z * z) / samples;
    let centre = (probability + (z * z) / (2.0 * samples)) / denominator;
    let radius = (z / denominator) * ((probability * (1.0 - probability)) / samples + (z * z) / (4.0 * samples * samples)).sqrt();
    LowHigh { low: js_max(0.0, centre - radius), high: js_min(1.0, centre + radius) }
}

/// `quantile` of a sorted list with linear interpolation.
fn quantile(sorted: &[f64], probability: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let position = probability * (sorted.len() - 1) as f64;
    let lower = position.floor();
    let upper = position.ceil();
    let at = |index: f64| element_at(sorted, index).copied().unwrap_or(f64::NAN);
    if lower == upper {
        return at(lower);
    }
    at(lower) + (at(upper) - at(lower)) * (position - lower)
}

/// `orderStatisticInterval`: the normal-approximation interval of a quantile from order statistics.
fn order_statistic_interval(sorted: &[f64], probability: f64, confidence: f64) -> LowHigh {
    if sorted.is_empty() {
        return LowHigh { low: f64::NAN, high: f64::NAN };
    }
    let length = sorted.len() as f64;
    let z = quantile_for_confidence(confidence);
    let centre = probability * (length - 1.0);
    let deviation = z * (length * probability * (1.0 - probability)).sqrt();
    let low_index = js_max(0.0, (centre - deviation).floor());
    let high_index = js_min(length - 1.0, (centre + deviation).ceil());
    let at = |index: f64| element_at(sorted, index).copied().unwrap_or(f64::NAN);
    LowHigh { low: at(low_index), high: at(high_index) }
}

/// `sampledMtthWaitDays`: the day of the first success of a daily check with the given median.
fn sampled_mtth_wait_days(mtth_days: f64, uniform: f64) -> Option<f64> {
    if !mtth_days.is_finite() || mtth_days <= 0.0 {
        return None;
    }
    let log_daily_survival = -std::f64::consts::LN_2 / mtth_days;
    Some((fdlibm::log1p(-js_min(1.0 - f64::EPSILON, uniform)) / log_daily_survival).floor() + 1.0)
}

fn importance_score(moment: &CorrelationMoments) -> Option<f64> {
    let numerator = moment.observations * moment.sum_xy - moment.sum_x * moment.sum_y;
    let left = moment.observations * moment.sum_xx - moment.sum_x * moment.sum_x;
    let right = moment.observations * moment.sum_yy - moment.sum_y * moment.sum_y;
    let denominator = js_max(0.0, left * right).sqrt();
    if moment.observations < 2.0 || denominator == 0.0 {
        return None;
    }
    Some(js_min(1.0, (numerator / denominator).abs()))
}

/// The first-level weight of a character in the ICU root collation, for the characters of
/// identifiers. Characters outside ASCII sort after every ASCII one, by code point.
fn collation_weight(c: char) -> u32 {
    const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if let Some(position) = PUNCTUATION.find(c) {
        return 10 + position as u32;
    }
    match c {
        '\t' => 1,
        '\n' => 2,
        '\u{b}' => 3,
        '\u{c}' => 4,
        '\r' => 5,
        ' ' => 6,
        '0'..='9' => 100 + (c as u32 - '0' as u32),
        'a'..='z' => 200 + (c as u32 - 'a' as u32),
        'A'..='Z' => 200 + (c as u32 - 'A' as u32),
        other => 1000 + other as u32,
    }
}

/// `left.localeCompare(right)` for identifier-like names: punctuation before digits before
/// letters, case folded at the first level and lower case first at the third.
pub fn locale_compare(left: &str, right: &str) -> Ordering {
    let by_primary = left.chars().map(collation_weight).cmp(right.chars().map(collation_weight));
    if by_primary != Ordering::Equal {
        return by_primary;
    }
    for (a, b) in left.chars().zip(right.chars()) {
        if a != b {
            let (a_lower, b_lower) = (a.is_lowercase(), b.is_lowercase());
            if a_lower != b_lower {
                return if a_lower { Ordering::Less } else { Ordering::Greater };
            }
        }
    }
    compare_code_units(left, right)
}

fn probability_of(candidate: &ExactCandidateEvaluation) -> Option<f64> {
    candidate.probability.as_ref().map(|probability| probability.to_number())
}

/// `chooseWinner`: the indexes of the candidates one draw selects.
fn choose_winner(surface: &WeightedSurface<'_>, candidates: &[ExactCandidateEvaluation], random: &mut DeterministicRandom) -> Vec<usize> {
    match surface.adapter.selection_rule {
        SelectionRule::IndependentChance => {
            let mut selected = Vec::new();
            for (index, candidate) in candidates.iter().enumerate() {
                if let Some(probability) = probability_of(candidate)
                    && random.next() < probability
                {
                    selected.push(index);
                }
            }
            selected
        }
        SelectionRule::ProportionalCategorical => {
            let draw = if surface.adapter.id == crate::model::AdapterId::EventOptionAiChance { (random.next() * 100.0).floor() / 100.0 } else { random.next() };
            let mut cumulative = 0.0;
            for (index, candidate) in candidates.iter().enumerate() {
                let share = if surface.adapter.id == crate::model::AdapterId::RandomList { &candidate.path_probability } else { &candidate.probability };
                cumulative += share.as_ref().map_or(0.0, |share| share.to_number());
                if draw < cumulative {
                    return vec![index];
                }
            }
            Vec::new()
        }
        SelectionRule::UniformScoreRace => {
            let mut winner: Option<usize> = None;
            let mut maximum = f64::NEG_INFINITY;
            for (index, candidate) in candidates.iter().enumerate() {
                let value = candidate.value.as_ref().map_or(0.0, |value| value.to_number());
                let draw = random.next() * js_max(0.0, value);
                if value > 0.0 && draw > maximum {
                    maximum = draw;
                    winner = Some(index);
                }
            }
            winner.into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// `candidateSelectionSupported`: whether each candidate's selection frequency can be reported.
fn candidate_selection_supported(surface: &WeightedSurface<'_>, candidates: &[ExactCandidateEvaluation]) -> Vec<bool> {
    match surface.adapter.selection_rule {
        SelectionRule::ScoreOnly | SelectionRule::MedianDailyHazard => candidates.iter().map(|_| false).collect(),
        SelectionRule::IndependentChance => candidates
            .iter()
            .map(|candidate| candidate.eligibility != TriState::Unresolved && candidate.probability.is_some() && candidate.unresolved.is_empty())
            .collect(),
        _ => {
            let complete = surface.pool_complete
                && candidates.iter().all(|candidate| {
                    candidate.eligibility != TriState::Unresolved
                        && candidate.probability.is_some()
                        && (surface.adapter.id != crate::model::AdapterId::RandomList || candidate.path_probability.is_some())
                        && candidate.unresolved.is_empty()
                });
            candidates.iter().map(|_| complete).collect()
        }
    }
}

/// `simulateSurface`: `samples` seeded draws of every scenario against the surface.
///
/// `cancelled` is polled every 4096 samples; a `true` answer ends the run with [`Cancelled`].
#[allow(clippy::too_many_arguments)]
pub fn simulate_surface(
    surface: &WeightedSurface<'_>,
    scenarios: &[Scenario],
    definitions: &Definitions<'_>,
    samples: u64,
    seed: f64,
    confidence_level: f64,
    sampling_method: SamplingMethod,
    rare_outcome_minimum_observations: f64,
    cancelled: &dyn Fn() -> bool,
) -> Result<SimulationResult, Cancelled> {
    let mut summaries: Vec<SimulationSummary> = Vec::new();
    let mut unresolved: Vec<Unresolved> = Vec::new();
    let candidate_count = surface.candidates.len();
    let sample_count = samples as f64;
    for (scenario_index, scenario) in scenarios.iter().enumerate() {
        let scenario_seed = seed + scenario_index as f64 * 1_000_003.0;
        let mut random = DeterministicRandom::new(scenario_seed);
        let mut timing_random = DeterministicRandom { state: to_uint32(scenario_seed) ^ 0x9e37_79b9 };
        let mut reservoir_random = DeterministicRandom { state: to_uint32(scenario_seed) ^ 0x85eb_ca6b };
        let plan = continuous_samples(scenario, samples, sampling_method, &mut random, &mut unresolved);
        let mut selections = vec![0u64; candidate_count];
        let mut first_half_selections = vec![0u64; candidate_count];
        let mut eligible = vec![0u64; candidate_count];
        let mut raw_totals = vec![0.0f64; candidate_count];
        let mut raw_counts = vec![0u64; candidate_count];
        let mut selection_supported = vec![true; candidate_count];
        let timing_reservoir_capacity = ((100_000 / candidate_count.max(1)) as u64).max(1) as usize;
        let mut timing_reservoirs: Vec<Vec<f64>> = vec![Vec::new(); candidate_count];
        let mut timing_evaluations = vec![0u64; candidate_count];
        let mut uncertain_paths: Vec<&str> = scenario.uncertain_inputs.iter().flatten().map(|input| input.path.as_str()).collect();
        uncertain_paths.sort_by(|left, right| compare_code_units(left, right));
        let mut importance: IndexMap<String, CorrelationMoments> = IndexMap::new();
        let half = samples / 2;
        for sample in 0..samples {
            if (sample & 4095) == 0 && cancelled() {
                return Err(Cancelled);
            }
            let sampled = sampled_scenario(scenario, &plan.draw(sample), &mut random, &mut unresolved);
            let candidates = evaluate_exact_candidates(surface, &sampled, definitions);
            for candidate in &candidates {
                for item in &candidate.unresolved {
                    record_unresolved(&mut unresolved, item);
                }
            }
            let supported = candidate_selection_supported(surface, &candidates);
            for (index, value) in supported.iter().enumerate() {
                if let Some(slot) = selection_supported.get_mut(index) {
                    *slot = *slot && *value;
                }
            }
            for (index, candidate) in candidates.iter().enumerate() {
                if index >= candidate_count {
                    break;
                }
                if candidate.eligibility == TriState::True {
                    eligible[index] += 1;
                }
                if let Some(value) = &candidate.value {
                    raw_totals[index] += value.to_number();
                    raw_counts[index] += 1;
                }
                if surface.adapter.selection_rule == SelectionRule::MedianDailyHazard
                    && candidate.eligibility == TriState::True
                    && candidate.value.is_some()
                    && candidate.unresolved.is_empty()
                {
                    let mtth = candidate.value.as_ref().map_or(0.0, |value| value.to_number());
                    let draw = timing_random.next();
                    if let Some(wait) = sampled_mtth_wait_days(mtth, draw) {
                        timing_evaluations[index] += 1;
                        let reservoir = &mut timing_reservoirs[index];
                        if reservoir.len() < timing_reservoir_capacity {
                            reservoir.push(wait);
                        } else {
                            let replacement = (reservoir_random.next() * timing_evaluations[index] as f64).floor();
                            if replacement < timing_reservoir_capacity as f64
                                && let Some(slot) = reservoir.get_mut(replacement as usize)
                            {
                                *slot = wait;
                            }
                        }
                    }
                }
            }
            for input_path in &uncertain_paths {
                let Some(ScenarioValue::Scalar(ScenarioScalar::Number(input))) = sampled.state.get(*input_path) else { continue };
                let input = *input;
                if !input.is_finite() {
                    continue;
                }
                for candidate in &candidates {
                    let Some(output) = candidate.value.as_ref().map(|value| value.to_number()) else { continue };
                    if !output.is_finite() {
                        continue;
                    }
                    let moment = importance.entry(format!("{input_path}\0{}", candidate.id)).or_default();
                    moment.observations += 1.0;
                    moment.sum_x += input;
                    moment.sum_y += output;
                    moment.sum_xx += input * input;
                    moment.sum_yy += output * output;
                    moment.sum_xy += input * output;
                }
            }
            let mut selected: Vec<usize> = Vec::new();
            if supported.iter().all(|value| *value) {
                selected.extend(choose_winner(surface, &candidates, &mut random));
            } else if surface.adapter.selection_rule == SelectionRule::IndependentChance {
                for (index, candidate) in candidates.iter().enumerate() {
                    if !supported.get(index).copied().unwrap_or(false) {
                        continue;
                    }
                    if let Some(probability) = probability_of(candidate)
                        && random.next() < probability
                    {
                        selected.push(index);
                    }
                }
            }
            for winner in selected {
                if winner >= candidate_count {
                    continue;
                }
                selections[winner] += 1;
                if sample < half {
                    first_half_selections[winner] += 1;
                }
            }
        }
        let first_half_samples = (sample_count / 2.0).floor();
        let second_half_samples = sample_count - first_half_samples;
        let maximum_frequency_delta = (0..candidate_count).map(|index| {
            if !selection_supported[index] || first_half_samples == 0.0 || second_half_samples == 0.0 {
                return 0.0;
            }
            let first = first_half_selections[index] as f64 / first_half_samples;
            let second = (selections[index] - first_half_selections[index]) as f64 / second_half_samples;
            (first - second).abs()
        });
        let maximum_frequency_delta = maximum_frequency_delta.fold(f64::NEG_INFINITY, js_max);
        let maximum_frequency_delta = js_max(maximum_frequency_delta, 0.0);
        for (index, count) in selections.iter().enumerate() {
            if selection_supported[index] && *count > 0 && (*count as f64) < rare_outcome_minimum_observations {
                let candidate_id = surface.candidates[index].id.clone();
                let mut rare = issue(
                    "MONTE_CARLO_RARE_OUTCOME_UNRESOLVED",
                    format!("{candidate_id} was observed only {count} time(s); the sampled frequency is not stable at the requested precision"),
                );
                rare.candidate_id = Some(candidate_id);
                let mut details = Map::new();
                details.insert("observedSelections".to_string(), Value::from(*count));
                details.insert("samples".to_string(), Value::from(samples));
                details.insert("minimumStableObservations".to_string(), json_number(rare_outcome_minimum_observations));
                rare.details = Some(details);
                record_unresolved(&mut unresolved, &rare);
            }
        }
        let mut global_importance: Vec<GlobalImportance> = Vec::new();
        for (key, moment) in &importance {
            let Some(score) = importance_score(moment) else { continue };
            let mut parts = key.split('\0');
            let (Some(path), Some(candidate_id)) = (parts.next(), parts.next()) else { continue };
            global_importance.push(GlobalImportance {
                path: path.to_string(),
                candidate_id: candidate_id.to_string(),
                metric: "raw_value".to_string(),
                score,
                method: "absolute_pearson_correlation".to_string(),
                observations: moment.observations,
            });
        }
        js_sort_by(&mut global_importance, |left, right| {
            let difference = right.score - left.score;
            if difference != 0.0 && !difference.is_nan() {
                return if difference < 0.0 { Ordering::Less } else { Ordering::Greater };
            }
            locale_compare(&left.path, &right.path).then_with(|| locale_compare(&left.candidate_id, &right.candidate_id))
        });
        let candidates: Vec<SimulationCandidate> = surface
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let mut sorted_timing = timing_reservoirs[index].clone();
                js_sort_by(&mut sorted_timing, |left, right| numeric_order(*left, *right));
                let has_timing = !sorted_timing.is_empty();
                let supported = selection_supported[index];
                SimulationCandidate {
                    id: candidate.id.clone(),
                    frequency: supported.then(|| selections[index] as f64 / sample_count),
                    confidence_interval: supported.then(|| wilson_interval(selections[index] as f64, sample_count, confidence_level)),
                    observed_selections: supported.then_some(selections[index] as f64),
                    raw_mean: (raw_counts[index] > 0).then(|| raw_totals[index] / raw_counts[index] as f64),
                    eligibility_frequency: eligible[index] as f64 / sample_count,
                    timing_quantiles_days: has_timing.then(|| TimingQuantiles {
                        p10: quantile(&sorted_timing, 0.1),
                        p50: quantile(&sorted_timing, 0.5),
                        p90: quantile(&sorted_timing, 0.9),
                        p95: quantile(&sorted_timing, 0.95),
                    }),
                    timing_quantile_intervals: has_timing.then(|| TimingQuantileIntervals {
                        p10: order_statistic_interval(&sorted_timing, 0.1, confidence_level),
                        p50: order_statistic_interval(&sorted_timing, 0.5, confidence_level),
                        p90: order_statistic_interval(&sorted_timing, 0.9, confidence_level),
                        p95: order_statistic_interval(&sorted_timing, 0.95, confidence_level),
                    }),
                    timing_sample_count: has_timing.then_some(sorted_timing.len() as f64),
                    timing_evaluations: has_timing.then_some(timing_evaluations[index] as f64),
                    timing_reservoir_capacity: has_timing.then_some(timing_reservoir_capacity as f64),
                    timing_method: has_timing.then(|| "sampled_discrete_daily_hazard".to_string()),
                    timing_confidence_method: has_timing.then(|| "normal_order_statistic".to_string()),
                }
            })
            .collect();
        summaries.push(SimulationSummary {
            scenario_id: scenario.id.clone(),
            samples: sample_count,
            seed: scenario_seed,
            sampling_method,
            rng: "mulberry32".to_string(),
            stopping_rule: "fixed_sample_budget".to_string(),
            confidence_level,
            confidence_method: "wilson_score".to_string(),
            effective_sample_size: sample_count,
            global_importance,
            convergence: SimulationConvergence { first_half_samples, second_half_samples, maximum_frequency_delta },
            candidates,
        });
    }
    Ok(SimulationResult { summaries, unresolved })
}

#[cfg(test)]
#[path = "sampling_test_support.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "simulation_tests.rs"]
mod tests;
