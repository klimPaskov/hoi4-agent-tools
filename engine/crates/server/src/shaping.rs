//! The MCP tool answer built from an operation result: inline budgets, bounded collections,
//! resource links, the summary text and the public form of an error.
//!
//! Ported from `src/hoi4_agent_tools/core/operation-result.ts` (`toolResult`, `errorResult`,
//! `compactDescriptions`, `boundedResult`, `buildToolResult`, `withoutEmptyCollections`,
//! `publicServiceErrorDetails`, `publicDetailText`, `internalServiceError`), commit b55a8aad.
//! JavaScript string slices count UTF-16 units; [`js_slice`] does the same.

use std::sync::OnceLock;

use hoi4_core::canonical::canonical_json;
use serde_json::{Map, Value, json};

use crate::arguments::js_slice;

pub const MAX_INLINE_FILES_SCANNED: usize = 12;
pub const MAX_CONTENT_RESOURCE_LINKS: usize = 8;
pub const MAX_INLINE_PROPOSED_FILES: usize = 64;
pub const MAX_INLINE_CHANGED_FILES: usize = 64;
pub const MAX_INLINE_DIAGNOSTICS: usize = 20;
pub const MAX_INLINE_BLOCKERS: usize = 20;
pub const MAX_INLINE_VALIDATION_CHECKS: usize = 5;
pub const MAX_INLINE_ARTIFACT_LINKS: usize = 20;
pub const MAX_TOOL_RESULT_BYTES: usize = 32_768;
pub const MAX_TOOL_RESULT_IMAGE_CHARACTERS: usize = 3_000_000;

/// The order of the operation result envelope, as `operationResultSchema` writes it.
const ENVELOPE_KEYS: [&str; 11] =
    ["status", "code", "workspaceId", "filesScanned", "proposedFiles", "changedFiles", "diagnostics", "artifacts", "validation", "blockers", "data"];
const OMITTED_WHEN_EMPTY: [&str; 6] = ["filesScanned", "proposedFiles", "changedFiles", "diagnostics", "artifacts", "blockers"];

/// A refusal before or instead of an operation: the `ServiceError` of the Node server.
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

    pub fn with_details(code: &str, message: impl Into<String>, details: Map<String, Value>) -> Self {
        Self { code: code.to_owned(), message: message.into(), details }
    }

    /// Reads a `{code, message, details}` error value an operation answered.
    pub fn from_value(value: &Value) -> Self {
        let code = value.get("code").and_then(Value::as_str).unwrap_or("INTERNAL_ERROR");
        let message = value.get("message").and_then(Value::as_str).unwrap_or_default();
        let details = value.get("details").and_then(Value::as_object).cloned().unwrap_or_default();
        Self::with_details(code, message, details)
    }
}

/// An image carried in the answer itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolImage {
    pub data: String,
    pub mime_type: String,
}

fn array<'a>(result: &'a Value, key: &str) -> &'a [Value] {
    result.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn sliced(value: &Value, key: &str, limit: usize) -> Value {
    Value::String(js_slice(string(value, key), limit))
}

fn checks(result: &Value) -> &[Value] {
    result.get("validation").map_or(&[], |validation| array(validation, "checks"))
}

fn json_string_bytes(value: &str) -> usize {
    let mut bytes = 2 + value.len();
    for character in value.chars() {
        let code = character as u32;
        if code == 0x22 || code == 0x5c {
            bytes += 1;
        } else if code <= 0x1f {
            bytes += if [0x08, 0x09, 0x0a, 0x0c, 0x0d].contains(&code) { 1 } else { 5 };
        }
    }
    bytes
}

/// Whether the JSON text of a value fits in `budget` bytes, measured without building it.
pub fn json_bytes_within(value: &Value, budget: usize) -> bool {
    fn visit(value: &Value, depth: usize, bytes: &mut usize, budget: usize) -> bool {
        if depth > 128 {
            return false;
        }
        let add = |count: usize, bytes: &mut usize| {
            *bytes += count;
            *bytes <= budget
        };
        match value {
            Value::Null => add(4, bytes),
            Value::String(text) => add(json_string_bytes(text), bytes),
            Value::Number(number) => add(crate::zod::js_number(number.as_f64().unwrap_or(0.0)).len(), bytes),
            Value::Bool(flag) => add(if *flag { 4 } else { 5 }, bytes),
            Value::Array(items) => {
                if !add(2 + items.len().saturating_sub(1), bytes) {
                    return false;
                }
                items.iter().all(|item| visit(item, depth + 1, bytes, budget))
            }
            Value::Object(object) => {
                if !add(2 + object.len().saturating_sub(1), bytes) {
                    return false;
                }
                for (key, member) in object {
                    if !add(json_string_bytes(key) + 1, bytes) || !visit(member, depth + 1, bytes, budget) {
                        return false;
                    }
                }
                true
            }
        }
    }
    let mut bytes = 0;
    visit(value, 0, &mut bytes, budget)
}

