//! The refinements and transforms of the tool input schemas, ported one by one.
//!
//! zod keeps a refinement as a function, so `scripts/export-node-surface.ts` names each one by an
//! id (`check:<hash of its source>` for a `refine`, `superRefine@<tool path>` for a
//! `superRefine`, `transform:`, `overwrite:`) and lists its source in
//! `fixtures/node-functions.json`. Each entry here ports one of them from the file under
//! `src/hoi4_agent_tools/schemas/` (or `gui/`) that defines it, commit b55a8aad. An id with no
//! entry passes; [`crate::zod::Validator::missing_refinements`] lists those, and the conformance
//! test fails while a case depends on one.

use serde_json::Value;

use crate::zod::{Issue, PathSegment};

/// A ported zod function.
pub enum Refinement {
    /// `refine`: true when the value passes.
    Refine(fn(Option<&Value>) -> bool),
    /// `superRefine`: pushes its issues.
    SuperRefine(fn(&Value, &mut Vec<Issue>)),
    /// `superRefine` that parses part of the value with another schema (`safeParse`).
    SuperRefineNested(fn(&Value, &mut Vec<Issue>, &crate::zod::Validator)),
    /// `transform`: the new value, or the error it throws.
    Transform(fn(Value) -> Result<Value, String>),
    /// `overwrite`.
    Overwrite(fn(Value) -> Value),
    /// A transform that returns its input unchanged or throws: the thrown error's message.
    Assert(fn(&Value) -> Result<(), String>),
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

fn field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value.and_then(|value| value.get(key))
}

fn present(value: Option<&Value>, key: &str) -> bool {
    field(value, key).is_some()
}

fn array_length(value: Option<&Value>, key: &str) -> usize {
    field(value, key).and_then(Value::as_array).map_or(0, Vec::len)
}

fn key_count(value: Option<&Value>) -> usize {
    value.and_then(Value::as_object).map_or(0, serde_json::Map::len)
}

fn number(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(f64::NAN)
}

fn index(value: Option<&Value>, position: usize) -> f64 {
    number(value.and_then(|value| value.get(position)))
}

/// `workspaceRelativePathSchema` of `schemas/common.ts`, as a whole.
pub fn workspace_relative_path(value: &str) -> bool {
    let length = value.chars().count();
    (1..=1024).contains(&length) && no_nul(value) && relative(value) && no_parent(value)
}

fn no_nul(value: &str) -> bool {
    !value.contains('\0')
}

