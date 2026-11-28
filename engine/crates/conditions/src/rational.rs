//! Exact rational arithmetic for Clausewitz decimal literals and modifier chains.
//!
//! Ported from `src/hoi4_agent_tools/probability/rational.ts` (`Rational`, `sumRationals`,
//! `uniformRaceProbabilities`), commit `a21e67d8`. Values are normalised the same way (positive
//! denominator, lowest terms), `to_number` divides the two integers converted to doubles as the
//! TypeScript did, and `to_json` has the TypeScript `toJSON` shape.

use std::collections::HashMap;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rational {
    pub numerator: BigInt,
    pub denominator: BigInt,
}

/// `Number(bigint)` of JavaScript: the nearest double, infinite when out of range.
fn bigint_to_f64(value: &BigInt) -> f64 {
    value.to_f64().unwrap_or(if value.is_negative() { f64::NEG_INFINITY } else { f64::INFINITY })
}

impl Rational {
    /// `new Rational(numerator, denominator)`; `None` for a zero denominator (a `RangeError`).
    pub fn new(numerator: BigInt, denominator: BigInt) -> Option<Rational> {
        if denominator.is_zero() {
            return None;
        }
        let mut divisor = numerator.gcd(&denominator);
        if divisor.is_zero() {
            divisor = BigInt::one();
        }
        let sign = if denominator.is_negative() { BigInt::from(-1) } else { BigInt::one() };
        Some(Rational { numerator: (&numerator / &divisor) * &sign, denominator: (&denominator / &divisor) * sign })
    }

    pub fn from_int(value: impl Into<BigInt>) -> Rational {
        Rational { numerator: value.into(), denominator: BigInt::one() }
    }

    pub fn zero() -> Rational {
        Rational::from_int(0)
    }

    pub fn one() -> Rational {
        Rational::from_int(1)
    }

    /// `Rational.parse` of a string: an optionally signed decimal with an optional exponent.
    pub fn parse(value: &str) -> Option<Rational> {
        let source = value.trim();
        let bytes = source.as_bytes();
        let mut i = 0usize;
        let mut negative = false;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            negative = bytes[i] == b'-';
            i += 1;
        }
        let int_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == int_start {
            return None;
        }
        let int_digits = &source[int_start..i];
        let mut frac_digits = "";
        if i < bytes.len() && bytes[i] == b'.' {
            let frac_start = i + 1;
            let mut j = frac_start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == frac_start {
                return None;
            }
            frac_digits = &source[frac_start..j];
            i = j;
        }
        let mut exponent: i64 = 0;
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            let mut j = i + 1;
            let mut exp_negative = false;
            if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
                exp_negative = bytes[j] == b'-';
                j += 1;
            }
            let exp_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == exp_start {
                return None;
            }
            let magnitude: i64 = source[exp_start..j].parse().ok()?;
            exponent = if exp_negative { -magnitude } else { magnitude };
            i = j;
        }
        if i != bytes.len() {
            return None;
        }
        let exponent = exponent - frac_digits.len() as i64;
        if exponent.abs() > 10_000 {
            return None;
        }
        let mut integer: BigInt = format!("{int_digits}{frac_digits}").parse().ok()?;
        if negative {
            integer = -integer;
        }
        let power = BigInt::from(10).pow(exponent.unsigned_abs() as u32);
        if exponent >= 0 { Rational::new(integer * power, BigInt::one()) } else { Rational::new(integer, power) }
    }

    /// `Rational.parse` of a JavaScript number (its `String(value)` form); `None` for a non-finite one.
    pub fn from_f64(value: f64) -> Option<Rational> {
        if !value.is_finite() {
            return None;
        }
        Rational::parse(&js_number_string(value))
    }

    pub fn add(&self, other: &Rational) -> Rational {
        Rational::new(&self.numerator * &other.denominator + &other.numerator * &self.denominator, &self.denominator * &other.denominator)
            .expect("denominators are non-zero")
    }

    pub fn subtract(&self, other: &Rational) -> Rational {
        self.add(&other.negate())
    }

    pub fn multiply(&self, other: &Rational) -> Rational {
        Rational::new(&self.numerator * &other.numerator, &self.denominator * &other.denominator).expect("denominators are non-zero")
    }

    /// `divide`; `None` when `other` is zero (a `RangeError`).
    pub fn divide(&self, other: &Rational) -> Option<Rational> {
        if other.numerator.is_zero() {
            return None;
        }
        Rational::new(&self.numerator * &other.denominator, &self.denominator * &other.numerator)
    }

    pub fn pow(&self, exponent: u32) -> Rational {
        Rational::new(self.numerator.pow(exponent), self.denominator.pow(exponent)).expect("denominator is non-zero")
    }

    pub fn negate(&self) -> Rational {
        Rational { numerator: -&self.numerator, denominator: self.denominator.clone() }
    }

    pub fn compare(&self, other: &Rational) -> std::cmp::Ordering {
        (&self.numerator * &other.denominator).cmp(&(&other.numerator * &self.denominator))
    }

    pub fn min(&self, other: &Rational) -> Rational {
        if self.compare(other).is_le() { self.clone() } else { other.clone() }
    }

    pub fn max(&self, other: &Rational) -> Rational {
        if self.compare(other).is_ge() { self.clone() } else { other.clone() }
    }

    pub fn is_zero(&self) -> bool {
        self.numerator.is_zero()
    }

    pub fn is_negative(&self) -> bool {
        self.numerator.is_negative()
    }

    pub fn to_number(&self) -> f64 {
        bigint_to_f64(&self.numerator) / bigint_to_f64(&self.denominator)
    }

    pub fn to_decimal(&self, maximum_places: usize) -> String {
        let sign = if self.numerator.is_negative() { "-" } else { "" };
        let numerator = self.numerator.abs();
        let integer = &numerator / &self.denominator;
        let mut remainder = &numerator % &self.denominator;
        if remainder.is_zero() {
            return format!("{sign}{integer}");
        }
        let mut decimals = String::new();
        let ten = BigInt::from(10);
        let mut index = 0usize;
        while index < maximum_places && !remainder.is_zero() {
            remainder *= &ten;
            decimals.push_str(&(&remainder / &self.denominator).to_string());
            remainder = &remainder % &self.denominator;
            index += 1;
        }
        format!("{sign}{integer}.{decimals}")
    }

    /// `toJSON`: `{ numerator, denominator, decimal, value }`.
    pub fn to_json(&self) -> Value {
        json!({
            "numerator": self.numerator.to_string(),
            "denominator": self.denominator.to_string(),
            "decimal": self.to_decimal(18),
            "value": json_number(self.to_number()),
        })
    }
}