fn compact_details(details: &Value) -> Value {
    if json_bytes_within(details, 2_048) { details.clone() } else { json!({ "truncated": true }) }
}

fn link_priority(mime_type: &str) -> u8 {
    match mime_type {
        "image/png" => 0,
        "text/html" => 2,
        "image/svg+xml" => 3,
        _ => 1,
    }
}

fn compact_location(location: &Value) -> Value {
    let mut out = location.as_object().cloned().unwrap_or_default();
    out.insert("path".to_owned(), sliced(location, "path", 1_024));
    if location.get("symbol").is_some() {
        out.insert("symbol".to_owned(), sliced(location, "symbol", 256));
    }
    Value::Object(out)
}

fn is_mod_located(diagnostic: &Value) -> bool {
    diagnostic.get("location").is_some_and(|location| string(location, "path").starts_with("mod:"))
}

fn mod_first(diagnostics: Vec<usize>, all: &[Value]) -> Vec<usize> {
    let (mut mods, others): (Vec<usize>, Vec<usize>) = diagnostics.into_iter().partition(|index| is_mod_located(&all[*index]));
    mods.extend(others);
    mods
}

fn diagnostic_code_counts(diagnostics: &[Value]) -> Value {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for diagnostic in diagnostics {
        let code = string(diagnostic, "code");
        match counts.iter_mut().find(|(known, _)| known == code) {
            Some(entry) => entry.1 += 1,
            None => counts.push((code.to_owned(), 1)),
        }
    }
    counts.sort_by(|(left_code, left), (right_code, right)| {
        right.cmp(left).then_with(|| left_code.encode_utf16().cmp(right_code.encode_utf16()))
    });
    let mut out = Map::new();
    for (code, count) in counts.into_iter().take(12) {
        out.insert(js_slice(&code, 256), json!(count));
    }
    Value::Object(out)
}

