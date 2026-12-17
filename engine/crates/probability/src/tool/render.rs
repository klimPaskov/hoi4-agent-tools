//! SVG, PNG and HTML visualizations. Owner: agent B. API contract:
//!
//! ```text
//! pub struct RenderBundle { pub writes: Vec<ArtifactWrite>, pub visual_count: usize }
//! pub fn render_probability_result(result: &Value, visuals: &[String], include_html: bool, provenance: &Value) -> ToolResult<RenderBundle>
//! ```
//!
//! Ported from `src/hoi4_agent_tools/probability/render.ts`. The result is the JSON of the
//! TypeScript `ProbabilityAnalysisResult`. The SVG and HTML text is built to be character-identical
//! to the TypeScript output for the same input, so every number goes through the JavaScript number
//! formatting helpers below ([`js_number`], [`to_fixed`], [`to_precision`]) and every sort keeps the
//! TypeScript comparator and stability.
//!
//! The PNG is the SVG rasterized by resvg at the SVG's own width and height (the SVG's background
//! rect provides the background, as it did for sharp). The bytes cannot equal sharp's, the
//! dimensions do. Text needs fonts from the machine: without an Arial-like font the PNG still has
//! every shape but no text.

use std::cmp::Ordering;
use std::sync::{Arc, OnceLock};

use hoi4_artifacts::store::ArtifactWrite;
use hoi4_core::canonical::{canonical_json, compare_code_units};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::fontdb::Database;
use resvg::usvg::{self, FontdbResolver, Resolvers};
use serde_json::Value;

use super::store::write;
use super::{ToolError, ToolResult};

/// The writes of a render and how many visuals were asked for (`visualCount` is the length of the
/// request list, duplicates included, as in the TypeScript).
#[derive(Clone, Debug)]
pub struct RenderBundle {
    pub writes: Vec<ArtifactWrite>,
    pub visual_count: usize,
}

// ---------------------------------------------------------------------------------------------
// JavaScript number and string semantics.
// ---------------------------------------------------------------------------------------------

/// `String(number)`: the shortest round-trip digits laid out by the ECMAScript rules.
pub fn js_number(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let negative = value < 0.0;
    let (digits, exponent) = scientific_parts(&format!("{:e}", value.abs()));
    let k = digits.len() as i32;
    // The decimal point sits `n` digits from the left of the digit string (the spec's n).
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let sign = if n - 1 >= 0 { '+' } else { '-' };
        let exponent_text = (n - 1).abs();
        if k == 1 { format!("{digits}e{sign}{exponent_text}") } else { format!("{}.{}e{sign}{exponent_text}", &digits[..1], &digits[1..]) }
    };
    if negative { format!("-{body}") } else { body }
}

/// Splits Rust's `1.2345e-7` into the digit string `12345` and the exponent `-7`.
fn scientific_parts(text: &str) -> (String, i32) {
    let (mantissa, exponent) = text.split_once('e').unwrap_or((text, "0"));
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    (digits, exponent.parse().unwrap_or(0))
}

/// Adds one to a digit string. Returns true when the carry left the first digit (the string is then
/// `1000...` of the same length).
fn increment_digits(digits: &mut [u8]) -> bool {
    for index in (0..digits.len()).rev() {
        if digits[index] == b'9' {
            digits[index] = b'0';
        } else {
            digits[index] += 1;
            return false;
        }
    }
    if let Some(first) = digits.first_mut() {
        *first = b'1';
    }
    true
}

/// `Number.prototype.toFixed`: exact decimal expansion, and on an exact tie the larger magnitude.
pub fn to_fixed(value: f64, fraction_digits: usize) -> String {
    if !value.is_finite() || value.abs() >= 1e21 {
        return js_number(value);
    }
    let negative = value < 0.0;
    let magnitude = value.abs();
    let wide = format!("{:.*}", fraction_digits + 30, magnitude);
    let (int_part, frac_part) = wide.split_once('.').unwrap_or((wide.as_str(), ""));
    let (kept, rest) = frac_part.split_at(fraction_digits.min(frac_part.len()));
    let tie = rest.starts_with('5') && rest[1..].bytes().all(|byte| byte == b'0');
    let body = if tie {
        let mut digits: Vec<u8> = int_part.bytes().chain(kept.bytes()).collect();
        if increment_digits(&mut digits) {
            digits.push(b'0');
        }
        let text = String::from_utf8(digits).unwrap_or_default();
        let split = text.len() - fraction_digits;
        if fraction_digits == 0 { text } else { format!("{}.{}", &text[..split], &text[split..]) }
    } else {
        format!("{:.*}", fraction_digits, magnitude)
    };
    if negative { format!("-{body}") } else { body }
}

/// `Number.prototype.toPrecision` for precisions 1 to 100.
pub fn to_precision(value: f64, precision: usize) -> String {
    if !value.is_finite() {
        return js_number(value);
    }
    if value == 0.0 {
        return if precision > 1 { format!("0.{}", "0".repeat(precision - 1)) } else { "0".to_string() };
    }
    let negative = value < 0.0;
    let magnitude = value.abs();
    let (wide_digits, wide_exponent) = scientific_parts(&format!("{:.*e}", precision - 1 + 30, magnitude));
    let tail = &wide_digits[precision..];
    let tie = tail.starts_with('5') && tail[1..].bytes().all(|byte| byte == b'0');
    let (digits, exponent) = if tie {
        let mut digits: Vec<u8> = wide_digits.as_bytes()[..precision].to_vec();
        let carried = increment_digits(&mut digits);
        (String::from_utf8(digits).unwrap_or_default(), if carried { wide_exponent + 1 } else { wide_exponent })
    } else {
        scientific_parts(&format!("{:.*e}", precision - 1, magnitude))
    };
    let p = precision as i32;
    let body = if exponent < -6 || exponent >= p {
        let sign = if exponent >= 0 { '+' } else { '-' };
        let mantissa = if precision != 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits.clone() };
        format!("{mantissa}e{sign}{}", exponent.abs())
    } else if exponent == p - 1 {
        digits
    } else if exponent >= 0 {
        let split = (exponent + 1) as usize;
        format!("{}.{}", &digits[..split], &digits[split..])
    } else {
        format!("0.{}{digits}", "0".repeat((-(exponent + 1)) as usize))
    };
    if negative { format!("-{body}") } else { body }
}