/// A finite double as a JSON number, an integral one without a fraction, as `JSON.stringify` writes it.
pub fn json_number(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
    if value == value.trunc() && value.abs() < 9.007_199_254_740_992e15 {
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
}

/// The text of `String(number)` for a finite double, as far as `Rational::parse` needs it.
fn js_number_string(value: f64) -> String {
    let scientific = format!("{value:e}");
    if let Some(position) = scientific.find('e') {
        let exponent: i32 = scientific[position + 1..].parse().unwrap_or(0);
        if (-6..21).contains(&exponent) {
            return format!("{value}");
        }
    }
    scientific
}

pub fn sum_rationals(values: &[Rational]) -> Rational {
    values.iter().fold(Rational::zero(), |sum, value| sum.add(value))
}

fn key(value: &Rational) -> (BigInt, BigInt) {
    (value.numerator.clone(), value.denominator.clone())
}

/// Exact probability that each independent U(0, weight) score wins the maximum race.
pub fn uniform_race_probabilities(weights: &[Rational]) -> Vec<Rational> {
    let zero = Rational::zero();
    let positive: Vec<Rational> = weights.iter().map(|weight| weight.max(&zero)).collect();
    if positive.iter().all(Rational::is_zero) {
        return weights.iter().map(|_| Rational::zero()).collect();
    }
    let mut ordered: Vec<Rational> = positive.iter().filter(|weight| !weight.is_zero()).cloned().collect();
    ordered.sort_by(|left, right| left.compare(right));
    let mut groups: Vec<(Rational, usize)> = Vec::new();
    for weight in &ordered {
        match groups.last_mut() {
            Some(last) if last.0.compare(weight).is_eq() => last.1 += 1,
            _ => groups.push((weight.clone(), 1)),
        }
    }
    let mut active_product = ordered.iter().fold(Rational::one(), |product, weight| product.multiply(weight));
    let mut active_count = ordered.len();
    let mut low = Rational::zero();
    let mut cumulative = Rational::zero();
    let mut by_weight: HashMap<(BigInt, BigInt), Rational> = HashMap::new();
    for (weight, count) in &groups {
        let contribution = weight
            .pow(active_count as u32)
            .subtract(&low.pow(active_count as u32))
            .divide(&Rational::from_int(active_count as u64))
            .and_then(|value| value.divide(&active_product))
            .expect("the active count and product are positive");
        cumulative = cumulative.add(&contribution);
        by_weight.insert(key(weight), cumulative.clone());
        for _ in 0..*count {
            active_product = active_product.divide(weight).expect("weights are positive");
        }
        active_count -= count;
        low = weight.clone();
    }
    positive.iter().map(|weight| by_weight.get(&key(weight)).cloned().unwrap_or_else(Rational::zero)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(text: &str) -> Rational {
        Rational::parse(text).unwrap()
    }

    #[test]
    fn normalises_and_parses_decimals() {
        assert_eq!(r("0.5").to_json()["numerator"], "1");
        assert_eq!(r("0.5").to_json()["denominator"], "2");
        assert_eq!(r("-1.25e1").to_decimal(18), "-12.5");
        assert_eq!(r("+3").to_decimal(18), "3");
        assert!(Rational::parse("abc").is_none());
        assert!(Rational::parse("1.").is_none());
        assert!(Rational::parse("1e20000").is_none());
        assert!(Rational::new(1.into(), 0.into()).is_none());
        assert_eq!(Rational::new(1.into(), (-2).into()).unwrap().to_decimal(18), "-0.5");
    }

    #[test]
    fn arithmetic_is_exact() {
        let third = Rational::new(1.into(), 3.into()).unwrap();
        assert_eq!(third.add(&third).add(&third), Rational::one());
        assert_eq!(third.to_decimal(5), "0.33333");
        assert!(Rational::one().divide(&Rational::zero()).is_none());
        assert_eq!(r("0.1").add(&r("0.2")), r("0.3"));
    }

    #[test]
    fn uniform_race_of_two_equal_weights_is_one_half_each() {
        let result = uniform_race_probabilities(&[r("1"), r("1")]);
        assert_eq!(result[0], r("0.5"));
        assert_eq!(result[1], r("0.5"));
        let skew = uniform_race_probabilities(&[r("1"), r("2"), r("0")]);
        assert_eq!(skew[2], Rational::zero());
        assert_eq!(skew[0].add(&skew[1]), Rational::one());
    }

    #[test]
    fn numbers_are_written_like_json_stringify() {
        assert_eq!(json_number(2.0), Value::from(2));
        assert_eq!(json_number(0.25).to_string(), "0.25");
        assert_eq!(js_number_string(0.1), "0.1");
        assert_eq!(js_number_string(1e-7), "1e-7");
    }
}
