//! JavaScript number formatting and arithmetic the quality text depends on.

use serde_json::Value;

/// `value.toFixed(digits)`: the exact decimal expansion is rounded half up, so a tie goes to the
/// larger magnitude (the formatter's own round-half-to-even would differ).
pub fn to_fixed(value: f64, digits: usize) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            "NaN".into()
        } else if value < 0.0 {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    let negative = value < 0.0;
    let exact = format!("{:.*}", digits + 40, value.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((&exact, ""));
    let kept = &fraction[..digits];
    let round_up = fraction.as_bytes().get(digits).is_some_and(|d| *d >= b'5');
    let mut scaled: u128 = format!("{whole}{kept}").parse().unwrap_or(0);
    if round_up {
        scaled += 1;
    }
    let text = format!("{scaled:0>width$}", width = digits + 1);
    let split = text.len() - digits;
    let body = if digits == 0 { text.clone() } else { format!("{}.{}", &text[..split], &text[split..]) };
    if negative { format!("-{body}") } else { body }
}

/// `Math.round`: halves go toward positive infinity.
pub fn math_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `String(value)` for the integral and fractional values the texts print.
pub fn number_text(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e21 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

/// A JSON number the way `JSON.stringify` writes a JavaScript number: integral values carry no fraction.
pub fn json_number(value: f64) -> Value {
    if value.is_finite() && value == value.trunc() && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// `Math.hypot(a, b)` as V8 computes it (scaled, with a compensated sum).
pub fn hypot(first: f64, second: f64) -> f64 {
    let values = [first.abs(), second.abs()];
    let max = values[0].max(values[1]);
    if max == 0.0 {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut compensation = 0.0;
    for value in values {
        let n = value / max;
        let summand = n * n - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    f64::sqrt(sum) * max
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_fixed_matches_javascript() {
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(0.03125, 4), "0.0313");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(-0.001, 2), "-0.00");
        assert_eq!(to_fixed(12.345, 1), "12.3");
        assert_eq!(to_fixed(0.5, 2), "0.50");
    }

    #[test]
    fn numbers_print_without_a_trailing_fraction() {
        assert_eq!(number_text(3.0), "3");
        assert_eq!(number_text(0.5), "0.5");
        assert_eq!(json_number(2.0), Value::from(2));
        assert_eq!(math_round(2.5), 3.0);
        assert_eq!(math_round(-2.5), -2.0);
    }
}