fn compact_descriptions(unfiltered: &Value) -> Value {
    let mut result = unfiltered.clone();
    let kept: Vec<Value> = checks(unfiltered)
        .iter()
        .filter(|check| !(check.get("passed") == Some(&Value::Bool(true)) && string(check, "message").ends_with("not detected.")))
        .cloned()
        .collect();
    if kept.len() != checks(unfiltered).len() {
        result["validation"]["checks"] = Value::Array(kept);
    }
    let diagnostics = array(&result, "diagnostics").to_vec();
    let totals = [
        ("filesScanned", array(&result, "filesScanned").len(), MAX_INLINE_FILES_SCANNED),
        ("proposedFiles", array(&result, "proposedFiles").len(), MAX_INLINE_PROPOSED_FILES),
        ("changedFiles", array(&result, "changedFiles").len(), MAX_INLINE_CHANGED_FILES),
        ("diagnostics", diagnostics.len(), MAX_INLINE_DIAGNOSTICS),
        ("artifacts", array(&result, "artifacts").len(), MAX_INLINE_ARTIFACT_LINKS),
        ("validationChecks", checks(&result).len(), MAX_INLINE_VALIDATION_CHECKS),
        ("blockers", array(&result, "blockers").len(), MAX_INLINE_BLOCKERS),
    ];
    let mut truncated = Map::new();
    for (name, total, limit) in totals {
        if total > limit {
            truncated.insert(name.to_owned(), json!({ "total": total, "limit": limit }));
        }
    }
    if !truncated.is_empty() && diagnostics.len() > MAX_INLINE_DIAGNOSTICS - 1 {
        truncated.insert("diagnostics".to_owned(), json!({ "total": diagnostics.len(), "limit": MAX_INLINE_DIAGNOSTICS - 1 }));
    }
    let needs_truncation = !truncated.is_empty();
    let slots = MAX_INLINE_DIAGNOSTICS - usize::from(needs_truncation);
    let hard = |diagnostic: &Value| matches!(string(diagnostic, "severity"), "error" | "blocker");
    let priority = mod_first(
        (0..diagnostics.len()).filter(|index| hard(&diagnostics[*index]) || string(&diagnostics[*index], "code") == "MCP_INLINE_FILES_TRUNCATED").collect(),
        &diagnostics,
    );
    let other = mod_first((0..diagnostics.len()).filter(|index| !priority.contains(index)).collect(), &diagnostics);
    let mut retained: Vec<usize> = priority.iter().take(slots).copied().collect();
    let remaining = slots - retained.len();
    retained.extend(other.iter().take(remaining));
    let omitted_hard = (0..diagnostics.len()).filter(|index| hard(&diagnostics[*index]) && !retained.contains(index)).count();
    let mut compact: Vec<Value> = retained
        .iter()
        .map(|index| {
            let diagnostic = &diagnostics[*index];
            let mut out = diagnostic.as_object().cloned().unwrap_or_default();
            out.insert("code".to_owned(), sliced(diagnostic, "code", 256));
            out.insert("message".to_owned(), sliced(diagnostic, "message", 1_024));
            if diagnostic.get("operationId").is_some() {
                out.insert("operationId".to_owned(), sliced(diagnostic, "operationId", 256));
            }
            if let Some(location) = diagnostic.get("location") {
                out.insert("location".to_owned(), compact_location(location));
            }
            if let Some(related) = diagnostic.get("related").and_then(Value::as_array) {
                out.insert("related".to_owned(), Value::Array(related.iter().take(3).map(compact_location).collect()));
            }
            if let Some(details) = diagnostic.get("details") {
                out.insert("details".to_owned(), compact_details(details));
            }
            Value::Object(out)
        })
        .collect();
    if needs_truncation {
        let mut details = json!({
            "collections": truncated,
            "diagnosticsReturned": retained.len(),
            "omittedHardDiagnostics": omitted_hard,
        });
        if diagnostics.len() > retained.len() {
            details["codeCounts"] = diagnostic_code_counts(&diagnostics);
        }
        let message = if array(&result, "artifacts").is_empty() {
            "Large collections were bounded inline"
        } else {
            "Large collections were bounded inline; linked resources retain bulk evidence"
        };
        compact.insert(
            0,
            json!({
                "code": "MCP_INLINE_COLLECTIONS_TRUNCATED",
                "severity": if omitted_hard > 0 { "blocker" } else { "info" },
                "category": "configuration",
                "message": message,
                "details": details,
            }),
        );
    }
    let take = |key: &str, limit: usize| Value::Array(array(&result, key).iter().take(limit).cloned().collect());
    let files_scanned = take("filesScanned", MAX_INLINE_FILES_SCANNED);
    let proposed = take("proposedFiles", MAX_INLINE_PROPOSED_FILES);
    let changed = take("changedFiles", MAX_INLINE_CHANGED_FILES);
    let artifacts: Vec<Value> = array(&result, "artifacts")
        .iter()
        .take(MAX_INLINE_ARTIFACT_LINKS)
        .map(|artifact| {
            let mut out = artifact.clone();
            if artifact.get("description").is_some() {
                out["description"] = sliced(artifact, "description", 256);
            }
            out
        })
        .collect();
    let validation_checks: Vec<Value> = checks(&result)
        .iter()
        .take(MAX_INLINE_VALIDATION_CHECKS)
        .map(|check| {
            let mut out = check.clone();
            out["id"] = sliced(check, "id", 256);
            out["message"] = sliced(check, "message", 1_024);
            out
        })
        .collect();
    let blockers: Vec<Value> = array(&result, "blockers")
        .iter()
        .take(MAX_INLINE_BLOCKERS)
        .map(|blocker| {
            let mut out = blocker.clone();
            out["code"] = sliced(blocker, "code", 256);
            out["message"] = sliced(blocker, "message", 1_024);
            if let Some(details) = blocker.get("details") {
                out["details"] = compact_details(details);
            }
            out
        })
        .collect();
    let object = result.as_object_mut().expect("an operation result is an object");
    object.insert("filesScanned".to_owned(), files_scanned);
    object.insert("proposedFiles".to_owned(), proposed);
    object.insert("changedFiles".to_owned(), changed);
    object.insert("diagnostics".to_owned(), Value::Array(compact));
    object.insert("artifacts".to_owned(), Value::Array(artifacts));
    if let Some(validation) = object.get_mut("validation").and_then(Value::as_object_mut) {
        validation.insert("checks".to_owned(), Value::Array(validation_checks));
    }
    object.insert("blockers".to_owned(), Value::Array(blockers));
    result
}