/// `Math.round`: ties go toward positive infinity.
fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// `Math.min` of two numbers (NaN wins).
fn js_min(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() { f64::NAN } else { left.min(right) }
}

/// `Math.max` of two numbers (NaN wins).
fn js_max(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() { f64::NAN } else { left.max(right) }
}

/// `String.prototype.slice(0, limit)` in UTF-16 code units. A cut inside a surrogate pair leaves a
/// lone surrogate in JavaScript, which `Buffer.from(svg, 'utf8')` and the artifact write turn into
/// U+FFFD, so the replacement character is what this returns.
fn slice_utf16(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let units = ch.len_utf16();
        if used + units > limit {
            if units == 2 && used < limit {
                out.push('\u{FFFD}');
            }
            break;
        }
        out.push(ch);
        used += units;
    }
    out
}

/// `String(value)` of a JSON value, `undefined` for an absent one.
fn js_str(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => js_number(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(elements)) => {
            elements.iter().map(|element| if element.is_null() { String::new() } else { js_str(Some(element)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// The JavaScript `ToNumber` of a JSON value, NaN for an absent one.
fn to_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() { 0.0 } else { trimmed.parse::<f64>().unwrap_or(f64::NAN) }
        }
        Some(_) => f64::NAN,
    }
}

/// The member `key` of an object, `None` when it is absent (JavaScript `undefined`).
fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|map| map.get(key))
}

/// The same for an optional parent (`parent?.key`).
fn field_of<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value.and_then(|inner| field(inner, key))
}

/// The left side of `??`: `None` when the value is `undefined` or `null`.
fn nullish(value: Option<&Value>) -> Option<&Value> {
    value.filter(|inner| !inner.is_null())
}

/// `value ?? fallback` read as a number.
fn number_or(value: Option<&Value>, fallback: f64) -> f64 {
    match nullish(value) {
        Some(inner) => to_number(Some(inner)),
        None => fallback,
    }
}

fn items(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// A stable merge sort that never panics on an inconsistent comparator, like `Array.prototype.sort`.
fn stable_sort_by<T: Copy, F: FnMut(&T, &T) -> Ordering>(values: Vec<T>, compare: &mut F) -> Vec<T> {
    if values.len() <= 1 {
        return values;
    }
    let middle = values.len() / 2;
    let right_half = values[middle..].to_vec();
    let mut left_half = values;
    left_half.truncate(middle);
    let left = stable_sort_by(left_half, &mut *compare);
    let right = stable_sort_by(right_half, &mut *compare);
    let mut merged = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if compare(&right[j], &left[i]) == Ordering::Less {
            merged.push(right[j]);
            j += 1;
        } else {
            merged.push(left[i]);
            i += 1;
        }
    }
    merged.extend_from_slice(&left[i..]);
    merged.extend_from_slice(&right[j..]);
    merged
}

