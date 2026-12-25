//! Shared helpers of the reference tools: the `OperationResult` envelope, tool errors and the
//! JavaScript string and number rules the TypeScript answers follow.
//!
//! New in the all-Rust port; the envelope follows `emptyServiceResult` in
//! `src/hoi4_agent_tools/core/result.ts` and the error shape follows `ServiceError`.

use std::time::Instant;

use hoi4_core::ops::OpResponse;
use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// A refusal with the upper-case code the TypeScript service throws as `ServiceError`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub details: Map<String, Value>,
}

impl ToolError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details: Map::new() }
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.details.insert(key.to_owned(), value.into());
        self
    }

    /// The wire form: `{ code, message, ...details }` (`callEngineOperation` splits it again).
    pub fn into_response(self) -> OpResponse {
        let mut error = self.details;
        error.insert("code".into(), Value::String(self.code));
        error.insert("message".into(), Value::String(self.message));
        OpResponse { result: Err(Value::Object(error)), payload: Vec::new() }
    }
}

pub type ToolOutcome = Result<Map<String, Value>, ToolError>;

/// `emptyServiceResult(workspaceId, data)`.
pub fn envelope(workspace_id: &str, data: Value) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("status".into(), json!("ok"));
    result.insert("code".into(), json!("OK"));
    result.insert("workspaceId".into(), json!(workspace_id));
    result.insert("filesScanned".into(), json!([]));
    result.insert("proposedFiles".into(), json!([]));
    result.insert("changedFiles".into(), json!([]));
    result.insert("diagnostics".into(), json!([]));
    result.insert("artifacts".into(), json!([]));
    result.insert("validation".into(), json!({ "passed": true, "checks": [] }));
    result.insert("blockers".into(), json!([]));
    result.insert("data".into(), data);
    result
}

/// Sets `validation` to one check.
pub fn set_check(result: &mut Map<String, Value>, id: &str, passed: bool, message: &str) {
    result.insert("validation".into(), json!({ "passed": passed, "checks": [{ "id": id, "passed": passed, "message": message }] }));
}

/// A diagnostic of the wire shape (`Diagnostic` in `core/diagnostics.ts`) without a location.
pub fn diagnostic(code: &str, severity: &str, category: &str, message: &str) -> Value {
    json!({ "code": code, "severity": severity, "category": category, "message": message })
}

/// Runs one tool operation: reads the request, runs `run` and answers its result or error.
pub fn run_tool(request: &Value, run: impl FnOnce(&ToolRequest) -> ToolOutcome) -> OpResponse {
    let parsed: ToolRequest = match serde_json::from_value(request.clone()) {
        Ok(parsed) => parsed,
        Err(error) => return ToolError::new("TOOL_REQUEST_INVALID", format!("the tool request is not valid: {error}")).into_response(),
    };
    match run(&parsed) {
        Ok(result) => OpResponse::ok(Value::Object(result)),
        Err(error) => error.into_response(),
    }
}

/// The workspace of a request, or a refusal for a tool that needs one.
pub fn workspace_of(request: &ToolRequest) -> Result<&ToolWorkspace, ToolError> {
    request.workspace.as_ref().ok_or_else(|| ToolError::new("WORKSPACE_CONTEXT_REQUIRED", "this tool needs a workspace"))
}

/// A string field of a workspace's unnamed fields (`ResolvedWorkspace` has more than `ToolWorkspace` names).
pub fn extra_str<'a>(workspace: &'a ToolWorkspace, key: &str) -> Option<&'a str> {
    workspace.extra.get(key).and_then(Value::as_str)
}

/// `workspace.registration.kind`.
pub fn registration_kind(workspace: &ToolWorkspace) -> &str {
    workspace.extra.get("registration").and_then(|r| r.get("kind")).and_then(Value::as_str).unwrap_or("mod")
}

/// The arguments as an object.
pub fn arguments(request: &ToolRequest) -> Result<&Map<String, Value>, ToolError> {
    request.arguments.as_object().ok_or_else(|| ToolError::new("TOOL_REQUEST_INVALID", "the tool arguments are not an object"))
}

pub fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub fn arg_u64(args: &Map<String, Value>, key: &str, default: u64) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(default)
}

