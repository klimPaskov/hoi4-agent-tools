//! The tool operations of the script writers (`tool.idea_write` and its siblings).
//!
//! New in the all-Rust port (packet at5-writers, ADR 0091 amendment of 2026-12-10). Each operation
//! answers the TypeScript `OperationResult` of its tool before MCP shaping, and writes through
//! `hoi4-txn` in the same call: it reads the workspace's files, resolves the target file, asks the
//! crate's planner for the edit, checks what the body refers to, and previews the diff or writes
//! it. The planners (`crate::idea` and the others) are unchanged; their `<writer>.plan` operations
//! stay for the TypeScript planner tests.
//!
//! The request is `hoi4_core::tool::ToolRequest`; [`env`] documents the workspace fields the
//! operations read beyond the contract type.

pub mod character;
pub mod commit;
pub mod common;
pub mod country;
pub mod decision;
pub mod doctrine;
pub mod env;
pub mod event;
pub mod idea;
pub mod loc_format;
pub mod localisation;
pub mod oob;
pub mod tech;
#[cfg(test)]
mod tests;

use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::{ToolRequest, ToolWorkspace, tool_op_name};
use hoi4_engine::symbol_index::ScannedFile;
use serde_json::{Map, Value, json};

use crate::source::{Decoded, Source, Value as Node, WriteError, WriteResult, assignments, fail};
use env::{normalized, utf16_len, utf16_prefix};

/// `DIFF_BUDGET_BYTES`.
pub const DIFF_BUDGET_BYTES: usize = 8_000;

/// The answer of an operation: the result object, or the refusal with its details flattened.
pub fn respond(result: WriteResult<Value>) -> OpResponse {
    match result {
        Ok(value) => OpResponse::ok(value),
        Err(error) => OpResponse { result: Err(error.to_json()), payload: Vec::new() },
    }
}

/// The workspace and arguments of a request, or the refusal for a malformed one.
pub fn parse_request(request: &Value) -> WriteResult<(ToolWorkspace, Map<String, Value>)> {
    let parsed: ToolRequest = serde_json::from_value(request.clone())
        .map_err(|error| WriteError::new("invalid_request", format!("The tool request is malformed: {error}"), json!({})))?;
    let Some(workspace) = parsed.workspace else {
        return fail("invalid_request", "The tool request carries no workspace", json!({}));
    };
    let Value::Object(arguments) = parsed.arguments else {
        return fail("invalid_request", "The tool arguments must be an object", json!({}));
    };
    Ok((workspace, arguments))
}

pub fn text<'a>(arguments: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    arguments.get(key).and_then(Value::as_str)
}

pub fn flag(arguments: &Map<String, Value>, key: &str) -> bool {
    arguments.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// The relative paths of the files, as the writers name them in refusals (at most `max`).
pub fn names(files: &[&ScannedFile], max: usize) -> Vec<String> {
    files.iter().take(max).map(|file| file.relative.clone()).collect()
}

/// The file the caller named, compared as the writers compare paths.
pub fn named<'a>(files: &[&'a ScannedFile], name: &str) -> Option<&'a ScannedFile> {
    let wanted = normalized(name);
    files.iter().copied().find(|file| normalized(&file.relative) == wanted)
}

/// A path `createFile` may make: forward slashes, no `.` or `..` part, a `.txt` file whose
/// normalized form starts with `directory` and not with any of `excluded`.
pub fn new_file_path(file: &str, directory: &str, excluded: &[&str]) -> Option<String> {
    let path = file.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
    let lower = normalized(&path);
    let bad_part = path.split('/').any(|part| part.is_empty() || part == "." || part == "..");
    if !lower.starts_with(directory) || excluded.iter().any(|prefix| lower.starts_with(prefix)) || !path.to_lowercase().ends_with(".txt") || bad_part {
        return None;
    }
    Some(path)
}

/// The unified diff of the writer's preview and whether it was cut to the budget.
pub fn preview_diff(before: Option<&[u8]>, after_text: &str, path: &str) -> (String, bool) {
    let before_text = before.map(|bytes| Decoded::new(bytes).text).unwrap_or_default();
    let options = hoi4_artifacts::diff::TextDiffOptions { max_matrix_cells: None, context: Some(hoi4_artifacts::diff::DIFF_CONTEXT_LINES) };
    let diff = hoi4_artifacts::diff::unified_text_diff(&before_text, after_text, &format!("a/{path}"), &format!("b/{path}"), &options);
    if utf16_len(&diff) > DIFF_BUDGET_BYTES { (format!("{}\n", utf16_prefix(&diff, DIFF_BUDGET_BYTES)), true) } else { (diff, false) }
}

