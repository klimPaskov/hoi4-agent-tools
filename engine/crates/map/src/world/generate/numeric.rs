//! Number helpers of `generateWorld` that must follow JavaScript, not the host's C library.
//!
//! Ported from the semantics of V8's `Math.hypot` (`src/builtins/math.tq`): the arguments are
//! scaled by their largest absolute value, squared and added with Kahan compensation, and the
//! square root is scaled back. The result differs from `f64::hypot` in the last bit for some
//! inputs, and `generateWorld` compares and rounds such values.

/// `Math.hypot(...values)`.
pub fn js_hypot(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut max = 0.0f64;
    let mut any_nan = false;
    for &value in values {
        if value.is_nan() {
            any_nan = true;
        } else {
            let absolute = value.abs();
            if absolute > max {
                max = absolute;
            }
        }
    }
    if max == f64::INFINITY {
        return f64::INFINITY;
    }
    if any_nan {
        return f64::NAN;
    }
    if max == 0.0 {
        return 0.0;
    }
    // Kahan summation of the scaled squares; dividing by `max` avoids overflow and underflow.
    let mut sum = 0.0f64;
    let mut compensation = 0.0f64;
    for &value in values {
        let scaled = value.abs() / max;
        let summand = scaled * scaled - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * max
}

/// `Math.hypot(x, y)`.
pub fn hypot2(x: f64, y: f64) -> f64 {
    js_hypot(&[x, y])
}

/// `Math.hypot(x, y, z)`.
pub fn hypot3(x: f64, y: f64, z: f64) -> f64 {
    js_hypot(&[x, y, z])
}

/// `Math.sign`: zero and NaN keep their value.
pub fn js_sign(value: f64) -> f64 {
    if value > 0.0 {
        1.0
    } else if value < 0.0 {
        -1.0
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hypot_matches_the_exact_cases() {
        assert_eq!(hypot2(3.0, 4.0), 5.0);
        assert_eq!(hypot2(0.0, 0.0), 0.0);
        assert_eq!(hypot3(0.0, 0.0, 8.0), 8.0);
        assert_eq!(hypot2(f64::INFINITY, f64::NAN), f64::INFINITY);
        assert!(hypot2(f64::NAN, 1.0).is_nan());
        assert_eq!(js_hypot(&[]), 0.0);
        assert_eq!(hypot2(-6.0, 8.0), 10.0);
    }

    #[test]
    fn sign_keeps_zero_and_nan() {
        assert_eq!(js_sign(-3.5), -1.0);
        assert_eq!(js_sign(2.0), 1.0);
        assert!(js_sign(-0.0).is_sign_negative());
        assert!(js_sign(f64::NAN).is_nan());
    }
}
