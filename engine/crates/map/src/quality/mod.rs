//! Border quality, natural lands, identifier allocation previews and the territory quality
//! verdicts (packet at5-map-quality).
//!
//! Ported from `src/hoi4_agent_tools/map/` (`border-quality.ts`, `border-quality-input.ts`,
//! `natural-lands.ts`, `territory-quality.ts`, and `allocateMapIdentifiers` with its helpers from
//! `operations.ts`), commit `b55a8aad`. Each module names its source in its header and in this
//! crate's `PROVENANCE.md`.
//!
//! - [`border`]: the border-naturalness metric (ADR 0059).
//! - [`input`]: its input from a scanned map, and the inline summary.
//! - [`lands`]: natural lands.
//! - [`territory`]: the verdicts the territory and world operations report.
//! - [`allocation`]: deterministic state, province and colour identifiers.
//! - [`inspect`]: the parts of `tool.map_inspect` that call the modules above.
//! - [`paint`]: the `border-quality` overlay of the offline render.
//!
//! Engine operations (parity checks and callers that hold files, not an index): `map.border_quality`,
//! `map.natural_lands`, `map.allocate` and `map.territory_quality`, framed like `map.validate` (`files` plus their bytes).

use hoi4_core::ops::{OpContext, Registry};

pub mod allocation;
pub mod border;
pub mod input;
pub mod inspect;
pub mod lands;
pub mod ops;
pub mod paint;
pub mod territory;

/// `Math.round(value * 10 ** places) / 10 ** places`.
pub(crate) fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    crate::relief::math::js_round(value * scale) / scale
}

/// `Math.hypot(a, b)` as V8 computes it: scale by the larger magnitude and sum the squares with
/// Kahan compensation, so the last bit matches Node.
pub(crate) fn js_hypot(a: f64, b: f64) -> f64 {
    let (x, y) = (a.abs(), b.abs());
    if x == f64::INFINITY || y == f64::INFINITY {
        return f64::INFINITY;
    }
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    let max = if x > y { x } else { y };
    if max == 0.0 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    let mut compensation = 0.0f64;
    for value in [x, y] {
        let n = value / max;
        let summand = n * n - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * max
}

/// `Number.prototype.toFixed` for a non-negative value: the nearest decimal, halves rounded up.
pub(crate) fn js_to_fixed(value: f64, digits: usize) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    // The exact decimal expansion shows a tie; Rust rounds ties to even, JavaScript rounds up.
    let exact = format!("{:.*}", digits + 60, value.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((exact.as_str(), ""));
    let (kept, rest) = fraction.split_at(digits.min(fraction.len()));
    let tie = rest.starts_with('5') && rest[1..].bytes().all(|b| b == b'0');
    let mut text = format!("{:.*}", digits, value.abs());
    if tie {
        // Round the kept digits up by hand.
        let mut digits_text: Vec<u8> = format!("{whole}{kept}").into_bytes();
        let mut at = digits_text.len();
        loop {
            if at == 0 {
                digits_text.insert(0, b'1');
                break;
            }
            at -= 1;
            if digits_text[at] == b'9' {
                digits_text[at] = b'0';
            } else {
                digits_text[at] += 1;
                break;
            }
        }
        let all = String::from_utf8(digits_text).unwrap_or_default();
        let split = all.len() - digits;
        text = if digits == 0 { all } else { format!("{}.{}", &all[..split], &all[split..]) };
    }
    if value.is_sign_negative() && value != 0.0 { format!("-{text}") } else { text }
}

/// Adds this module's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    registry.add_fn("map.border_quality", |_: &OpContext, request, payload| ops::payload_response(ops::border_quality_op(request, payload)));
    registry.add_fn("map.natural_lands", |_: &OpContext, request, payload| ops::payload_response(ops::natural_lands_op(request, payload)));
    registry.add_fn("map.territory_quality", |_: &OpContext, request, payload| ops::payload_response(ops::territory_quality_op(request, payload)));
    registry.add_fn("map.allocate", |_: &OpContext, request, payload| ops::payload_response(ops::allocate_op(request, payload)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_fixed_rounds_ties_up_like_javascript() {
        assert_eq!(js_to_fixed(1.25, 1), "1.3");
        assert_eq!(js_to_fixed(0.75, 1), "0.8");
        assert_eq!(js_to_fixed(0.35, 1), "0.3");
        assert_eq!(js_to_fixed(2.0, 1), "2.0");
        assert_eq!(js_to_fixed(9.95, 1), "9.9");
        assert_eq!(js_to_fixed(0.0, 1), "0.0");
        assert_eq!(js_to_fixed(99.75, 1), "99.8");
    }

    #[test]
    fn round_matches_math_round() {
        assert_eq!(round(0.12345, 4), 0.1235);
        assert_eq!(round(2.5, 0), 3.0);
        assert_eq!(round(12.0 / 7.0, 2), 1.71);
    }

    #[test]
    fn hypot_of_a_pythagorean_pair_is_exact() {
        assert_eq!(js_hypot(3.0, 4.0), 5.0);
        assert_eq!(js_hypot(0.0, 0.0), 0.0);
        assert_eq!(js_hypot(-6.0, 8.0), 10.0);
    }
}