/// The scalar values of one key of `id = { body }` and of the block itself: the probe the
/// writers' `referencesOf` parses. `read` sees the block of `id` when the probe has one.
pub fn probe<T>(id: &str, body: &str, read: impl FnOnce(&crate::source::Block<'_>) -> T) -> Option<T> {
    let text = format!("{id} = {{\n{body}\n}}\n");
    let document = hoi4_engine::symbol_index::reader::parse_clausewitz_detailed(&text, text.len(), None);
    let entry = assignments(&document.root, Some(id)).into_iter().next()?;
    match &entry.value {
        Node::Block(block) => Some(read(block)),
        Node::Scalar(_) => None,
    }
}

/// The scalar value of the first assignment of `key` in the block.
pub fn scalar_in(block: &crate::source::Block<'_>, key: &str) -> Option<String> {
    let entry = assignments(block, Some(key)).into_iter().next()?;
    match &entry.value {
        Node::Scalar(scalar) => Some(scalar.value.to_string()),
        Node::Block(_) => None,
    }
}

/// A `reference` warning of a writer.
pub fn warning(code: &str, message: String, details: Value) -> hoi4_core::diagnostics::Diagnostic {
    let mut diagnostic =
        hoi4_core::diagnostics::Diagnostic::new(code, hoi4_core::diagnostics::Severity::Warning, hoi4_core::diagnostics::Category::Reference, message);
    if let Value::Object(map) = details {
        diagnostic.details = Some(map);
    }
    diagnostic
}

/// Whether the file's bytes equal the plan's (`plan.bytes.equals(file.bytes)`).
pub fn same_bytes(before: Option<&[u8]>, after: &[u8]) -> bool {
    before == Some(after)
}

pub fn source_parses(bytes: &[u8], path: &str) -> bool {
    let decoded = Decoded::new(bytes);
    !Source::new(&decoded, path).has_blocking()
}

/// The registry keys its operations by `&'static str`.
fn leak(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

/// What the `file` argument of a writer names.
pub enum Named<'a> {
    /// An existing file of the mod.
    Existing(&'a ScannedFile),
    /// A file `createFile` may make (the caller checks its path).
    Create,
}

/// The `file` argument of a writer: an existing mod file, or a new one for `add` with
/// `createFile`. `code` is the writer's code prefix (`IDEA_WRITE`), `what` the phrase the
/// not-found refusal uses (`a common/ideas file of the mod`).
pub fn explicit_file<'a>(code: &str, what: &str, files: &[&'a ScannedFile], file: &str, arguments: &Map<String, Value>) -> WriteResult<Named<'a>> {
    let operation = text(arguments, "operation").unwrap_or_default();
    if let Some(found) = named(files, file) {
        if operation == "add" && flag(arguments, "createFile") {
            return fail(
                &format!("{code}_FILE_EXISTS"),
                format!("{} already exists; drop createFile to add to it", found.relative),
                json!({ "file": found.relative }),
            );
        }
        return Ok(Named::Existing(found));
    }
    if operation != "add" || !flag(arguments, "createFile") {
        let hint = if operation == "add" { "; pass createFile: true to create it" } else { "" };
        return fail(&format!("{code}_FILE_NOT_FOUND"), format!("{file} is not {what}{hint}"), json!({ "file": file, "files": names(files, 20) }));
    }
    Ok(Named::Create)
}

/// The paths of the definitions in the mod, without repeats, in first-seen order.
pub fn distinct<'a>(paths: &[&'a str]) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for path in paths {
        if !out.contains(path) {
            out.push(path);
        }
    }
    out
}

/// A malformed request body of a writer, as a refusal.
pub fn malformed(what: &str, error: serde_json::Error) -> WriteError {
    WriteError::new("invalid_request", format!("The {what} write request is malformed: {error}"), json!({}))
}

/// The id of the plan input every writer builds from the arguments, with the fields it takes.
pub fn plan_input(arguments: &Map<String, Value>, keys: &[&str]) -> Value {
    let mut input = Map::new();
    for key in keys {
        if let Some(value) = arguments.get(*key) {
            input.insert((*key).to_owned(), value.clone());
        }
    }
    Value::Object(input)
}

/// Adds the writer tool operations to the registry.
///
/// `event` and `tech` are not registered: their reports `chain` and `placement` compare the event
/// and technology graphs, which the engine cannot do yet, so both tools stay on TypeScript.
pub fn register(registry: &mut Registry) {
    registry.add_fn(leak(tool_op_name("hoi4.oob_write")), |_: &OpContext, request, _| respond(oob::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.idea_write")), |_: &OpContext, request, _| respond(idea::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.character_write")), |_: &OpContext, request, _| respond(character::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.decision_write")), |_: &OpContext, request, _| respond(decision::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.doctrine_write")), |_: &OpContext, request, _| respond(doctrine::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.common_write")), |_: &OpContext, request, _| respond(common::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.localisation_write")), |_: &OpContext, request, _| respond(localisation::run(request)));
    registry.add_fn(leak(tool_op_name("hoi4.country_write")), |_: &OpContext, request, _| respond(country::run(request)));
}
