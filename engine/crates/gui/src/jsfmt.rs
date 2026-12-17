//! JavaScript number and string behaviour the SVG text depends on.
//!
//! The renderer writes numbers with template strings, so the bytes of an SVG equal Node's only
//! when numbers print as `Number.prototype.toString` prints them and rounding is
//! `Math.round(value * 1000) / 1000`.

/// `Number.prototype.toString` for a finite number (`-0` prints `0`).
pub fn js_number(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        return "0".to_string();
    }
    let formatted = format!("{:e}", value.abs());
    let (mantissa, exponent) = formatted.split_once('e').unwrap_or((&formatted, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let k = digits.len() as i32;
    let n = exponent.parse::<i32>().unwrap_or(0) + 1;
    let mut out = String::new();
    if value < 0.0 {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if n > 0 { '+' } else { '-' });
        out.push_str(&(n - 1).abs().to_string());
    }
    out
}

/// `Math.round`: ties go toward positive infinity.
pub fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// The renderer's `finite`: zero for a non-finite value, else rounded to three decimals.
pub fn finite(value: f64) -> f64 {
    if value.is_finite() { js_round(value * 1000.0) / 1000.0 } else { 0.0 }
}

/// `${finite(value)}`.
pub fn f(value: f64) -> String {
    js_number(finite(value))
}

/// `Number(value.toFixed(9))` written back as a number.
pub fn fixed9(value: f64) -> String {
    let text = format!("{value:.9}");
    js_number(text.parse::<f64>().unwrap_or(0.0))
}

/// The renderer's `escapeXml`.
pub fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_numbers_as_javascript_does() {
        assert_eq!(js_number(5.0), "5");
        assert_eq!(js_number(-0.0), "0");
        assert_eq!(js_number(0.5), "0.5");
        assert_eq!(js_number(1e21), "1e+21");
        assert_eq!(js_number(0.000001), "0.000001");
        assert_eq!(js_number(0.0000001), "1e-7");
        assert_eq!(js_number(123456.789), "123456.789");
    }

    #[test]
    fn rounds_ties_toward_positive_infinity() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(-0.4), -0.0);
        assert_eq!(f(1.23456), "1.235");
        assert_eq!(f(-1.0005), "-1");
        assert_eq!(f(f64::NAN), "0");
    }

    #[test]
    fn fixed_nine_matches_to_fixed_then_number() {
        assert_eq!(fixed9(0.299), "0.299");
        assert_eq!(fixed9(1.0), "1");
        assert_eq!(fixed9(0.1234567891234), "0.123456789");
    }
}
