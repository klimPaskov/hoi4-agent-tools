//! The `oob = "<file>"` line of a country history file, for `wireOob`.
//!
//! `set_top_level_scalar` has the signature the shared history helper of packet T1
//! (`script-write/src/history.rs`) is to land with, and the same rules; until that file is on main
//! it lives here, and the swap is one `use`. Keys are matched ASCII case-insensitively; a key that
//! is set twice at the top level, or only inside a date block, is refused.

use serde_json::{Value as Json, json};

use crate::source::{Decoded, Replacement, Source, Value, WriteResult, apply_replacements, assert_rewrite_safe, fail, line_start};

fn same_key(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// The replacements that make the top-level `key` of `text` be `value` (`value` as written, quotes
/// included). Empty when it already is.
pub fn set_top_level_scalar(source: &Source<'_>, key: &str, value: &str) -> WriteResult<Vec<Replacement>> {
    let root = &source.document.root;
    let top: Vec<_> = root.assignments().filter(|e| same_key(&e.key.value, key) && matches!(e.value, Value::Scalar(_))).collect();
    if top.len() > 1 {
        return fail(
            "OOB_WRITE_WIRE_AMBIGUOUS",
            format!("The country history sets {key} {} times at the top level, so it is not clear which one to change", top.len()),
            json!({ "key": key, "lines": top.iter().map(|e| e.key.line).collect::<Vec<_>>() }),
        );
    }
    if let Some(entry) = top.first() {
        let Value::Scalar(scalar) = &entry.value else { unreachable!("filtered to scalars") };
        let written = &source.text()[scalar.start as usize..scalar.end as usize];
        if written == value || (scalar.value.as_ref() == value.trim_matches('"') && scalar.quoted == value.starts_with('"')) {
            return Ok(Vec::new());
        }
        return Ok(vec![Replacement {
            start: scalar.start as usize,
            end: scalar.end as usize,
            text: value.to_string(),
            description: format!("set {key} to {value}"),
        }]);
    }
    let nested = root.assignments().any(|holder| match &holder.value {
        Value::Block(block) => block.assignments().any(|e| same_key(&e.key.value, key)),
        Value::Scalar(_) => false,
    });
    if nested {
        return fail(
            "OOB_WRITE_WIRE_IN_DATE_BLOCK",
            format!("The country history sets {key} only inside a dated block, so adding it at the top level could change which one wins"),
            json!({ "key": key }),
        );
    }
    let bytes = source.bytes();
    let newline = source.newline();
    let line = format!("{key} = {value}");
    let last_scalar = root.assignments().filter(|e| matches!(e.value, Value::Scalar(_))).last();
    let replacement = match last_scalar {
        Some(last) => {
            let end = last.end() as usize;
            match bytes[end..].iter().position(|&b| b == b'\n') {
                Some(at) => Replacement { start: end + at + 1, end: end + at + 1, text: format!("{line}{newline}"), description: format!("add {key}") },
                None => Replacement { start: bytes.len(), end: bytes.len(), text: format!("{newline}{line}{newline}"), description: format!("add {key}") },
            }
        }
        None => {
            let at = root.assignments().next().map_or(0, |first| line_start(bytes, first.key.start as usize));
            Replacement { start: at, end: at, text: format!("{line}{newline}"), description: format!("add {key}") }
        }
    };
    Ok(vec![replacement])
}

/// The change of one country history file.
#[derive(Debug)]
pub struct WirePlan {
    pub path: String,
    pub bytes: Vec<u8>,
    pub edit: Option<Replacement>,
    /// The `oob` the file had before, when the line was changed.
    pub previous: Option<String>,
}

impl WirePlan {
    pub fn to_json(&self) -> Json {
        json!({ "path": self.path, "edit": self.edit.as_ref().map(Replacement::to_json), "previous": self.previous })
    }
}

/// Makes `oob = "<stem>"` the oob line of a country history file.
pub fn plan_wire_oob(bytes: &[u8], path: &str, stem: &str) -> WriteResult<WirePlan> {
    if stem.is_empty() || stem.chars().any(|c| c == '"' || c == '\\' || c.is_control() || c == '/') {
        return fail("OOB_WRITE_FILE_INVALID", format!("{} cannot be the name of an oob file", json!(stem)), json!({ "name": stem }));
    }
    let decoded = Decoded::new(bytes);
    let source = Source::new(&decoded, path);
    if source.has_blocking() {
        return fail(
            "OOB_WRITE_SOURCE_INVALID",
            "The country history has syntax errors and cannot be edited safely",
            json!({ "path": path, "diagnosticCodes": source.diagnostic_codes() }),
        );
    }
    assert_rewrite_safe(&source)?;
    let previous = source
        .document
        .root
        .assignments()
        .find(|e| e.key.value.eq_ignore_ascii_case("oob") && matches!(e.value, Value::Scalar(_)))
        .and_then(|e| crate::source::scalar_of(e))
        .map(|v| v.into_owned());
    let replacements = set_top_level_scalar(&source, "oob", &format!("\"{stem}\""))?;
    if replacements.is_empty() {
        return Ok(WirePlan { path: path.to_string(), bytes: bytes.to_vec(), edit: None, previous: None });
    }
    let (_, new_bytes) = apply_replacements(&source, &replacements)?;
    let written_decoded = Decoded::new(&new_bytes);
    if Source::new(&written_decoded, path).has_blocking() {
        return fail("OOB_WRITE_RESULT_INVALID", "The edit would leave the country history with syntax errors", json!({}));
    }
    Ok(WirePlan { path: path.to_string(), bytes: new_bytes, edit: replacements.into_iter().next(), previous })
}