/// The order of a comparator result as `Array.prototype.sort` reads it (NaN counts as zero).
fn order_of(difference: f64) -> Ordering {
    if difference < 0.0 {
        Ordering::Less
    } else if difference > 0.0 {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

// ---------------------------------------------------------------------------------------------
// The SVG visuals.
// ---------------------------------------------------------------------------------------------

fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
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

fn value_for(candidate: &Value) -> f64 {
    if let Some(probability) = nullish(field(candidate, "conditionalProbability")) {
        return to_number(Some(probability));
    }
    if let Some(interval) = field(candidate, "conditionalProbabilityInterval") {
        return to_number(field(interval, "high"));
    }
    if let Some(chance) = field(candidate, "cumulativeChance") {
        return to_number(Some(chance));
    }
    if let Some(interval) = field(candidate, "cumulativeChanceInterval") {
        return to_number(field(interval, "high"));
    }
    if let Some(days) = field(candidate, "effectiveMtthDays") {
        return to_number(Some(days));
    }
    if let Some(raw) = field(candidate, "rawValue").filter(|raw| raw.is_object() || raw.is_array()) {
        return to_number(field(raw, "value"));
    }
    number_or(field_of(nullish(field(candidate, "rawInterval")), "max"), 0.0)
}

fn frame(title: &str, subtitle: &str, width: f64, height: f64, content: &str) -> String {
    let width = js_number(width);
    let height = js_number(height);
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" role=\"img\" aria-label=\"{title_attr}\"><rect width=\"100%\" height=\"100%\" fill=\"#0d1721\"/><text x=\"28\" y=\"38\" fill=\"#f1f5f8\" font-family=\"Arial,sans-serif\" font-size=\"22\" font-weight=\"700\">{title_text}</text><text x=\"28\" y=\"61\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"12\">{subtitle}</text>{content}</svg>",
        title_attr = escape_xml(title),
        title_text = escape_xml(title),
        subtitle = escape_xml(subtitle),
    )
}

fn ranking(result: &Value) -> String {
    let scenario = items(field(result, "scenarios")).first();
    let candidates: Vec<&Value> = items(field_of(scenario, "candidates")).iter().collect();
    let all_rows = stable_sort_by(candidates, &mut |left: &&Value, right: &&Value| {
        let difference = value_for(right) - value_for(left);
        if difference != 0.0 && !difference.is_nan() {
            order_of(difference)
        } else {
            compare_code_units(&js_str(field(left, "id")), &js_str(field(right, "id")))
        }
    });
    let rows = &all_rows[..all_rows.len().min(100)];
    let maximum = rows.iter().fold(1e-12, |acc, candidate| js_max(acc, value_for(candidate)));
    let width = 1100.0;
    let row_height = 28.0;
    let height = js_max(150.0, 95.0 + rows.len() as f64 * row_height);
    let mut content = String::new();
    for (index, candidate) in rows.iter().enumerate() {
        let value = value_for(candidate);
        let bar = (value / maximum) * 610.0;
        let y = 86.0 + index as f64 * row_height;
        let label =
            if nullish(field(candidate, "conditionalProbability")).is_none() { to_precision(value, 6) } else { format!("{}%", to_fixed(value * 100.0, 3)) };
        content.push_str(&format!(
            "<text x=\"28\" y=\"{}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"12\">{}</text><rect x=\"360\" y=\"{}\" width=\"{}\" height=\"19\" rx=\"3\" fill=\"#4ca7d8\"/><text x=\"{}\" y=\"{}\" fill=\"#f1f5f8\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text>",
            js_number(y + 16.0),
            escape_xml(&js_str(field(candidate, "id"))),
            js_number(y),
            to_fixed(bar, 3),
            js_number(js_min(1040.0, 370.0 + bar)),
            js_number(y + 15.0),
            escape_xml(&label),
        ));
    }
    let scenario_id = nullish(field_of(scenario, "id")).map(|id| js_str(Some(id))).unwrap_or_else(|| "no scenario".to_string());
    frame(
        &format!("Ranking \u{2014} {scenario_id}"),
        &format!(
            "{} \u{b7} {} \u{b7} showing {} of {}",
            js_str(field_of(field(result, "adapter"), "id")),
            js_str(field(result, "analysisId")),
            rows.len(),
            all_rows.len()
        ),
        width,
        height,
        &content,
    )
}

fn matrix(result: &Value) -> String {
    let all_scenarios = items(field(result, "scenarios"));
    let mut candidate_ids: Vec<String> = Vec::new();
    for scenario in all_scenarios {
        for candidate in items(field(scenario, "candidates")) {
            let id = js_str(field(candidate, "id"));
            if !candidate_ids.contains(&id) {
                candidate_ids.push(id);
            }
        }
    }
    candidate_ids.truncate(100);
    let scenarios = &all_scenarios[..all_scenarios.len().min(250)];
    let cell_width = js_max(18.0, js_min(80.0, 800.0 / js_max(1.0, candidate_ids.len() as f64)));
    let cell_height = 25.0;
    let width = js_max(700.0, 260.0 + candidate_ids.len() as f64 * cell_width);
    let height = js_max(180.0, 115.0 + scenarios.len() as f64 * cell_height);
    let uses_probability = scenarios
        .iter()
        .any(|scenario| items(field(scenario, "candidates")).iter().any(|candidate| nullish(field(candidate, "conditionalProbability")).is_some()));
    let maximum_raw_value = scenarios.iter().flat_map(|scenario| items(field(scenario, "candidates")).iter().map(value_for)).fold(1e-12, js_max);
    let mut cells = String::new();
    for (row, scenario) in scenarios.iter().enumerate() {
        for (column, candidate_id) in candidate_ids.iter().enumerate() {
            let candidate = items(field(scenario, "candidates")).iter().find(|candidate| js_str(field(candidate, "id")) == *candidate_id);
            let value = candidate.map(value_for).unwrap_or(0.0);
            let raw = if uses_probability { number_or(field_of(candidate, "conditionalProbability"), 0.0) } else { value / maximum_raw_value };
            let normalized = js_max(0.0, js_min(1.0, raw));
            let blue = js_round(70.0 + normalized * 160.0);
            cells.push_str(&format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"rgb(30,{},{})\"><title>{}</title></rect>",
                js_number(250.0 + column as f64 * cell_width),
                js_number(90.0 + row as f64 * cell_height),
                js_number(js_max(1.0, cell_width - 1.0)),
                js_number(cell_height - 1.0),
                js_number(js_round(75.0 + normalized * 90.0)),
                js_number(blue),
                escape_xml(&format!("{} / {}: {}", js_str(field(scenario, "id")), candidate_id, js_number(value))),
            ));
        }
    }
    let mut labels = String::new();
    for (row, scenario) in scenarios.iter().enumerate() {
        labels.push_str(&format!(
            "<text x=\"242\" y=\"{}\" text-anchor=\"end\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text>",
            js_number(107.0 + row as f64 * cell_height),
            escape_xml(&js_str(field(scenario, "id"))),
        ));
    }
    let mut columns = String::new();
    for (column, id) in candidate_ids.iter().enumerate() {
        columns.push_str(&format!(
            "<text transform=\"translate({},82) rotate(-45)\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"9\">{}</text>",
            js_number(263.0 + column as f64 * cell_width),
            escape_xml(id),
        ));
    }
    frame(
        "Scenario matrix",
        &format!("{} scenarios \u{b7} {} candidates", scenarios.len(), candidate_ids.len()),
        width,
        height,
        &format!("{cells}{labels}{columns}"),
    )
}

fn waterfall(result: &Value) -> String {
    let first_scenario = items(field(result, "scenarios")).first();
    let candidate = items(field_of(first_scenario, "candidates")).first();
    let trace = items(field_of(candidate, "trace"));
    let width = 1200.0;
    let height = js_max(180.0, 110.0 + trace.len() as f64 * 34.0);
    let mut rows = String::new();
    for (index, step) in trace.iter().enumerate() {
        let y = 91.0 + index as f64 * 34.0;
        let after = nullish(field_of(nullish(field(step, "after")), "decimal"))
            .map(|decimal| js_str(Some(decimal)))
            .unwrap_or_else(|| "bounded/unresolved".to_string());
        let color = match field(step, "applied").and_then(Value::as_str) {
            Some("true") => "#56c596",
            Some("false") => "#667788",
            _ => "#f2b84b",
        };
        rows.push_str(&format!(
            "<circle cx=\"45\" cy=\"{y_text}\" r=\"7\" fill=\"{color}\"/><line x1=\"52\" y1=\"{y_text}\" x2=\"82\" y2=\"{y_text}\" stroke=\"#526778\"/><text x=\"92\" y=\"{y4}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"12\">{operation}</text><text x=\"860\" y=\"{y4}\" fill=\"#9fd6f2\" font-family=\"Arial,sans-serif\" font-size=\"12\">{after}</text>",
            y_text = js_number(y),
            y4 = js_number(y + 4.0),
            operation = escape_xml(&format!("{}: {}", js_str(field(step, "operation")), js_str(field(step, "expression")))),
            after = escape_xml(&after),
        ));
    }
    let candidate_id = nullish(field_of(candidate, "id")).map(|id| js_str(Some(id))).unwrap_or_else(|| "no candidate".to_string());
    let subtitle = nullish(field_of(first_scenario, "id")).map(|id| js_str(Some(id))).unwrap_or_default();
    frame(&format!("Modifier trace \u{2014} {candidate_id}"), &subtitle, width, height, &rows)
}