fn leading_paths(paths: &[Value], budget: usize) -> Vec<Value> {
    let mut kept = Vec::new();
    let mut bytes = 0;
    for path in paths {
        bytes += serde_json::to_string(path).map_or(0, |text| text.len()) + 1;
        if bytes > budget {
            break;
        }
        kept.push(path.clone());
    }
    kept
}

fn essential_diagnostics(diagnostics: &[Value]) -> Vec<Value> {
    let mut kept = Vec::new();
    let mut bytes = 0;
    for diagnostic in diagnostics {
        if string(diagnostic, "code") == "MCP_RESPONSE_TRUNCATED" || kept.len() >= 5 {
            continue;
        }
        let mut essential = json!({
            "code": sliced(diagnostic, "code", 256),
            "severity": diagnostic.get("severity").cloned().unwrap_or(Value::Null),
            "category": diagnostic.get("category").cloned().unwrap_or(Value::Null),
            "message": sliced(diagnostic, "message", 300),
        });
        if let Some(location) = diagnostic.get("location") {
            let mut out = location.clone();
            out["path"] = sliced(location, "path", 512);
            if location.get("symbol").is_some() {
                out["symbol"] = sliced(location, "symbol", 128);
            }
            essential["location"] = out;
        }
        bytes += serde_json::to_string(&essential).map_or(0, |text| text.len());
        if bytes > 6_000 {
            break;
        }
        kept.push(essential);
    }
    kept
}

struct FileTotals {
    changed: usize,
    proposed: usize,
    scanned: usize,
}

fn bounded_result(result: &Value, actual_bytes: usize, totals: &FileTotals) -> Value {
    let changed = leading_paths(array(result, "changedFiles"), 4_096);
    let proposed = leading_paths(array(result, "proposedFiles"), 2_048);
    let artifacts = array(result, "artifacts");
    let linked = !artifacts.is_empty();
    let message = if linked {
        "Tool output exceeded the wire budget; inspect the linked evidence for complete details"
    } else {
        "Tool output exceeded the wire budget; nonessential inline details were omitted"
    };
    let mut diagnostics = vec![json!({
        "code": "MCP_RESPONSE_TRUNCATED",
        "severity": "warning",
        "category": "configuration",
        "message": message,
        "details": {
            "actualBytes": actual_bytes,
            "maxBytes": MAX_TOOL_RESULT_BYTES,
            "changedFilesTotal": totals.changed,
            "changedFilesShown": changed.len(),
            "proposedFilesTotal": totals.proposed,
            "proposedFilesShown": proposed.len(),
            "filesScannedTotal": totals.scanned,
        },
    })];
    diagnostics.extend(essential_diagnostics(array(result, "diagnostics")));
    let status = string(result, "status");
    let data = result.get("data").filter(|data| data.is_object()).cloned().unwrap_or_else(|| json!({}));
    let blockers = if status == "ok" {
        Vec::new()
    } else {
        vec![json!({
            "code": "MCP_RESPONSE_TRUNCATED",
            "message": message,
            "details": { "actualBytes": actual_bytes, "maxBytes": MAX_TOOL_RESULT_BYTES, "artifactLinksTotal": artifacts.len() },
        })]
    };
    json!({
        "status": status,
        "code": sliced(result, "code", 256),
        "workspaceId": sliced(result, "workspaceId", 64),
        "filesScanned": [],
        "proposedFiles": proposed,
        "changedFiles": changed,
        "diagnostics": diagnostics,
        "artifacts": artifacts.iter().take(1).map(|artifact| {
            let mut out = artifact.clone();
            if let Some(object) = out.as_object_mut() {
                object.shift_remove("description");
            }
            out
        }).collect::<Vec<_>>(),
        "validation": { "passed": result.get("validation").and_then(|validation| validation.get("passed")).cloned().unwrap_or(Value::Bool(false)), "checks": [] },
        "blockers": blockers,
        "data": if json_bytes_within(&data, 2_048) { data } else { json!({}) },
    })
}