pub fn arg_bool(args: &Map<String, Value>, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// Milliseconds since `started`, as `Date.now() - started` counts them.
pub fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A number the way `JSON.stringify` writes it: a whole number has no fraction.
pub fn js_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// The length of a string in UTF-16 code units, as JavaScript's `length`.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// `text.slice(0, units)` over UTF-16 code units. A character that would be cut in half is left
/// out, because a Rust string cannot hold half a surrogate pair.
pub fn truncate_utf16(text: &str, units: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for character in text.chars() {
        used += character.len_utf16();
        if used > units {
            break;
        }
        out.push(character);
    }
    out
}

/// `text.slice(start, end)` over UTF-16 code units, with the same rule for a split pair.
pub fn slice_utf16(text: &str, start: usize, end: usize) -> String {
    let mut position = 0;
    let mut out = String::new();
    for character in text.chars() {
        let next = position + character.len_utf16();
        if position >= start && next <= end {
            out.push(character);
        }
        position = next;
        if position >= end {
            break;
        }
    }
    out
}

/// JavaScript's `\s` (also what `String.prototype.trim` strips).
pub fn is_js_space(character: char) -> bool {
    hoi4_engine::symbol_index::reader::is_js_space(character)
}

pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

pub fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_space)
}

/// `compareCodeUnits`.
pub fn compare_code_units(left: &str, right: &str) -> std::cmp::Ordering {
    hoi4_engine::symbol_index::compare_code_units(left, right)
}

/// The primary weight of a character in the CLDR root collation that `localeCompare(..., 'en')`
/// uses: white space and punctuation first, in the collation's order, then digits, then letters
/// ignoring case. Characters outside ASCII follow the letters by code point.
fn primary_weight(character: char) -> (u8, u32) {
    const PUNCTUATION: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if let Some(position) = PUNCTUATION.find(character) {
        return (0, position as u32);
    }
    if character.is_ascii_digit() {
        return (1, u32::from(character));
    }
    let lower = character.to_lowercase().next().unwrap_or(character);
    if lower.is_ascii_lowercase() { (2, u32::from(lower)) } else { (3, u32::from(lower)) }
}

/// `left.localeCompare(right, 'en')` for the identifiers and names the tools sort: a primary
/// comparison that ignores case, then lower case before upper case at the first difference.
/// ICU's full collation of other scripts and accents is not reproduced.
pub fn locale_compare_en(left: &str, right: &str) -> std::cmp::Ordering {
    let primary = left.chars().map(primary_weight).cmp(right.chars().map(primary_weight));
    if primary != std::cmp::Ordering::Equal {
        return primary;
    }
    for (a, b) in left.chars().zip(right.chars()) {
        if a != b {
            // Lower case sorts before upper case at the same primary weight.
            return if a.is_lowercase() && b.is_uppercase() {
                std::cmp::Ordering::Less
            } else if a.is_uppercase() && b.is_lowercase() {
                std::cmp::Ordering::Greater
            } else {
                a.cmp(&b)
            };
        }
    }
    std::cmp::Ordering::Equal
}

/// `JSON.stringify(value)` byte length, which the answer budgets count.
pub fn json_bytes(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |text| text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_serialise_like_javascript() {
        assert_eq!(serde_json::to_string(&js_number(1000.0)).unwrap(), "1000");
        assert_eq!(serde_json::to_string(&js_number(12.345)).unwrap(), "12.345");
    }

    #[test]
    fn slices_by_utf16_units_and_drops_a_split_pair() {
        assert_eq!(truncate_utf16("abc", 2), "ab");
        assert_eq!(truncate_utf16("a\u{1F600}b", 2), "a");
        assert_eq!(truncate_utf16("a\u{1F600}b", 3), "a\u{1F600}");
        assert_eq!(utf16_len("a\u{1F600}"), 3);
        assert_eq!(slice_utf16("abcdef", 2, 4), "cd");
    }

    #[test]
    fn a_tool_error_keeps_its_details_beside_code_and_message() {
        let error = ToolError::new("X_CODE", "m").with("a", 1).into_response().result.unwrap_err();
        assert_eq!(error["code"], "X_CODE");
        assert_eq!(error["a"], 1);
    }
}