fn timing(result: &Value) -> String {
    let mut rows: Vec<(&Value, &Value)> = Vec::new();
    for scenario in items(field(result, "scenarios")) {
        for candidate in items(field(scenario, "candidates")) {
            if field(candidate, "effectiveMtthDays").is_some() {
                rows.push((scenario, candidate));
            }
        }
    }
    rows.truncate(12);
    let left = 90.0;
    let top = 95.0;
    let graph_width = 820.0;
    let graph_height = 500.0;
    let horizon = rows.iter().fold(1.0, |acc, (scenario, candidate)| {
        let horizon_days = number_or(field(scenario, "horizonDays"), 0.0);
        let p95 = number_or(field_of(nullish(field(candidate, "timingQuantilesDays")), "p95"), 0.0);
        let mtth = number_or(field(candidate, "effectiveMtthDays"), 1.0) * 4.0;
        js_max(acc, js_max(js_max(horizon_days, p95), mtth))
    });
    let colors = ["#7d69d8", "#4ca7d8", "#56c596", "#e2856e", "#d0a851", "#d879aa"];
    // `Number.MIN_VALUE` is the smallest positive subnormal.
    let min_value = f64::from_bits(1);
    let hazard_at = |row: &(&Value, &Value), day: f64, maximum_bound: bool| -> f64 {
        let intervals = items(field(row.0, "timingIntervals"));
        if intervals.is_empty() {
            return day / js_max(min_value, number_or(field(row.1, "effectiveMtthDays"), horizon));
        }
        let key = if maximum_bound { "maximumHazardContribution" } else { "minimumHazardContribution" };
        let mut sum = 0.0;
        for interval in intervals {
            let start = to_number(field(interval, "startDay"));
            let end = to_number(field(interval, "endDay"));
            let elapsed = js_max(0.0, js_min(day, end) - start);
            let duration = end - start;
            if elapsed <= 0.0 || duration <= 0.0 {
                continue;
            }
            sum += to_number(field(interval, key)) * (elapsed / duration);
        }
        sum
    };
    let mut curves = String::new();
    for (index, row) in rows.iter().enumerate() {
        let color = colors[index % colors.len()];
        let path = |maximum_bound: bool| -> String {
            (0..=100)
                .map(|point| {
                    let day = (horizon * f64::from(point)) / 100.0;
                    let survival = 2f64.powf(-hazard_at(row, day, maximum_bound));
                    let x = left + (day / horizon) * graph_width;
                    let y = top + (1.0 - survival) * graph_height;
                    format!("{} {} {}", if point == 0 { 'M' } else { 'L' }, to_fixed(x, 2), to_fixed(y, 2))
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let label = format!("{} / {}", js_str(field(row.0, "id")), js_str(field(row.1, "id")));
        curves.push_str(&format!(
            "<path d=\"{}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2\"><title>{}</title></path><path d=\"{}\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2\" stroke-dasharray=\"5 4\"><title>{}</title></path><rect x=\"940\" y=\"{}\" width=\"16\" height=\"4\" fill=\"{color}\"/><text x=\"966\" y=\"{}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"10\">{}</text>",
            path(false),
            escape_xml(&format!("{label} upper survival")),
            path(true),
            escape_xml(&format!("{label} lower survival")),
            js_number(100.0 + index as f64 * 35.0),
            js_number(106.0 + index as f64 * 35.0),
            escape_xml(&label),
        ));
    }
    let axes = format!(
        "<rect x=\"{x0}\" y=\"{y0}\" width=\"{gw}\" height=\"{gh}\" fill=\"#111f2a\" stroke=\"#526778\"/><text x=\"{x0}\" y=\"{bottom}\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"11\">0 days</text><text x=\"{right}\" y=\"{bottom}\" text-anchor=\"end\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"11\">{horizon_text}</text><text x=\"{label_x}\" y=\"{top_label}\" text-anchor=\"end\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"11\">100% survival</text><text x=\"{label_x}\" y=\"{graph_bottom}\" text-anchor=\"end\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"11\">0%</text>",
        x0 = js_number(left),
        y0 = js_number(top),
        gw = js_number(graph_width),
        gh = js_number(graph_height),
        bottom = js_number(top + graph_height + 28.0),
        right = js_number(left + graph_width),
        horizon_text = escape_xml(&format!("{} days", to_fixed(horizon, 1))),
        label_x = js_number(left - 14.0),
        top_label = js_number(top + 4.0),
        graph_bottom = js_number(top + graph_height),
    );
    frame(
        "MTTH survival curves",
        &format!("{} \u{b7} solid upper survival, dashed lower survival", js_str(field_of(field(result, "adapter"), "gameVersion"))),
        1200.0,
        680.0,
        &format!("{axes}{curves}"),
    )
}

fn sensitivity(result: &Value) -> String {
    let points = items(field_of(nullish(field(result, "sweep")), "points"));
    let left = 80.0;
    let top = 90.0;
    let graph_width = 940.0;
    let graph_height = 470.0;
    let min = points.iter().fold(0.0, |acc, point| js_min(acc, to_number(field(point, "value"))));
    let max = points.iter().fold(1.0, |acc, point| js_max(acc, to_number(field(point, "value"))));
    let mut candidate_ids: Vec<String> = Vec::new();
    for point in points {
        for candidate in items(field(point, "candidates")) {
            let id = js_str(field(candidate, "id"));
            if !candidate_ids.contains(&id) {
                candidate_ids.push(id);
            }
        }
    }
    candidate_ids.truncate(12);
    let mut minimum_y = 0.0;
    let mut maximum_y = 1e-12;
    for point in points {
        for candidate in items(field(point, "candidates")) {
            let value = nullish(field(candidate, "conditionalProbability")).or_else(|| field(candidate, "rawValue"));
            if let Some(value) = value {
                let number = to_number(Some(value));
                minimum_y = js_min(minimum_y, number);
                maximum_y = js_max(maximum_y, number);
            }
        }
    }
    let y_span = js_max(1e-12, maximum_y - minimum_y);
    let colors = ["#4ca7d8", "#e2856e", "#71c78a", "#d0a851", "#9d82da", "#63c5ba", "#d879aa", "#92a8c8"];
    let mut lines = String::new();
    for (color_index, id) in candidate_ids.iter().enumerate() {
        let candidate_points: Vec<(f64, f64)> = points
            .iter()
            .map(|item| {
                let found = items(field(item, "candidates")).iter().find(|candidate| js_str(field(candidate, "id")) == *id);
                let y = match nullish(field_of(found, "conditionalProbability")) {
                    Some(probability) => to_number(Some(probability)),
                    None => number_or(field_of(found, "rawValue"), 0.0),
                };
                (to_number(field(item, "value")), y)
            })
            .collect();
        let sorted = stable_sort_by(candidate_points, &mut |a: &(f64, f64), b: &(f64, f64)| order_of(a.0 - b.0));
        let path = sorted
            .iter()
            .enumerate()
            .map(|(index, (x, y))| {
                format!(
                    "{} {} {}",
                    if index == 0 { 'M' } else { 'L' },
                    to_fixed(left + ((x - min) / js_max(1e-12, max - min)) * graph_width, 2),
                    to_fixed(top + graph_height - ((y - minimum_y) / y_span) * graph_height, 2),
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        lines.push_str(&format!(
            "<path d=\"{path}\" fill=\"none\" stroke=\"{}\" stroke-width=\"2\"><title>{}</title></path>",
            colors[color_index % colors.len()],
            escape_xml(id),
        ));
    }
    frame(
        "Sensitivity sweep",
        &format!("{} evaluated points \u{b7} y {}\u{2013}{}", points.len(), to_precision(minimum_y, 4), to_precision(maximum_y, 4)),
        1100.0,
        620.0,
        &format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#111f2a\" stroke=\"#526778\"/>{lines}",
            js_number(left),
            js_number(top),
            js_number(graph_width),
            js_number(graph_height),
        ),
    )
}

fn threshold_map(result: &Value) -> String {
    let reversals = items(field_of(nullish(field(result, "sweep")), "rankReversals"));
    let observations: Vec<&Value> = items(field(result, "diagnostics"))
        .iter()
        .filter(|diagnostic| {
            let code = js_str(field(diagnostic, "code"));
            ["THRESHOLD", "ACCEPTANCE_BAND", "DOMINANT", "STARVED", "UNREACHABLE", "UNEXPECTEDLY_COMMON"].iter().any(|needle| code.contains(needle))
        })
        .collect();
    let mut rows: Vec<(String, String, &str)> = Vec::new();
    for reversal in reversals {
        let between = field(reversal, "between").and_then(Value::as_array);
        let at = |index: usize| js_str(between.and_then(|pair| pair.get(index)));
        rows.push((
            format!("{} / {}", js_str(field(reversal, "scenarioId")), js_str(field(reversal, "path"))),
            format!("{} -> {} between {} and {}", js_str(field(reversal, "beforeLeader")), js_str(field(reversal, "afterLeader")), at(0), at(1)),
            "#d0a851",
        ));
    }
    for diagnostic in &observations {
        let severity = field(diagnostic, "severity").and_then(Value::as_str);
        rows.push((
            js_str(field(diagnostic, "code")),
            js_str(field(diagnostic, "message")),
            if matches!(severity, Some("error") | Some("blocker")) { "#e2856e" } else { "#f2b84b" },
        ));
    }
    rows.truncate(500);
    let width = 1300.0;
    let height = js_max(180.0, 110.0 + rows.len() as f64 * 34.0);
    let mut content = String::new();
    for (index, (label, detail, color)) in rows.iter().enumerate() {
        content.push_str(&format!(
            "<rect x=\"28\" y=\"{}\" width=\"8\" height=\"22\" fill=\"{color}\"/><text x=\"48\" y=\"{y98}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text><text x=\"430\" y=\"{y98}\" fill=\"#9fb3c8\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text>",
            js_number(82.0 + index as f64 * 34.0),
            escape_xml(label),
            escape_xml(&slice_utf16(detail, 135)),
            y98 = js_number(98.0 + index as f64 * 34.0),
        ));
    }
    frame("Threshold map", &format!("{} rank reversals and {} threshold observations", reversals.len(), observations.len()), width, height, &content)
}

fn sequence(result: &Value) -> String {
    let summary = nullish(field(result, "sequence"));
    let rows = items(field_of(summary, "candidates"));
    let maximum = rows.iter().fold(1e-12, |acc, row| js_max(acc, to_number(field(row, "expectedSelections"))));
    let width = 1100.0;
    let height = js_max(180.0, 120.0 + rows.len() as f64 * 36.0);
    let mut content = String::new();
    for (index, candidate) in rows.iter().enumerate() {
        let y = 95.0 + index as f64 * 36.0;
        let expected = to_number(field(candidate, "expectedSelections"));
        let bar = (expected / maximum) * 600.0;
        let text = format!("{} selections \u{b7} {}% ever", to_fixed(expected, 4), to_fixed(to_number(field(candidate, "everSelectedProbability")) * 100.0, 2));
        content.push_str(&format!(
            "<text x=\"28\" y=\"{}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"12\">{}</text><rect x=\"350\" y=\"{}\" width=\"{}\" height=\"20\" fill=\"#56c596\"/><text x=\"{}\" y=\"{}\" fill=\"#f1f5f8\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text>",
            js_number(y + 15.0),
            escape_xml(&js_str(field(candidate, "id"))),
            js_number(y),
            to_fixed(bar, 3),
            js_number(js_min(1010.0, 362.0 + bar)),
            js_number(y + 15.0),
            escape_xml(&text),
        ));
    }
    let subtitle = match summary {
        None => "no sequence".to_string(),
        Some(summary) => format!("{} \u{b7} {} steps", js_str(field(summary, "method")), js_str(field(summary, "steps"))),
    };
    frame("Declared pool sequence", &subtitle, width, height, &content)
}

fn comparison(result: &Value) -> String {
    let rows = items(field_of(nullish(field(result, "comparison")), "scenarioChanges"));
    let width = 1200.0;
    let height = js_max(180.0, 110.0 + rows.len() as f64 * 31.0);
    let mut content = String::new();
    for (index, change) in rows.iter().take(250).enumerate() {
        let y = 91.0 + index as f64 * 31.0;
        let delta = match nullish(field(change, "probabilityDelta")) {
            Some(probability) => to_number(Some(probability)),
            None => number_or(field(change, "rawDelta"), 0.0),
        };
        let x = 700.0;
        let bar = js_min(350.0, delta.abs() * 350.0);
        let end = x + if delta >= 0.0 { bar } else { -bar };
        content.push_str(&format!(
            "<text x=\"28\" y=\"{y13}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text><line x1=\"{}\" y1=\"{y10}\" x2=\"{}\" y2=\"{y10}\" stroke=\"{}\" stroke-width=\"12\"/><text x=\"1070\" y=\"{y13}\" fill=\"#f1f5f8\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text>",
            escape_xml(&format!("{} / {}", js_str(field(change, "scenarioId")), js_str(field(change, "candidateId")))),
            js_number(x),
            js_number(end),
            if delta >= 0.0 { "#56c596" } else { "#e2856e" },
            escape_xml(&to_precision(delta, 5)),
            y13 = js_number(y + 13.0),
            y10 = js_number(y + 10.0),
        ));
    }
    frame("Before/after comparison", &format!("{} attributed candidate changes", rows.len()), width, height, &content)
}

fn unresolved(result: &Value) -> String {
    let all = items(field(result, "unresolved"));
    let rows = &all[..all.len().min(250)];
    let width = 1200.0;
    let height = js_max(180.0, 105.0 + rows.len() as f64 * 34.0);
    let mut content = String::new();
    for (index, item) in rows.iter().enumerate() {
        let y = js_number(95.0 + index as f64 * 34.0);
        content.push_str(&format!(
            "<text x=\"28\" y=\"{y}\" fill=\"#f2b84b\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text><text x=\"280\" y=\"{y}\" fill=\"#dce7ef\" font-family=\"Arial,sans-serif\" font-size=\"11\">{}</text>",
            escape_xml(&js_str(field(item, "code"))),
            escape_xml(&slice_utf16(&js_str(field(item, "message")), 130)),
        ));
    }
    frame("Unresolved analysis", &format!("{} explicit uncertainties", all.len()), width, height, &content)
}

fn svg_for(result: &Value, visual: &str) -> String {
    match visual {
        "ranking" => ranking(result),
        "matrix" => matrix(result),
        "waterfall" => waterfall(result),
        "timing" => timing(result),
        "sensitivity" => sensitivity(result),
        "threshold" => threshold_map(result),
        "sequence" => sequence(result),
        "comparison" => comparison(result),
        _ => unresolved(result),
    }
}

// ---------------------------------------------------------------------------------------------
// The raster.
// ---------------------------------------------------------------------------------------------

/// The machine's fonts, loaded once: loading them is the slow part of a raster.
fn system_fonts() -> Arc<Database> {
    static FONTS: OnceLock<Arc<Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut database = Database::new();
            database.load_system_fonts();
            Arc::new(database)
        })
        .clone()
}

fn render_error(message: String) -> ToolError {
    ToolError::new("PROBABILITY_RENDER_FAILED", message)
}

/// Rasterizes the SVG at its own size on a transparent canvas, so the SVG's background rect is the
/// background (`sharp` did the same). Fixed deflate settings and no timestamp chunk keep the bytes
/// the same for the same input.
fn rasterize(svg: &str) -> ToolResult<Vec<u8>> {
    let fonts = system_fonts();
    let font_resolver = FontdbResolver::new(move || fonts);
    let options = usvg::Options::default();
    let resolvers = Resolvers { font: &font_resolver, ..Resolvers::default() };
    let tree = usvg::Tree::from_data(svg.as_bytes(), &options, &resolvers)
        .map_err(|error| render_error(format!("the visualization SVG could not be read: {error}")))?;
    let size = tree.size().to_int_size();
    let (width, height) = (size.width(), size.height());
    let mut pixmap = Pixmap::new(width, height).ok_or_else(|| render_error(format!("a {width}x{height} raster cannot be allocated")))?;
    resvg::render(&tree, Transform::default(), &mut pixmap.as_mut());
    let rgba = pixmap.take_demultiplied();
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        let mut writer = encoder.write_header().map_err(|error| render_error(format!("the PNG header could not be written: {error}")))?;
        writer.write_image_data(&rgba).map_err(|error| render_error(format!("the PNG could not be written: {error}")))?;
        writer.finish().map_err(|error| render_error(format!("the PNG could not be finished: {error}")))?;
    }
    Ok(out)
}

/// `renderProbabilityResult`: for each distinct visual an `.svg`, a `.png` and, with
/// `include_html`, an `.html` write, in that order.
pub fn render_probability_result(result: &Value, visuals: &[String], include_html: bool, provenance: &Value) -> ToolResult<RenderBundle> {
    let mut writes = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for visual in visuals {
        if seen.contains(&visual.as_str()) {
            continue;
        }
        seen.push(visual);
        let svg = svg_for(result, visual);
        let prefix = format!("probability-{}-{visual}", js_str(field(result, "analysisId")));
        let png = rasterize(&svg)?;
        writes.push(write(
            &format!("{prefix}.svg"),
            "image/svg+xml",
            svg.clone().into_bytes(),
            provenance.clone(),
            Some(&format!("AI and MTTH {visual} visualization")),
        ));
        writes.push(write(&format!("{prefix}.png"), "image/png", png, provenance.clone(), Some(&format!("AI and MTTH {visual} raster visualization"))));
        if include_html {
            let json = canonical_json(result);
            let html = format!(
                "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{}</title><style>html,body{{margin:0;background:#0d1721;color:#f1f5f8;font-family:system-ui,sans-serif}}main{{padding:16px}}pre{{white-space:pre-wrap;overflow-wrap:anywhere}}</style></head><body><main>{svg}<details><summary>Authoritative JSON</summary><pre>{}</pre></details></main></body></html>",
                escape_xml(visual),
                escape_xml(&json),
            );
            writes.push(write(
                &format!("{prefix}.html"),
                "text/html",
                html.into_bytes(),
                provenance.clone(),
                Some(&format!("AI and MTTH {visual} static report")),
            ));
        }
    }
    Ok(RenderBundle { writes, visual_count: visuals.len() })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ALL: [&str; 9] = ["ranking", "matrix", "waterfall", "timing", "sensitivity", "threshold", "sequence", "comparison", "unresolved"];

    fn rational(value: f64, decimal: &str) -> Value {
        json!({ "numerator": "1", "denominator": "1", "decimal": decimal, "value": value })
    }

    fn sample() -> Value {
        json!({
            "schemaVersion": "1.0",
            "analysisId": "an-1",
            "adapter": { "id": "event_option_ai_chance", "gameVersion": "Operation Postern 1.19.5.0 (c184)" },
            "scenarios": [
                {
                    "id": "base",
                    "horizonDays": 365,
                    "candidates": [
                        {
                            "id": "alpha", "conditionalProbability": 0.625, "effectiveMtthDays": 100,
                            "timingQuantilesDays": { "p10": 1, "p50": 2, "p90": 3, "p95": 400 },
                            "trace": [
                                { "operation": "base", "expression": "base = 10 & <x>", "applied": "true", "after": rational(10.0, "10") },
                                { "operation": "factor", "expression": "factor = 2", "applied": "false" },
                                { "operation": "add", "expression": "add = 1", "applied": "unresolved" }
                            ]
                        },
                        { "id": "beta", "conditionalProbability": 0.375, "effectiveMtthDays": 250 },
                        { "id": "gamma", "conditionalProbability": 0.0 }
                    ],
                    "timingIntervals": [
                        { "startDay": 0, "endDay": 100, "eligibility": "true", "minimumHazardContribution": 0.5, "maximumHazardContribution": 1.0 },
                        { "startDay": 100, "endDay": 365, "eligibility": "true", "minimumHazardContribution": 1.5, "maximumHazardContribution": 2.5 }
                    ]
                },
                { "id": "second", "candidates": [ { "id": "alpha", "rawValue": rational(7.5, "7.5") }, { "id": "delta", "rawInterval": { "min": 1, "max": 9 } } ] }
            ],
            "diagnostics": [
                { "code": "DOMINANT_CANDIDATE", "severity": "warning", "message": "alpha dominates" },
                { "code": "OTHER", "severity": "info", "message": "ignored" },
                { "code": "THRESHOLD_CLIFF", "severity": "error", "message": "x".repeat(200) }
            ],
            "unresolved": [ { "code": "UNKNOWN_TRIGGER", "message": "a trigger is unknown" } ],
            "sweep": {
                "points": [
                    { "scenarioId": "base", "path": "state.x", "value": 1, "candidates": [ { "id": "alpha", "conditionalProbability": 0.2 }, { "id": "beta", "rawValue": 3 } ] },
                    { "scenarioId": "base", "path": "state.x", "value": 3, "candidates": [ { "id": "alpha", "conditionalProbability": 0.7 }, { "id": "beta", "rawValue": 1 } ] }
                ],
                "rankReversals": [ { "scenarioId": "base", "path": "state.x", "between": [1, 3], "beforeLeader": "beta", "afterLeader": "alpha" } ]
            },
            "sequence": {
                "scenarioId": "base", "method": "exact_state_distribution", "steps": 4,
                "candidates": [
                    { "id": "alpha", "expectedSelections": 2.5, "everSelectedProbability": 0.9 },
                    { "id": "beta", "expectedSelections": 1.5, "everSelectedProbability": 0.4 }
                ]
            },
            "comparison": {
                "scenarioChanges": [
                    { "scenarioId": "base", "candidateId": "alpha", "probabilityDelta": 0.125 },
                    { "scenarioId": "base", "candidateId": "beta", "rawDelta": -0.5 }
                ]
            }
        })
    }

    fn attribute(svg: &str, name: &str) -> f64 {
        let marker = format!(" {name}=\"");
        let start = svg.find(&marker).expect("attribute") + marker.len();
        let end = svg[start..].find('"').expect("quote") + start;
        svg[start..end].parse().expect("number")
    }

    #[test]
    fn javascript_number_formatting_matches_the_specification() {
        assert_eq!(js_number(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(js_number(100.0), "100");
        assert_eq!(js_number(-0.0), "0");
        assert_eq!(js_number(1e21), "1e+21");
        assert_eq!(js_number(123456789012345680000.0), "123456789012345680000");
        assert_eq!(js_number(1e-7), "1e-7");
        assert_eq!(js_number(1.5e-7), "1.5e-7");
        assert_eq!(js_number(0.000001), "0.000001");
        assert_eq!(js_number(-2.5), "-2.5");
        assert_eq!(js_number(1234.5), "1234.5");
        assert_eq!(js_number(f64::NAN), "NaN");
        assert_eq!(js_number(f64::INFINITY), "Infinity");
    }

    #[test]
    fn to_fixed_matches_javascript() {
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(0.5, 0), "1");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(0.0625, 3), "0.063");
        assert_eq!(to_fixed(0.125, 2), "0.13");
        assert_eq!(to_fixed(0.99975, 3), "1.000");
        assert_eq!(to_fixed(-0.0, 3), "0.000");
        assert_eq!(to_fixed(-0.0001, 3), "-0.000");
        assert_eq!(to_fixed(1234.5678, 1), "1234.6");
        assert_eq!(to_fixed(1.5, 3), "1.500");
        assert_eq!(to_fixed(f64::NAN, 2), "NaN");
    }

    #[test]
    fn to_precision_matches_javascript() {
        assert_eq!(to_precision(123456.0, 6), "123456");
        assert_eq!(to_precision(0.000123456789, 6), "0.000123457");
        assert_eq!(to_precision(1e21, 6), "1.00000e+21");
        assert_eq!(to_precision(1234567.0, 4), "1.235e+6");
        assert_eq!(to_precision(0.0, 6), "0.00000");
        assert_eq!(to_precision(1.25, 2), "1.3");
        assert_eq!(to_precision(0.00000123, 3), "0.00000123");
        assert_eq!(to_precision(1.23e-7, 3), "1.23e-7");
        assert_eq!(to_precision(0.625, 5), "0.62500");
        assert_eq!(to_precision(-0.5, 5), "-0.50000");
        assert_eq!(to_precision(9.999996, 6), "10.0000");
        assert_eq!(to_precision(99.5, 2), "1.0e+2");
    }

    #[test]
    fn rounding_and_slicing_follow_javascript() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(0.49999999999999994), 0.0);
        assert_eq!(slice_utf16("abcdef", 3), "abc");
        assert_eq!(slice_utf16("ab\u{1F600}cd", 3), "ab\u{FFFD}");
        assert_eq!(slice_utf16("ab\u{1F600}cd", 4), "ab\u{1F600}");
        assert_eq!(escape_xml("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&apos;");
    }

    #[test]
    fn every_visual_builds_a_frame_and_a_matching_png() {
        let result = sample();
        let expectations: [(&str, &[&str]); 9] = [
            ("ranking", &["aria-label=\"Ranking \u{2014} base\"", "event_option_ai_chance \u{b7} an-1 \u{b7} showing 3 of 3", "62.500%", "width=\"610.000\""]),
            ("matrix", &["aria-label=\"Scenario matrix\"", "2 scenarios \u{b7} 4 candidates", "<title>base / alpha: 0.625</title>", "rotate(-45)"]),
            (
                "waterfall",
                &[
                    "Modifier trace \u{2014} alpha",
                    "base: base = 10 &amp; &lt;x&gt;",
                    "fill=\"#56c596\"",
                    "fill=\"#667788\"",
                    "fill=\"#f2b84b\"",
                    "bounded/unresolved",
                ],
            ),
            ("timing", &["MTTH survival curves", "100% survival", "1000.0 days", "base / alpha upper survival", "stroke-dasharray=\"5 4\""]),
            ("sensitivity", &["Sensitivity sweep", "2 evaluated points \u{b7} y 0.000\u{2013}3.000", "<title>beta</title>", "M 393.33"]),
            (
                "threshold",
                &[
                    "Threshold map",
                    "1 rank reversals and 2 threshold observations",
                    "beta -&gt; alpha between 1 and 3",
                    "DOMINANT_CANDIDATE",
                    "fill=\"#e2856e\"",
                ],
            ),
            ("sequence", &["Declared pool sequence", "exact_state_distribution \u{b7} 4 steps", "2.5000 selections \u{b7} 90.00% ever"]),
            ("comparison", &["Before/after comparison", "2 attributed candidate changes", "base / alpha", "0.12500", "-0.50000"]),
            ("unresolved", &["Unresolved analysis", "1 explicit uncertainties", "UNKNOWN_TRIGGER", "a trigger is unknown"]),
        ];
        for (visual, needles) in expectations {
            let svg = svg_for(&result, visual);
            assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\""), "{visual}: {svg}");
            assert!(svg.ends_with("</svg>"), "{visual}");
            for needle in needles {
                assert!(svg.contains(needle), "{visual} lacks {needle}: {svg}");
            }
            let width = attribute(&svg, "width");
            let height = attribute(&svg, "height");
            assert!(svg.contains(&format!("viewBox=\"0 0 {} {}\"", js_number(width), js_number(height))), "{visual}");
            let png = rasterize(&svg).expect("a PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{visual}");
            assert_eq!(&png[12..16], b"IHDR", "{visual}");
            assert_eq!(f64::from(u32::from_be_bytes(png[16..20].try_into().unwrap())), width.round(), "{visual} width");
            assert_eq!(f64::from(u32::from_be_bytes(png[20..24].try_into().unwrap())), height.round(), "{visual} height");
        }
    }

    #[test]
    fn ranking_sorts_by_value_then_id_and_empty_results_still_render() {
        let svg = ranking(&sample());
        let alpha = svg.find(">alpha<").unwrap();
        let beta = svg.find(">beta<").unwrap();
        let gamma = svg.find(">gamma<").unwrap();
        assert!(alpha < beta && beta < gamma);
        let empty =
            json!({ "analysisId": "an-2", "adapter": { "id": "direct_random", "gameVersion": "v" }, "scenarios": [], "diagnostics": [], "unresolved": [] });
        let heights = [("timing", "680"), ("sensitivity", "620"), ("ranking", "150")];
        for visual in ALL {
            let svg = svg_for(&empty, visual);
            let expected = heights.iter().find(|(name, _)| *name == visual).map(|(_, height)| *height).unwrap_or("180");
            assert!(svg.contains(&format!(" height=\"{expected}\" ")), "{visual}: {svg}");
            rasterize(&svg).expect("a PNG for an empty result");
        }
        assert!(ranking(&empty).contains("Ranking \u{2014} no scenario"));
        assert!(sequence(&empty).contains("no sequence"));
    }

    #[test]
    fn the_matrix_size_uses_the_javascript_float_text() {
        let candidates: Vec<Value> = (0..17).map(|index| json!({ "id": format!("c{index:02}"), "conditionalProbability": 0.5 })).collect();
        let result = json!({ "analysisId": "an-3", "adapter": { "id": "x", "gameVersion": "v" }, "scenarios": [ { "id": "s", "candidates": candidates } ] });
        let svg = matrix(&result);
        let width = js_number(260.0 + 17.0 * (800.0 / 17.0));
        assert!(svg.starts_with(&format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"180\"")), "{svg}");
        assert!(svg.contains(&format!("x=\"{}\"", js_number(250.0 + 800.0 / 17.0))));
        rasterize(&svg).expect("a PNG");
    }

    #[test]
    fn the_bundle_orders_the_writes_and_passes_provenance_through() {
        let provenance = json!({ "tool": "test" });
        let visuals: Vec<String> = ["ranking", "matrix", "ranking"].iter().map(|name| name.to_string()).collect();
        let bundle = render_probability_result(&sample(), &visuals, true, &provenance).expect("a bundle");
        assert_eq!(bundle.visual_count, 3);
        let names: Vec<&str> = bundle.writes.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "probability-an-1-ranking.svg",
                "probability-an-1-ranking.png",
                "probability-an-1-ranking.html",
                "probability-an-1-matrix.svg",
                "probability-an-1-matrix.png",
                "probability-an-1-matrix.html",
            ]
        );
        let mimes: Vec<&str> = bundle.writes.iter().take(3).map(|item| item.mime_type.as_str()).collect();
        assert_eq!(mimes, ["image/svg+xml", "image/png", "text/html"]);
        assert_eq!(bundle.writes[0].description.as_deref(), Some("AI and MTTH ranking visualization"));
        assert_eq!(bundle.writes[1].description.as_deref(), Some("AI and MTTH ranking raster visualization"));
        assert_eq!(bundle.writes[2].description.as_deref(), Some("AI and MTTH ranking static report"));
        assert!(bundle.writes.iter().all(|item| item.provenance == provenance));
        let html = String::from_utf8(bundle.writes[2].content.clone()).unwrap();
        assert!(html.starts_with("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">"));
        assert!(html.contains("<title>ranking</title>"));
        assert!(html.contains("<details><summary>Authoritative JSON</summary><pre>{&quot;adapter&quot;:"));
        assert!(html.ends_with("</pre></details></main></body></html>"));
        let without = render_probability_result(&sample(), &visuals[..1], false, &provenance).expect("a bundle");
        assert_eq!(without.writes.len(), 2);
    }
}