/// The envelope in the order the Node schema parse writes it.
fn ordered_envelope(result: &Value) -> Value {
    let mut out = Map::new();
    for key in ENVELOPE_KEYS {
        if let Some(value) = result.get(key) {
            out.insert(key.to_owned(), value.clone());
        }
    }
    Value::Object(out)
}

/// `withoutEmptyCollections`.
pub fn without_empty_collections(structured: &Value) -> Value {
    let mut out = Map::new();
    for (key, value) in structured.as_object().into_iter().flatten() {
        if OMITTED_WHEN_EMPTY.contains(&key.as_str()) && value.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
        out.insert(key.clone(), value.clone());
    }
    if let Some(validation) = out.get_mut("validation").and_then(Value::as_object_mut)
        && validation.get("checks").and_then(Value::as_array).is_some_and(Vec::is_empty)
    {
        validation.shift_remove("checks");
    }
    Value::Object(out)
}

/// One read of an artifact returns at most this many bytes.
const ARTIFACT_READ_BYTES: u64 = 1_048_576;
/// A read of an image without selectors returns the whole file up to this size.
const ARTIFACT_IMAGE_WHOLE_READ_BYTES: u64 = 16_777_216;

/// `artifactPartialReadNotice` of `core/artifact-resource.ts`: what a client must know before it
/// reads a link whose file does not fit into one read.
fn partial_read_notice(artifact: &Value) -> Option<String> {
    let size = artifact.get("size").and_then(Value::as_u64).filter(|size| *size > ARTIFACT_READ_BYTES)?;
    let mime_type = string(artifact, "mimeType");
    if mime_type.starts_with("image/") && mime_type != "image/svg+xml" && size <= ARTIFACT_IMAGE_WHOLE_READ_BYTES {
        return None;
    }
    let chunks = size.div_ceil(ARTIFACT_READ_BYTES);
    Some(format!(
        "Partial read: {size} bytes in total, so one read returns only the first {ARTIFACT_READ_BYTES} bytes. Read all {chunks} chunks by following continuationUri in each response's _meta until complete is true."
    ))
}

fn build_tool_result(selected: &Value, image_count: usize, compact: bool) -> Value {
    let parsed = ordered_envelope(selected);
    let structured = if compact { without_empty_collections(&parsed) } else { parsed };
    let artifacts = array(selected, "artifacts");
    let mut order: Vec<usize> = (0..artifacts.len()).collect();
    order.sort_by_key(|index| (link_priority(string(&artifacts[*index], "mimeType")), *index));
    let shown: Vec<&Value> = order.into_iter().take(MAX_CONTENT_RESOURCE_LINKS).map(|index| &artifacts[index]).collect();
    let links: Vec<Value> = shown
        .iter()
        .map(|artifact| {
            let mut link = json!({ "type": "resource_link", "uri": artifact["uri"], "name": artifact["name"], "mimeType": artifact["mimeType"] });
            let description = artifact.get("description").and_then(Value::as_str);
            match (description, partial_read_notice(artifact)) {
                (Some(description), Some(notice)) => link["description"] = json!(format!("{description} {notice}")),
                (None, Some(notice)) => link["description"] = json!(notice),
                (Some(description), None) => link["description"] = json!(description),
                (None, None) => {}
            }
            if let Some(size) = artifact.get("size") {
                link["size"] = size.clone();
            }
            link
        })
        .collect();
    let status = string(selected, "status");
    let mut summary = json!({
        "status": status,
        "code": selected.get("code").cloned().unwrap_or(Value::Null),
        "workspaceId": selected.get("workspaceId").cloned().unwrap_or(Value::Null),
        "artifactCount": artifacts.len(),
    });
    if image_count > 0 {
        summary["inlineImages"] = json!(image_count);
    }
    if artifacts.len() > shown.len() {
        summary["artifactsListedInStructuredContent"] = json!(artifacts.len());
    }
    let failed: Vec<Value> = checks(selected)
        .iter()
        .filter(|check| check.get("passed") != Some(&Value::Bool(true)))
        .take(3)
        .map(|check| sliced(check, "message", 300))
        .collect();
    if !failed.is_empty() {
        summary["failedChecks"] = Value::Array(failed);
    }
    let blockers = array(selected, "blockers");
    if status != "ok" && !blockers.is_empty() {
        summary["blockers"] = Value::Array(
            blockers
                .iter()
                .take(3)
                .map(|blocker| {
                    let mut out = json!({ "code": blocker["code"], "message": blocker["message"] });
                    if let Some(details) = blocker.get("details").filter(|details| details.as_object().is_some_and(|object| !object.is_empty())) {
                        out["details"] = compact_details(details);
                    }
                    out
                })
                .collect(),
        );
    }
    let mut content = vec![json!({ "type": "text", "text": canonical_json(&summary) })];
    content.extend(links);
    let mut output = json!({ "content": content, "structuredContent": structured });
    if status == "error" {
        output["isError"] = json!(true);
    }
    output
}

