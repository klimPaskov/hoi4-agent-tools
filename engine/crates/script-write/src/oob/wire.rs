//! The `oob = "<file>"` line of a country history file, for `wireOob`.
//!
//! The edit itself is `crate::history::set_top_level_scalar`, shared with the country writer; its
//! refusals are mapped to the `OOB_WRITE_WIRE_*` codes this tool documents.

use serde_json::{Value as Json, json};

use crate::history::set_top_level_scalar;
use crate::source::{Decoded, Replacement, Source, Value, WriteError, WriteResult, apply_replacements, assert_rewrite_safe, fail};

/// The shared history edit, with its refusals under the codes of this tool.
fn set_oob_line(source: &Source<'_>, value: &str) -> WriteResult<Vec<Replacement>> {
    let replacements = set_top_level_scalar(source.text(), "oob", value).map_err(|error| {
        let code = match error.code.as_str() {
            "HISTORY_WRITE_KEY_DUPLICATE" => "OOB_WRITE_WIRE_AMBIGUOUS",
            "HISTORY_WRITE_KEY_IN_BLOCK" => "OOB_WRITE_WIRE_IN_DATE_BLOCK",
            "HISTORY_WRITE_KEY_NOT_SCALAR" => "OOB_WRITE_WIRE_NOT_SCALAR",
            "HISTORY_WRITE_RESULT_INVALID" => "OOB_WRITE_RESULT_INVALID",
            _ => "OOB_WRITE_WIRE_INVALID",
        };
        WriteError { code: code.to_string(), ..error }
    })?;
    // The shared helper answers an edit even when the line already reads as wanted.
    let unchanged = replacements.iter().all(|r| source.text().get(r.start..r.end) == Some(r.text.as_str()));
    Ok(if unchanged { Vec::new() } else { replacements })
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
    let replacements = set_oob_line(&source, &format!("\"{stem}\""))?;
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