fn relative(value: &str) -> bool {
    let bytes = value.as_bytes();
    !(bytes.first().is_some_and(|byte| *byte == b'/' || *byte == b'\\') || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'))
}

/// `path.isAbsolute` of the platform.
fn is_absolute(value: &str) -> bool {
    if cfg!(windows) { !relative(value) && (value.starts_with(['/', '\\']) || value[2..].starts_with(['/', '\\'])) } else { value.starts_with('/') }
}

fn no_parent(value: &str) -> bool {
    !value.replace('\\', "/").split('/').any(|segment| segment == "..")
}

fn ends_with_ignore_case(value: &str, suffixes: &[&str]) -> bool {
    let lower = value.to_lowercase();
    suffixes.iter().any(|suffix| lower.ends_with(suffix))
}

/// `[\p{Cc}\p{Zl}\p{Zp}]`.
fn forbidden_text(value: &str) -> bool {
    value.chars().any(|character| character.is_control() || character == '\u{2028}' || character == '\u{2029}')
}

fn valid_date(value: &str) -> bool {
    let parts: Vec<&str> = value.split(['.', '-']).collect();
    if parts.len() != 3 {
        return false;
    }
    let widths = [(1, 4), (1, 2), (1, 2)];
    for (part, (low, high)) in parts.iter().zip(widths) {
        if part.len() < low || part.len() > high || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
    }
    // The separators are each one of `.` and `-`; the split above accepts any mix, as the regex does.
    let year: u32 = parts[0].parse().unwrap_or(0);
    let month: usize = parts[1].parse().unwrap_or(0);
    let day: u32 = parts[2].parse().unwrap_or(0);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    year >= 1 && (1..=12).contains(&month) && day >= 1 && day <= days[month - 1]
}

fn date_text(value: Value) -> Result<Value, String> {
    let text = value.as_str().unwrap_or_default();
    let joined = text.split(['.', '-']).map(|part| crate::zod::js_number(part.parse::<f64>().unwrap_or(f64::NAN))).collect::<Vec<_>>().join(".");
    Ok(Value::String(joined))
}

fn changed_file(value: Option<&Value>) -> bool {
    let value = text(value);
    let Some(separator) = value.find(':') else { return false };
    if separator < 1 {
        return false;
    }
    let root = &value[..separator];
    let root_ok = matches!(root, "mod" | "game" | "fixture")
        || root.strip_prefix("dependency-").is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
    root_ok && workspace_relative_path(&value[separator + 1..])
}

/// The ported function of an id from `fixtures/node-functions.json`.
pub fn lookup(id: &str) -> Option<Refinement> {
    use Refinement::{Overwrite, Refine, Transform};
    Some(match id {
        "check:4ca0392b16f5746e" => Refine(|value| no_nul(text(value))),
        "check:5f44c25db2fb6617" => Refine(|value| relative(text(value))),
        "check:3e66bf7a6405cea9" => Refine(|value| no_parent(text(value))),
        "transform:c7ce854503649472" => Transform(Ok),
        "check:6eb813f1cc88daca" => Refine(|value| number(field(value, "padding")) * 2.0 < number(field(value, "width"))),
        "check:5d1cfbcbf0cc76aa" => Refine(|value| valid_date(text(value))),
        "transform:c426cc18f0b41943" => Transform(date_text),
        "check:3bbd568a110ca69b" => Refine(|value| key_count(value) <= 2048),
        "check:816ac901bba30447" => Refine(|value| array_length(value, "provinceIds") + array_length(value, "stateIds") + array_length(value, "regionIds") > 0),
        "check:7eadbca4c066881e" => Refine(|value| key_count(value) <= 65_000),
        "check:2f27da0afd0a552d" => Refine(|value| present(value, "name") || present(value, "displayName")),
        "check:401af0d71b2d261a" => Refine(|value| !present(value, "geography") || !present(value, "geographyPath")),
        "check:4d223da0081d3082" => Refine(|value| {
            let reference = field(value, "reference");
            let fit = field(reference, "fit").and_then(Value::as_str);
            (fit != Some("frame") && !present(reference, "sheets") && !present(reference, "sheetsPath"))
                || (present(value, "width") && present(value, "height"))
        }),
        "check:a047d6dbe779ce5b" => Refine(|value| field(value, "paletteMatch").and_then(Value::as_str) != Some("exact") || array_length(value, "palette") > 0),
        "check:5f072956c1764566" => Refine(|value| !present(value, "sheets") || !present(value, "sheetsPath")),
        "check:0edb479c2aeb5504" => {
            Refine(|value| (!present(value, "sheets") && !present(value, "sheetsPath")) || field(value, "fit").and_then(Value::as_str) != Some("contain"))
        }
        "check:1cce1ee670707c69" => Refine(|value| {
            let path = text(value);
            !path.contains(':') && ends_with_ignore_case(path, &[".png", ".jpg", ".jpeg", ".webp"])
        }),
        "check:8a4577dd79cd08ce" => Refine(|sheet| {
            let anchored = present(sheet, "anchor") && present(sheet, "target") && present(sheet, "scale");
            (!present(sheet, "affine") == anchored) && (present(sheet, "affine") || present(sheet, "anchor"))
        }),
        "check:8e479425a8368e1f" => Refine(|value| index(value, 2) > index(value, 0) && index(value, 3) > index(value, 1)),
        "check:018ffd18b673b9fc" => Refine(|value| number(value).is_finite()),
        "check:c9538f53d1616571" => Refine(|value| index(value, 0) != 0.0 && index(value, 1) != 0.0),
        "check:e4032ebb622be473" => Refine(|value| {
            let path = text(value);
            !path.contains(':') && ends_with_ignore_case(path, &[".json"])
        }),
        "check:df99774fd8f366d4" => Refine(|value| number(field(value, "y1")) >= number(field(value, "y0"))),
        "check:145d278709475d1a" => Refine(|value| !present(value, "geography") != !present(value, "geographyPath")),
        "check:b01c44ce8823aca6" => Refine(|value| !forbidden_text(text(value))),
        "check:49abf2e2849dbffa" => Refine(|value| usize::from(present(value, "revision")) + usize::from(present(value, "artifactUri")) == 1),
        "check:3f24b079d59fff7d" => Refine(changed_file),
        "check:9f13d6743980786f" => Refine(|value| text(value).to_lowercase().ends_with(".json")),
        "check:459a25d6744b7ee8" => Refine(|value| key_count(value) <= 10_000),
        "check:87b72eec2abff2e2" => Refine(|value| key_count(value) <= 64),
        "check:6ff2c03cf29db99e" => Refine(|value| ["identifier", "path", "inlineClausewitz", "virtualPatch"].iter().any(|key| present(value, key))),
        "check:4e4a69ad11bbcf35" => Refine(|value| !text(value).contains([':', '*', '?', '[', ']', '{', '}', '!'])),
        "overwrite:da06e05e67eb3823" => Overwrite(|value| match value {
            Value::String(text) => Value::String(js_trim(&text).to_owned()),
            other => other,
        }),
        "check:691fb28a093d9bfa" => Refine(|value| field(value, "mode").and_then(Value::as_str) != Some("key") || present(value, "key")),
        "check:92e5cd6815866c7c" => Refine(|value| {
            let rows: Vec<f64> = value.and_then(Value::as_array).into_iter().flatten().map(|point| number(point.get("y"))).collect();
            rows.iter().enumerate().all(|(index, row)| !rows[..index].contains(row))
        }),
        "check:749479205f87e586" => Refine(|value| is_absolute(text(value))),
        "check:25e1f81e8107ae2c" => Refine(|value| text(value) != "current"),
        "check:9abb7d2d42f12b87" => Refine(|value| crate::config::is_allowed_origin(text(value))),
        "check:82614a0d665146e2" => Refine(|value| truthy(field(value, "audit")) || present(value, "id")),
        _ => return crate::refinements_super::lookup(id),
    })
}

/// JavaScript truthiness of a JSON value.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// `String.prototype.trim`: JavaScript's whitespace and line terminators.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(|character: char| character.is_whitespace() || character == '\u{feff}')
}

/// A `custom` issue at a path below the refined value.
pub fn issue_at(message: impl Into<String>, path: &[&str]) -> Issue {
    Issue::custom(
        message,
        path.iter()
            .map(|segment| match segment.parse::<usize>() {
                Ok(index) if !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()) => PathSegment::Index(index),
                _ => PathSegment::Key((*segment).to_owned()),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_the_path_and_date_rules() {
        assert!(workspace_relative_path("events/a.txt"));
        assert!(!workspace_relative_path("C:/x"));
        assert!(!workspace_relative_path("a/../b"));
        assert!(valid_date("1936.2.29"));
        assert!(!valid_date("1937.2.29"));
        assert!(valid_date("1936-01-01"));
        assert_eq!(date_text(Value::String("1936-01-01".into())).unwrap(), Value::String("1936.1.1".into()));
        assert!(changed_file(Some(&Value::String("dependency-2:common/x.txt".into()))));
        assert!(!changed_file(Some(&Value::String("other:common/x.txt".into()))));
    }
}