/// `toolResult`: the MCP answer of an operation result.
pub fn tool_result(result: &Value, images: &[ToolImage], compact: bool) -> Value {
    let mut characters = 0;
    let images: Vec<&ToolImage> = images
        .iter()
        .filter(|image| {
            characters += image.data.len();
            characters <= MAX_TOOL_RESULT_IMAGE_CHARACTERS
        })
        .collect();
    let totals = FileTotals {
        changed: array(result, "changedFiles").len(),
        proposed: array(result, "proposedFiles").len(),
        scanned: array(result, "filesScanned").len(),
    };
    let described = compact_descriptions(result);
    let estimated = if json_bytes_within(&described, MAX_TOOL_RESULT_BYTES) { canonical_json(&described).len() } else { MAX_TOOL_RESULT_BYTES + 1 };
    let selected = if estimated > MAX_TOOL_RESULT_BYTES { bounded_result(&described, estimated, &totals) } else { described.clone() };
    let mut output = build_tool_result(&selected, images.len(), compact);
    let wire = canonical_json(&output).len();
    if wire > MAX_TOOL_RESULT_BYTES {
        output = build_tool_result(&bounded_result(&described, wire, &totals), images.len(), compact);
    }
    if let Some(content) = output.get_mut("content").and_then(Value::as_array_mut) {
        for image in images {
            content.push(json!({ "type": "image", "data": image.data, "mimeType": image.mime_type }));
        }
    }
    output
}

fn absolute_path_pattern() -> &'static fancy_regex::Regex {
    static PATTERN: OnceLock<fancy_regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        fancy_regex::Regex::new(
            r#"(?<![A-Za-z0-9_.\-/\\~:])(?:file:///?|\\\\\?\\|\\\\|~[\\/]|[A-Za-z]:[\\/]|[\\/])(?=\S)(?:[A-Za-z]:[\\/])?(?:[^\s\\/'"`<>|*?:,;()]+(?: [^\s\\/'"`<>|*?:,;()]+)?[\\/])*[^\s\\/'"`<>|*?:,;()]*"#,
        )
        .expect("the host path pattern compiles")
    })
}

/// Text with every absolute host path reduced to its last name.
pub fn public_detail_text(value: &str) -> String {
    let pattern = absolute_path_pattern();
    let mut out = String::new();
    let mut last = 0;
    for found in pattern.find_iter(value).flatten() {
        out.push_str(&value[last..found.start()]);
        let matched = found.as_str();
        let name = matched.rsplit(['\\', '/']).next().unwrap_or_default();
        out.push_str(if name.is_empty() || name.ends_with(':') { "[host path]" } else { name });
        last = found.end();
    }
    out.push_str(&value[last..]);
    out
}

fn denied(key: &str) -> bool {
    let folded: String = key.to_lowercase().chars().filter(|character| *character != '_' && *character != '-').collect();
    matches!(folded.as_str(), "cause" | "stack" | "stacktrace" | "absolutepath" | "transactionid" | "planhash" | "rollbackstatus" | "snippet" | "sourcetext")
}

fn public_detail_value(value: &Value, depth: usize) -> Value {
    match value {
        Value::String(text) => Value::String(public_detail_text(text)),
        Value::Array(items) => {
            if depth >= 8 {
                return json!("[details omitted: nested too deeply]");
            }
            Value::Array(items.iter().map(|item| public_detail_value(item, depth + 1)).collect())
        }
        Value::Object(object) => {
            if depth >= 8 {
                return json!("[details omitted: nested too deeply]");
            }
            let mut out = Map::new();
            for (key, member) in object {
                if denied(key) {
                    continue;
                }
                let base = public_detail_text(key);
                let mut name = base.clone();
                let mut suffix = 2;
                while out.contains_key(&name) {
                    name = format!("{base}_{suffix}");
                    suffix += 1;
                }
                out.insert(name, public_detail_value(member, depth + 1));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

const TRANSACTION_NUMBER_KEYS: [&str; 18] = [
    "files",
    "filesLimit",
    "operations",
    "operationsLimit",
    "readDependencies",
    "readDependenciesLimit",
    "artifacts",
    "artifactsLimit",
    "diagnostics",
    "diagnosticsLimit",
    "checks",
    "checksLimit",
    "preExistingDiagnostics",
    "newDiagnostics",
    "requestedWorkBytes",
    "plannedJournalBytes",
    "retainedBytes",
    "maximumBytes",
];

/// `publicServiceErrorDetails`.
pub fn public_error_details(error: &ToolError) -> Map<String, Value> {
    if error.code.starts_with("TRANSACTION_") {
        if !matches!(error.code.as_str(), "TRANSACTION_STRUCTURE_LIMIT" | "TRANSACTION_JOURNAL_LIMIT") {
            return Map::new();
        }
        return error
            .details
            .iter()
            .filter(|(key, value)| match (key.as_str(), value) {
                ("remedy" | "blockingCodes", Value::String(text)) => text.encode_utf16().count() <= 400,
                ("baselineStated" | "baselineMatched", Value::Bool(_)) => true,
                (key, Value::Number(number)) => {
                    TRANSACTION_NUMBER_KEYS.contains(&key) && number.as_f64().is_some_and(|number| number >= 0.0 && number.fract() == 0.0 && number <= 9_007_199_254_740_991.0)
                }
                _ => false,
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    }
    match public_detail_value(&Value::Object(error.details.clone()), 0) {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// `errorResult`: the MCP answer of a refusal.
pub fn error_result(error: &ToolError, workspace_id: &str) -> Value {
    let internal = error.code.starts_with("TRANSACTION_");
    let code = if internal { format!("REWRITE_{}", &error.code["TRANSACTION_".len()..]) } else { error.code.clone() };
    let message = if internal {
        match error.code.as_str() {
            "TRANSACTION_STRUCTURE_LIMIT" => "Rewrite exceeds the supported file, operation, validation, or evidence limits".to_owned(),
            "TRANSACTION_JOURNAL_LIMIT" => "The requested rewrite exceeds the bounded rollback storage allowance".to_owned(),
            _ => "Rewrite could not be completed".to_owned(),
        }
    } else {
        public_detail_text(&error.message)
    };
    let details = public_error_details(error);
    let result = json!({
        "status": if code.contains("BLOCKED") { "blocked" } else { "error" },
        "code": code,
        "workspaceId": workspace_id,
        "filesScanned": [],
        "proposedFiles": [],
        "changedFiles": [],
        "diagnostics": [],
        "artifacts": [],
        "validation": { "passed": false, "checks": [] },
        "blockers": [{ "code": code, "message": message, "details": details }],
        "data": {},
    });
    tool_result(&result, &[], false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduces_host_paths_in_text() {
        assert_eq!(public_detail_text("cannot read C:\\Users\\a b\\mod\\x.txt now"), "cannot read x.txt now");
        assert_eq!(public_detail_text("see /home/a/x.txt"), "see x.txt");
        assert_eq!(public_detail_text("relative events/a.txt stays"), "relative events/a.txt stays");
    }

    #[test]
    fn error_results_match_the_node_envelope() {
        let answer = error_result(&ToolError::new("WORKSPACE_CONTEXT_REQUIRED", "pick one"), "");
        assert_eq!(answer["isError"], true);
        assert_eq!(answer["structuredContent"]["status"], "error");
        assert_eq!(
            answer["content"][0]["text"],
            r#"{"artifactCount":0,"blockers":[{"code":"WORKSPACE_CONTEXT_REQUIRED","message":"pick one"}],"code":"WORKSPACE_CONTEXT_REQUIRED","status":"error","workspaceId":""}"#
        );
        let blocked = error_result(&ToolError::new("TRANSACTION_STRUCTURE_LIMIT", "x"), "w");
        assert_eq!(blocked["structuredContent"]["code"], "REWRITE_STRUCTURE_LIMIT");
    }
}
