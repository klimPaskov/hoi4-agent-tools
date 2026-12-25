//! `hoi4.source_lookup`: exact source definitions and usage over the shared Clausewitz index, the
//! lines of a definition, nested navigation by key path, and the definitions that contain one
//! source position.
//!
//! Adapted from `src/hoi4_agent_tools/reference/source-lookup.ts`, `source-locate.ts` and
//! `source-navigation.ts`. The definitions, revision and near-miss names come from the
//! `hoi4-engine` library (`source_lookup`, `symbol_index`).

use std::path::{Path, PathBuf};

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use hoi4_engine::symbol_index::{Patterns, SymbolIndex};
use serde_json::{Map, Value, json};

use crate::clausewitz::{Assignment, Block, Document, Node, Scalar, ValueRef};
use crate::lines::{BoundedLineRead, read_bounded_json_lines};
use crate::scan::{SOURCE_ROOT_KINDS, engine_request, limits, roots};
use crate::util::{
    ToolError, ToolOutcome, arg_bool, arg_str, arg_u64, arguments, envelope, json_bytes, locale_compare_en, slice_utf16, truncate_utf16, utf16_len,
    workspace_of,
};

const SOURCE_LOOKUP_REQUEST_SCHEMA: &str = "hoi4-source-lookup-request/1";
const MAX_OWNERS: usize = 8;
const MAX_CHAIN: usize = 24;
const MAX_KEY_BYTES: usize = 128;
const MAX_LINE_TEXT: usize = 300;
/// The reply stays within this many bytes.
const REPLY_BYTES: usize = 24_000;

fn is_js_space_unit(character: char) -> bool {
    crate::util::is_js_space(character)
}

// ------------------------------------------------------------------------------------------
// Locating a source position

/// `locatePatterns`: scan only the requested file's folder family in every layer.
pub fn locate_patterns(workspace: &ToolWorkspace, requested: &str) -> Option<Vec<String>> {
    let mut relative = requested.replace('\\', "/");
    if let Some(stripped) = relative.strip_prefix("./") {
        relative = stripped.to_owned();
    }
    if Path::new(requested).is_absolute() {
        let absolute = normalise(Path::new(requested));
        let root =
            roots(workspace, &["mod", "game", "dlc", "dependency", "artifact", "cache", "fixture"]).into_iter().find(|root| within(&root.path, &absolute));
        // `ResolvedWorkspace.roots` holds every kind, so look at the raw list as TypeScript does.
        let raw_root = workspace
            .extra
            .get("roots")
            .and_then(Value::as_array)
            .and_then(|list| list.iter().filter_map(|root| root["path"].as_str()).map(PathBuf::from).find(|root| within(root, &absolute)));
        let root = raw_root.or(root.map(|root| root.path))?;
        let rest = normalise(&absolute).strip_prefix(normalise(&root)).ok().map(Path::to_path_buf)?;
        relative = rest.to_string_lossy().replace('\\', "/");
    } else if let Some(label_end) = label_length(&relative) {
        relative = relative[label_end..].to_owned();
    }
    let (directory, base) = match relative.rfind('/') {
        Some(slash) => (relative[..slash].to_owned(), relative[slash + 1..].to_owned()),
        None => (".".to_owned(), relative.clone()),
    };
    let extension = match base.rfind('.') {
        Some(0) | None => String::new(),
        Some(_) if base == ".." => String::new(),
        Some(dot) => base[dot..].to_owned(),
    };
    if relative.is_empty() || extension.is_empty() || relative.chars().any(|c| "*?[]{}!".contains(c)) || relative.split('/').any(|segment| segment == "..") {
        return None;
    }
    Some(vec![if directory == "." { format!("*{extension}") } else { format!("{directory}/**/*{extension}") }])
}

/// `/^[A-Za-z0-9_.-]+:(?!\/)(.+)$/u`: the length of a `label:` prefix before a path.
fn label_length(text: &str) -> Option<usize> {
    let colon = text.find(':')?;
    let label = &text[..colon];
    if label.is_empty() || !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-') {
        return None;
    }
    let rest = &text[colon + 1..];
    if rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    Some(colon + 1)
}

fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn within(root: &Path, candidate: &Path) -> bool {
    let (root, candidate) = (normalise(root), normalise(candidate));
    if cfg!(windows) {
        let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        return lower(&candidate).starts_with(lower(&root));
    }
    candidate.starts_with(root)
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) { left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase() } else { left == right }
}

/// `selectFile`: resolve a display, relative or absolute path to one scanned file, preferring the active layer.
fn select_file(index: &SymbolIndex, requested: &str) -> Result<usize, ToolError> {
    let mut normalized = requested.replace('\\', "/");
    if let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_owned();
    }
    let absolute = Path::new(requested).is_absolute().then(|| normalise(Path::new(requested)));
    let candidates: Vec<usize> = index
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            file.display == normalized
                || file.relative.replace('\\', "/") == normalized
                || absolute.as_ref().is_some_and(|absolute| same_path(&normalise(&file.absolute), absolute))
        })
        .map(|(position, _)| position)
        .collect();
    if candidates.is_empty() {
        return Err(ToolError::new("SOURCE_FILE_NOT_INDEXED", "No indexed source file matches the path; use a mod-relative path such as events/example.txt"));
    }
    Ok(candidates.iter().copied().find(|&position| index.files[position].shadowed_by.is_none()).unwrap_or(candidates[0]))
}

/// The assignment that starts on `start_line` (and ends on `end_line` when one does), anywhere in the tree.
fn range_by_lines(document: &Document, start_line: usize, end_line: usize) -> Option<(usize, usize)> {
    fn visit(document: &Document, block: &Block, start_line: usize, end_line: usize, fallback: &mut Option<(usize, usize)>) -> Option<(usize, usize)> {
        for entry in &block.entries {
            if let Node::Assignment(assignment) = entry {
                if document.position(assignment.start).line == start_line {
                    let last = document.position(assignment.start.max(assignment.end.saturating_sub(1))).line;
                    if end_line == 0 || last == end_line {
                        return Some((assignment.start, assignment.end));
                    }
                    fallback.get_or_insert((assignment.start, assignment.end));
                }
                if let crate::clausewitz::Value::Block(inner) = &assignment.value
                    && let Some(found) = visit(document, inner, start_line, end_line, fallback)
                {
                    return Some(found);
                }
            }
        }
        None
    }
    let mut fallback = None;
    visit(document, &document.root, start_line, end_line, &mut fallback).or(fallback)
}

struct Chained<'a> {
    node: &'a Node,
    key: Option<&'a str>,
    occurrence: usize,
    index: usize,
}

fn key_fits(key: &str) -> bool {
    key.len() <= MAX_KEY_BYTES
}

fn locate_source(index: &SymbolIndex, requested: &str, line: usize, requested_column: Option<usize>) -> Result<Value, ToolError> {
    let file_position = select_file(index, requested)?;
    let file = &index.files[file_position];
    let bytes =
        std::fs::read(&file.absolute).map_err(|error| ToolError::new("SOURCE_FILE_NOT_INDEXED", format!("The indexed file cannot be read: {error}")))?;
    let document = Document::parse(&bytes);
    let starts = &document.line_starts;
    if line > starts.len() {
        return Err(ToolError::new("SOURCE_LINE_OUTSIDE_FILE", "Requested line is beyond the end of the file").with("lines", starts.len()));
    }
    let line_start = starts[line - 1];
    let line_end = if line < starts.len() { starts[line] } else { document.units.len() };
    let mut line_text = document.slice(line_start, line_end);
    if let Some(stripped) = line_text.strip_suffix('\n') {
        line_text = stripped.strip_suffix('\r').unwrap_or(stripped).to_owned();
    }
    // Without a column, land on the first non-blank character so an indented line selects its
    // own assignment rather than the enclosing block.
    let first_non_blank = {
        let mut units = 0;
        let mut found = None;
        for character in line_text.chars() {
            if !is_js_space_unit(character) {
                found = Some(units);
                break;
            }
            units += character.len_utf16();
        }
        found
    };
    let column = requested_column.unwrap_or_else(|| first_non_blank.map_or(1, |position| position + 1).max(1));
    if column > utf16_len(&line_text) + 1 {
        return Err(ToolError::new("SOURCE_COLUMN_OUTSIDE_LINE", "Requested column is beyond the end of the line"));
    }
    let offset = line_start + column - 1;

    // Owners: the definitions of this file that contain the position.
    struct Owner<'a> {
        symbol: &'a hoi4_engine::symbol_index::Symbol,
        start: usize,
        end: usize,
    }
    let mut owners: Vec<Owner<'_>> = Vec::new();
    for symbol in index.symbols.iter().filter(|symbol| symbol.file as usize == file_position && symbol.line > 0) {
        let range = range_by_lines(&document, symbol.line as usize, symbol.end_line as usize).unwrap_or_else(|| {
            let begin = document.line_starts.get(symbol.line as usize - 1).copied().unwrap_or(0);
            let finish = document.line_starts.get(symbol.end_line as usize).copied().unwrap_or(document.units.len());
            (begin, finish)
        });
        if range.0 <= offset && offset < range.1.max(range.0 + 1) {
            owners.push(Owner { symbol, start: range.0, end: range.1 });
        }
    }
    owners.sort_by(|left, right| (left.end - left.start).cmp(&(right.end - right.start)).then(right.start.cmp(&left.start)));

    let structure_available = !document.has_errors;
    let mut steps: Vec<Chained<'_>> = Vec::new();
    if structure_available {
        let mut block: Option<&Block> = Some(&document.root);
        while let Some(current) = block {
            let Some(position) = current.entries.iter().position(|entry| entry.start() <= offset && offset < entry.end().max(entry.start() + 1)) else { break };
            let entry = &current.entries[position];
            let key = entry.key();
            let occurrence = key.map_or(0, |key| current.entries[..position].iter().filter(|candidate| candidate.key() == Some(key)).count());
            steps.push(Chained { node: entry, key, occurrence, index: position });
            block = match entry.value() {
                ValueRef::Block(inner) if !std::ptr::eq(inner, current) => Some(inner),
                _ => None,
            };
        }
    }
    let line_of = |position: usize| document.position(position).line;
    let chain: Vec<Value> = steps
        .iter()
        .take(MAX_CHAIN)
        .map(|step| {
            json!({
                "key": step.key.filter(|key| key_fits(key)),
                "occurrence": step.occurrence,
                "index": step.index,
                "startLine": line_of(step.node.start()),
                "endLine": line_of(step.node.start().max(step.node.end().saturating_sub(1))),
            })
        })
        .collect();

    // The key path continues from the innermost definition that is itself a chain node.
    let mut key_path: Option<Vec<Value>> = None;
    if structure_available {
        for owner in &owners {
            let Some(anchor) = steps.iter().position(|step| step.node.start() == owner.start && step.node.end() == owner.end) else { continue };
            key_path = Some(
                steps[anchor + 1..]
                    .iter()
                    .map(|step| match step.key {
                        Some(key) if key_fits(key) => json!({ "key": key, "occurrence": step.occurrence }),
                        _ => json!({ "index": step.index }),
                    })
                    .collect(),
            );
            break;
        }
    }
    let key_path = key_path.filter(|path| path.len() <= MAX_CHAIN);
    Ok(json!({
        "path": file.display,
        "rootKind": file.kind.as_str(),
        "loadOrder": file.load_order,
        "shadowed": file.shadowed_by.is_some(),
        "line": line,
        "column": column,
        "text": truncate_utf16(&line_text, MAX_LINE_TEXT),
        "owners": owners.iter().take(MAX_OWNERS).map(|owner| json!({
            "kind": owner.symbol.kind.as_str(),
            "id": truncate_utf16(&owner.symbol.id, 1024),
            "startLine": owner.symbol.line,
            "endLine": owner.symbol.end_line,
            "overridden": owner.symbol.overridden,
        })).collect::<Vec<_>>(),
        "chainTruncated": steps.len() > chain.len(),
        "chain": chain,
        "keyPath": key_path,
        "structureAvailable": structure_available,
    }))
}

// ------------------------------------------------------------------------------------------
// Nested navigation

#[derive(Clone, Copy)]
enum Selected<'a> {
    Node(&'a Node),
    Block(&'a Block),
}

impl<'a> Selected<'a> {
    fn start(&self) -> usize {
        match self {
            Selected::Node(node) => node.start(),
            Selected::Block(block) => block.start,
        }
    }

    fn end(&self) -> usize {
        match self {
            Selected::Node(node) => node.end(),
            Selected::Block(block) => block.end,
        }
    }

    fn value(&self) -> ValueRef<'a> {
        match self {
            Selected::Node(node) => node.value(),
            Selected::Block(block) => ValueRef::Block(block),
        }
    }
}

fn find_entry(block: &Block, start: usize, end: usize) -> Option<Selected<'_>> {
    for entry in &block.entries {
        if entry.start() == start && entry.end() == end {
            return Some(Selected::Node(entry));
        }
        if let ValueRef::Block(value) = entry.value() {
            if value.start > start || value.end < end {
                continue;
            }
            if value.start == start && value.end == end {
                return Some(Selected::Block(value));
            }
            if let Some(found) = find_entry(value, start, end) {
                return Some(found);
            }
        }
    }
    None
}

struct NavigateOptions {
    structure: bool,
    max_children: usize,
    child_offset: usize,
    max_lines: usize,
    from_line: Option<i64>,
    from_column: Option<i64>,
}

#[derive(Debug)]
struct Navigated {
    read: BoundedLineRead,
    from_line: i64,
    navigation: Value,
}

fn preview(text: &str, limit: usize) -> (String, bool) {
    let cut = truncate_utf16(text, limit);
    let truncated = utf16_len(&cut) < utf16_len(text);
    (cut, truncated)
}

/// `navigateSource`: navigate actual parser nodes, preserving duplicate keys and exact boundaries.
fn navigate(document: &Document, range: (usize, usize), key_path: &[Value], options: &NavigateOptions) -> Result<Navigated, ToolError> {
    if document.has_errors {
        return Err(ToolError::new("SOURCE_STRUCTURE_UNAVAILABLE", "Cannot navigate a source document with parse errors"));
    }
    let definition = find_entry(&document.root, range.0, range.1)
        .ok_or_else(|| ToolError::new("SOURCE_STRUCTURE_UNAVAILABLE", "Indexed definition does not identify an exact parser node"))?;
    let mut selected = definition;
    let mut resolved: Vec<Value> = Vec::new();
    for step in key_path {
        let ValueRef::Block(value) = selected.value() else {
            return Err(ToolError::new("SOURCE_PATH_NOT_BLOCK", "Cannot navigate inside a scalar source value").with("keyPath", json!(resolved)));
        };
        if let Some(position) = step.get("index").and_then(Value::as_u64) {
            let Some(child) = value.entries.get(position as usize) else {
                return Err(ToolError::new("SOURCE_INDEX_UNKNOWN", "No source child exists at the requested entry index").with("index", position));
            };
            selected = Selected::Node(child);
            resolved.push(json!({ "index": position }));
            continue;
        }
        let key = step.get("key").and_then(Value::as_str).unwrap_or("");
        let matches: Vec<(usize, &Node)> = value.entries.iter().enumerate().filter(|(_, entry)| entry.key() == Some(key)).collect();
        let occurrence_asked = step.get("occurrence").and_then(Value::as_u64);
        if occurrence_asked.is_none() && matches.len() > 1 {
            return Err(ToolError::new("SOURCE_PATH_AMBIGUOUS", "Repeated key requires an explicit zero-based occurrence")
                .with("key", key)
                .with("occurrences", matches.len()));
        }
        let occurrence = occurrence_asked.unwrap_or(0) as usize;
        let Some((child_index, child)) = matches.get(occurrence).copied() else {
            return Err(ToolError::new("SOURCE_PATH_UNKNOWN", "No source child matches the requested key and occurrence")
                .with("key", key)
                .with("occurrence", occurrence));
        };
        selected = Selected::Node(child);
        resolved.push(if key.len() > 128 { json!({ "index": child_index }) } else { json!({ "key": key, "occurrence": occurrence }) });
    }
    let start = document.position(selected.start());
    let end = document.position(selected.end());
    let from_line = options.from_line.unwrap_or(start.line as i64);
    let from_column = options.from_column.unwrap_or(if from_line == start.line as i64 { start.column as i64 } else { 1 });
    if from_line < start.line as i64
        || from_line > end.line as i64
        || (from_line == start.line as i64 && from_column < start.column as i64)
        || (from_line == end.line as i64 && from_column > end.column as i64)
    {
        return Err(ToolError::new("SOURCE_POSITION_OUTSIDE_SELECTION", "Requested position is outside the selected parser node"));
    }
    let mut lines: Vec<String> = split_lines(&document.text).into_iter().skip(start.line - 1).take(end.line - start.line + 1).collect();
    if let Some(last) = lines.last_mut() {
        *last = slice_utf16(last, 0, end.column - 1);
    }
    let read = if options.structure {
        BoundedLineRead { text: String::new(), end_line: end.line as i64, next_line: None, next_column: None }
    } else {
        read_bounded_json_lines(&lines, start.line as i64, from_line, from_column, options.max_lines, 2000, 4096)?
    };
    let value = selected.value();
    let entries: &[Node] = match (options.structure, value) {
        (true, ValueRef::Block(block)) => &block.entries,
        _ => &[],
    };
    if options.structure && options.child_offset > entries.len() {
        return Err(ToolError::new("SOURCE_CHILD_OFFSET_OUTSIDE_SELECTION", "Child offset exceeds the selected block"));
    }
    let mut occurrences: std::collections::HashMap<Option<&str>, usize> = std::collections::HashMap::new();
    for entry in entries.iter().take(options.child_offset) {
        *occurrences.entry(entry.key()).or_insert(0) += 1;
    }
    let mut candidates: Vec<Value> = Vec::new();
    for (position, entry) in entries.iter().skip(options.child_offset).take(options.max_children).enumerate() {
        let key = entry.key();
        let occurrence = occurrences.get(&key).copied().unwrap_or(0);
        occurrences.insert(key, occurrence + 1);
        let child_value = entry.value();
        let location_start = document.position(entry.start());
        let location_end = document.position(entry.end());
        let key_preview = key.map(|key| preview(key, 1024));
        let value_preview = match child_value {
            ValueRef::Scalar(scalar) => Some(preview(&scalar.value, 120)),
            ValueRef::Block(_) => None,
        };
        candidates.push(json!({
            "key": key_preview.as_ref().map(|(text, _)| text.clone()),
            "index": options.child_offset + position,
            "keyTruncated": key_preview.as_ref().is_some_and(|(_, truncated)| *truncated),
            "occurrence": occurrence,
            "kind": child_value.kind(),
            "value": value_preview.as_ref().map(|(text, _)| text.clone()),
            "valueTruncated": value_preview.as_ref().is_some_and(|(_, truncated)| *truncated),
            "startLine": location_start.line,
            "endLine": location_end.line,
            "childCount": match child_value { ValueRef::Block(block) => block.entries.len(), ValueRef::Scalar(_) => 0 },
        }));
    }
    let mut children: Vec<Value> = Vec::new();
    let mut child_bytes = 2;
    for child in candidates {
        let bytes = json_bytes(&child) + 1;
        if child_bytes + bytes > 6000 {
            break;
        }
        children.push(child);
        child_bytes += bytes;
    }
    let shown = children.len();
    let navigation = json!({
        "keyPath": resolved,
        "startLine": start.line,
        "startColumn": start.column,
        "endLine": end.line,
        "endColumn": end.column,
        "children": children,
        "omittedChildren": entries.len().saturating_sub(options.child_offset + shown),
        "nextChildOffset": if options.child_offset + shown < entries.len() { Value::from(options.child_offset + shown) } else { Value::Null },
    });
    Ok(Navigated { read, from_line, navigation })
}

/// `text.split(/\r?\n/u)`.
fn split_lines(text: &str) -> Vec<String> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect()
}

// ------------------------------------------------------------------------------------------
// The lookup

struct Input<'a> {
    args: &'a Map<String, Value>,
    kind: Option<&'a str>,
    include_references: bool,
    max_lines: usize,
}

struct DefinitionEntry {
    kind: String,
    id: String,
    path: String,
    root_kind: String,
    load_order: i64,
    overridden: bool,
    source_shadowed: bool,
    start_line: Option<usize>,
    end_line: Option<usize>,
}

fn describe_definition(entry: &DefinitionEntry, source: Option<(&[u8], &str)>, index: usize, input: &Input<'_>, navigating: bool) -> Result<Value, ToolError> {
    let start = entry.start_line;
    let end = entry.end_line;
    let from_line_arg = input.args.get("fromLine").and_then(Value::as_i64);
    let from_column_arg = input.args.get("fromColumn").and_then(Value::as_i64);
    let navigation = if navigating {
        let structure_unavailable = || ToolError::new("SOURCE_STRUCTURE_UNAVAILABLE", "Nested navigation requires an indexed Clausewitz definition");
        let Some((bytes, _)) = source else { return Err(structure_unavailable()) };
        let lower = entry.path.to_lowercase();
        if lower.ends_with(".yml") || lower.ends_with(".yaml") {
            return Err(structure_unavailable());
        }
        let document = Document::parse(bytes);
        let range = start.and_then(|start| range_by_lines(&document, start, end.unwrap_or(0))).ok_or_else(structure_unavailable)?;
        let key_path = input.args.get("keyPath").and_then(Value::as_array).cloned().unwrap_or_default();
        let options = NavigateOptions {
            structure: arg_str(input.args, "view") == Some("structure"),
            max_children: arg_u64(input.args, "maxChildren", 20) as usize,
            child_offset: arg_u64(input.args, "childOffset", 0) as usize,
            max_lines: input.max_lines,
            from_line: if index == 0 { from_line_arg } else { None },
            from_column: if index == 0 { from_column_arg } else { None },
        };
        Some(navigate(&document, range, &key_path, &options)?)
    } else {
        None
    };
    let from_line: Option<i64> = if index == 0 { from_line_arg.or(start.map(|s| s as i64)) } else { start.map(|s| s as i64) };
    if let (Some(from), Some(start), Some(end)) = (from_line, start, end)
        && (from < start as i64 || from > end as i64)
    {
        return Err(ToolError::new("SOURCE_LINE_OUTSIDE_DEFINITION", "Requested line is outside a matched definition"));
    }
    let lines: Vec<String> = match (source, from_line) {
        (Some((bytes, _)), Some(from)) => {
            let (text, _) = hoi4_engine::symbol_index::reader::decode(bytes);
            let first = start.map_or(from, |s| s as i64);
            let all = split_lines(&text);
            let skip = (first - 1).max(0) as usize;
            match end {
                Some(end) => all.into_iter().skip(skip).take((end + 1).saturating_sub(skip + 1) + usize::from(end >= skip + 1) * 0).collect::<Vec<_>>(),
                None => all.into_iter().skip(skip).collect(),
            }
        }
        _ => Vec::new(),
    };
    // `slice(first - 1, end)` keeps the lines from `first` to `end`.
    let lines = match (start, end) {
        (Some(_), Some(end)) if source.is_some() && from_line.is_some() => {
            let first = start.unwrap_or(1);
            let (text, _) = hoi4_engine::symbol_index::reader::decode(source.expect("checked").0);
            split_lines(&text).into_iter().skip(first - 1).take(end.saturating_sub(first - 1)).collect()
        }
        _ => lines,
    };
    let selected = match from_line {
        Some(from) if !lines.is_empty() => {
            let first_line = start.map_or(from, |s| s as i64);
            Some(read_bounded_json_lines(&lines, first_line, from, if index == 0 { from_column_arg.unwrap_or(1) } else { 1 }, input.max_lines, 2_000, 4_096)?)
        }
        _ => None,
    };
    let mut result = Map::new();
    result.insert("kind".into(), json!(entry.kind));
    result.insert("id".into(), json!(entry.id));
    result.insert("path".into(), json!(entry.path));
    result.insert("rootKind".into(), json!(entry.root_kind));
    result.insert("loadOrder".into(), json!(entry.load_order));
    result.insert("overridden".into(), json!(entry.overridden));
    result.insert("sourceShadowed".into(), json!(entry.source_shadowed));
    result.insert("startLine".into(), json!(start));
    result.insert("endLine".into(), json!(end));
    result.insert("fromLine".into(), json!(navigation.as_ref().map(|n| n.from_line).or(from_line)));
    result.insert("toLine".into(), json!(navigation.as_ref().map(|n| n.read.end_line).or(selected.as_ref().map(|s| s.end_line))));
    result.insert(
        "nextLine".into(),
        json!(match &navigation {
            Some(navigated) => navigated.read.next_line,
            None => selected.as_ref().and_then(|s| s.next_line),
        }),
    );
    result.insert(
        "nextColumn".into(),
        json!(match &navigation {
            Some(navigated) => navigated.read.next_column,
            None => selected.as_ref().and_then(|s| s.next_column),
        }),
    );
    result.insert("text".into(), json!(navigation.as_ref().map(|n| n.read.text.clone()).or(selected.map(|s| s.text)).unwrap_or_default()));
    if let Some(navigated) = navigation {
        result.insert("navigation".into(), navigated.navigation);
    }
    Ok(Value::Object(result))
}

/// The reply stays within 24,000 bytes: references go first, then definitions after the first.
fn bound_result(result: &mut Map<String, Value>) -> Result<(), ToolError> {
    let size = |result: &Map<String, Value>| json_bytes(&Value::Object(result.clone()));
    while size(result) > REPLY_BYTES && result.get("references").and_then(Value::as_array).is_some_and(|list| !list.is_empty()) {
        result.get_mut("references").and_then(Value::as_array_mut).map(Vec::pop);
        result.insert("referencesTruncated".into(), json!(true));
        result.insert("referencesComplete".into(), json!(false));
    }
    while size(result) > REPLY_BYTES && result.get("definitions").and_then(Value::as_array).is_some_and(|list| list.len() > 1) {
        result.get_mut("definitions").and_then(Value::as_array_mut).map(Vec::pop);
        result.insert("definitionsTruncated".into(), json!(true));
    }
    if size(result) > REPLY_BYTES {
        return Err(ToolError::new(
            "REFERENCE_RESPONSE_TOO_LARGE",
            "Selected source metadata exceeds the bounded reply; use entry-index selectors for long nested keys",
        ));
    }
    Ok(())
}

fn not_found(symbol: &str, kind: Option<&str>, suggestions: &[String], uses_too: bool) -> ToolError {
    let shown = truncate_utf16(symbol, 256);
    ToolError::new(
        "SYMBOL_NOT_FOUND",
        format!(
            "No indexed file defines{} {shown}{}{}",
            if uses_too { " or uses" } else { "" },
            kind.map_or(String::new(), |kind| format!(" as a {kind}")),
            if suggestions.is_empty() { String::new() } else { format!("; did you mean {}?", suggestions.join(", ")) }
        ),
    )
    .with("symbol", shown)
    .with("suggestions", json!(suggestions))
}

/// `nearestOf`: nearest first, ties in the English locale order.
fn nearest_of(candidates: &[Value]) -> Vec<String> {
    let mut list: Vec<(u64, String)> = candidates.iter().map(|c| (c["distance"].as_u64().unwrap_or(0), c["id"].as_str().unwrap_or("").to_owned())).collect();
    list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| locale_compare_en(&a.1, &b.1)));
    list.into_iter().take(5).map(|(_, id)| id).collect()
}

fn scope_of(kind: Option<&str>, include_references: bool, patterns: &Option<Vec<String>>) -> &'static str {
    if kind == Some("event") {
        if include_references { "event_consumers" } else { "event_definitions" }
    } else if patterns.is_none() {
        "workspace_index"
    } else {
        "helper_definitions"
    }
}

/// Read one file the engine named, only from a configured root and only as it was scanned.
fn read_scanned_file(workspace: &ToolWorkspace, absolute: &str, sha256: &str) -> Result<Vec<u8>, ToolError> {
    let max_bytes = limits(workspace).max_file_bytes;
    let real = std::fs::canonicalize(absolute).map_err(|_| ToolError::new("SOURCE_FILE_NOT_INDEXED", "The source file is outside the workspace"))?;
    let inside = workspace
        .extra
        .get("roots")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter().filter_map(|root| root["path"].as_str()).filter_map(|root| std::fs::canonicalize(root).ok()).any(|root| real.starts_with(&root))
        })
        .unwrap_or(false);
    if !inside {
        return Err(ToolError::new("SOURCE_FILE_NOT_INDEXED", "The source file is outside the workspace"));
    }
    let size = std::fs::metadata(&real).map(|m| m.len()).unwrap_or(0);
    if size > max_bytes {
        return Err(ToolError::new("SCAN_BYTE_LIMIT", "Scan exceeds the configured byte limit"));
    }
    let bytes = std::fs::read(&real).map_err(|_| ToolError::new("SOURCE_REVISION_STALE", "Indexed source changed; look up the symbol again"))?;
    if crate::util::sha256_hex(&bytes) != sha256 {
        return Err(ToolError::new("SOURCE_REVISION_STALE", "Indexed source changed; look up the symbol again"));
    }
    Ok(bytes)
}

fn lookup_from_engine(workspace: &ToolWorkspace, input: &Input<'_>, symbol: &str, patterns: Option<Vec<String>>) -> Result<Map<String, Value>, ToolError> {
    let args = input.args;
    let navigating = args.get("keyPath").is_some_and(|path| !path.is_null()) || arg_str(args, "view") == Some("structure");
    let mut request = engine_request(workspace, SOURCE_LOOKUP_REQUEST_SCHEMA, &SOURCE_ROOT_KINDS, patterns.clone());
    request.insert("symbol".into(), json!(symbol));
    if let Some(kind) = input.kind {
        request.insert("kind".into(), json!(kind));
    }
    request.insert("maxDefinitions".into(), json!(if navigating { 1 } else { arg_u64(args, "maxDefinitions", 3) }));
    if input.include_references {
        request.insert("includeReferences".into(), json!(true));
        request.insert("maxReferences".into(), json!(arg_u64(args, "maxReferences", 10)));
    }
    let (text, code) = hoi4_engine::source_lookup::respond_json(&Value::Object(request).to_string());
    let response: Value =
        serde_json::from_str(&text).map_err(|error| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine answered out of shape: {error}")))?;
    if code != 0 {
        let error = &response["error"];
        return Err(ToolError::new(error["code"].as_str().unwrap_or("ENGINE_UNAVAILABLE"), error["message"].as_str().unwrap_or("invalid request")));
    }
    let revision = response["revision"].as_str().unwrap_or("");
    if let Some(expected) = arg_str(args, "expectedRevision")
        && expected != revision
    {
        return Err(ToolError::new("SOURCE_REVISION_STALE", "Indexed source changed; look up the symbol again").with("currentRevision", revision));
    }
    if navigating && response["kindCount"].as_u64().unwrap_or(0) > 1 {
        return Err(ToolError::new("SOURCE_KIND_AMBIGUOUS", "Nested navigation requires kind when the identifier has multiple symbol kinds"));
    }
    let suggestions = nearest_of(response["suggestionCandidates"].as_array().map(Vec::as_slice).unwrap_or(&[]));
    let definition_count = response["definitionCount"].as_u64().unwrap_or(0);
    let reference_count = response["referenceCount"].as_u64().unwrap_or(0);
    let complete = response["complete"].as_bool().unwrap_or(false);
    // A complete index that neither defines nor uses the symbol answers not-found, never an empty success.
    if definition_count == 0 && reference_count == 0 && complete {
        return Err(not_found(symbol, input.kind, &suggestions, input.include_references));
    }
    let mut definitions: Vec<Value> = Vec::new();
    for (index, entry) in response["definitions"].as_array().map(Vec::as_slice).unwrap_or(&[]).iter().enumerate() {
        let bytes = read_scanned_file(workspace, entry["absolutePath"].as_str().unwrap_or(""), entry["sha256"].as_str().unwrap_or(""))?;
        let start = entry["startLine"].as_u64().filter(|&line| line != 0).map(|line| line as usize);
        let end = entry["endLine"].as_u64().filter(|&line| line != 0).map(|line| line as usize);
        let path = entry["path"].as_str().unwrap_or("").to_owned();
        let described = describe_definition(
            &DefinitionEntry {
                kind: entry["kind"].as_str().unwrap_or("").to_owned(),
                id: entry["id"].as_str().unwrap_or("").to_owned(),
                path: path.clone(),
                root_kind: entry["rootKind"].as_str().unwrap_or("").to_owned(),
                load_order: entry["loadOrder"].as_i64().unwrap_or(0),
                overridden: entry["overridden"].as_bool().unwrap_or(false),
                source_shadowed: entry["sourceShadowed"].as_bool().unwrap_or(false),
                start_line: start,
                end_line: end,
            },
            Some((&bytes, &path)),
            index,
            input,
            navigating,
        )?;
        definitions.push(described);
    }
    let references: Vec<Value> = response["references"]
        .as_array()
        .map(|list| list.iter().map(|r| json!({ "kind": r["kind"], "from": r["from"], "toKind": r["toKind"], "path": r["path"], "line": r["line"] })).collect())
        .unwrap_or_default();
    let listed = references.len() as u64;
    let mut result = Map::new();
    result.insert("sourceScope".into(), json!(scope_of(input.kind, input.include_references, &patterns)));
    result.insert("revision".into(), json!(revision));
    result.insert("complete".into(), json!(complete));
    result.insert("skippedSourceCount".into(), json!(response["skippedSourceCount"]));
    result.insert("definitionCount".into(), json!(definition_count));
    result.insert("definitionsTruncated".into(), json!(definition_count > definitions.len() as u64));
    if definition_count == 0 {
        result.insert("suggestions".into(), json!(suggestions));
    }
    result.insert("definitions".into(), Value::Array(definitions));
    result.insert("references".into(), Value::Array(references));
    result.insert("referencesIncluded".into(), json!(input.include_references));
    result.insert("referenceCount".into(), json!(reference_count));
    result.insert("referencesTruncated".into(), json!(reference_count > listed));
    result.insert(
        "referencesComplete".into(),
        json!(
            input.include_references
                && complete
                && response["semanticComplete"].as_bool().unwrap_or(false)
                && response["unresolvedReferenceCount"].as_u64().unwrap_or(0) == 0
                && reference_count <= listed
        ),
    );
    result.insert(
        "unresolvedReferenceCount".into(),
        json!(if input.include_references { response["unresolvedReferenceCount"].as_u64().unwrap_or(0) } else { 0 }),
    );
    bound_result(&mut result)?;
    Ok(result)
}

/// The scan patterns of one lookup (`sourceLookup` in `source-lookup.ts`).
fn patterns_for(workspace: &ToolWorkspace, input: &Input<'_>, path: Option<&str>) -> Option<Vec<String>> {
    let own = |list: &[&str]| Some(list.iter().map(|pattern| (*pattern).to_owned()).collect::<Vec<_>>());
    if input.kind == Some("event") && input.include_references {
        return own(&[
            "events/**/*.txt",
            "common/national_focus/**/*.txt",
            "common/continuous_focus/**/*.txt",
            "common/decisions/**/*.txt",
            "common/ideas/**/*.txt",
            "common/technologies/**/*.txt",
            "common/scripted_effects/**/*.txt",
            "common/scripted_triggers/**/*.txt",
            "common/scripted_guis/**/*.txt",
            "common/on_actions/**/*.txt",
        ]);
    }
    if let Some(path) = path {
        return locate_patterns(workspace, path);
    }
    if input.include_references {
        return None;
    }
    match input.kind {
        Some("event") => own(&["events/**/*.txt"]),
        Some("scripted_effect") => own(&["common/scripted_effects/**/*.txt"]),
        Some("scripted_trigger") => own(&["common/scripted_triggers/**/*.txt"]),
        _ => None,
    }
}

/// `hoi4.source_lookup`.
pub fn source_lookup(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let input = Input {
        args,
        kind: arg_str(args, "kind"),
        include_references: arg_bool(args, "includeReferences", true),
        max_lines: arg_u64(args, "maxLines", 30) as usize,
    };
    let path = arg_str(args, "path");
    let line = args.get("line").and_then(Value::as_u64);
    let patterns = patterns_for(workspace, &input, path);
    let data = match (path, line) {
        (Some(path), Some(line)) => {
            let compiled = match &patterns {
                Some(list) => list.clone(),
                None => crate::scan::default_patterns(workspace),
            };
            let compiled = Patterns::compile(&compiled).map_err(|e| ToolError::new(e.code, e.message))?;
            let index =
                SymbolIndex::build(roots(workspace, &SOURCE_ROOT_KINDS), &compiled, limits(workspace)).map_err(|e| ToolError::new(e.code, e.message))?;
            let (revision, _) = hoi4_engine::source_lookup::revision(&index).map_err(|e| ToolError::new(e.code, e.message))?;
            let column = args.get("column").and_then(Value::as_u64).map(|column| column as usize);
            let location = locate_source(&index, path, line as usize, column)?;
            json!({
                "sourceScope": "source_location",
                "revision": revision,
                "complete": index.complete,
                "skippedSourceCount": index.skipped_source_count,
                "definitionCount": 0,
                "definitionsTruncated": false,
                "referencesIncluded": false,
                "referenceCount": 0,
                "referencesTruncated": false,
                "referencesComplete": false,
                "unresolvedReferenceCount": 0,
                "location": location,
                "definitions": [],
                "references": [],
            })
        }
        _ => {
            let Some(symbol) = arg_str(args, "symbol") else {
                return Err(ToolError::new("SOURCE_LOOKUP_TARGET_REQUIRED", "Provide a symbol, or path and line"));
            };
            Value::Object(lookup_from_engine(workspace, &input, symbol, patterns)?)
        }
    };
    Ok(envelope(&workspace.id, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> ToolWorkspace {
        serde_json::from_value(json!({
            "id": "w", "name": "W", "modRoot": "/m", "artifactRoot": "/a", "cacheRoot": "/c", "writeEnabled": true,
            "workspaceIdentity": "i", "ownerIdentity": "o",
            "roots": [{ "kind": "mod", "path": "/m", "loadOrder": 1, "replacePaths": [] }]
        }))
        .unwrap()
    }

    #[test]
    fn narrows_a_scan_to_the_folder_family_of_the_path() {
        let workspace = workspace();
        assert_eq!(locate_patterns(&workspace, "events/a.txt"), Some(vec!["events/**/*.txt".to_owned()]));
        assert_eq!(locate_patterns(&workspace, "mod:events/a.txt"), Some(vec!["events/**/*.txt".to_owned()]));
        assert_eq!(locate_patterns(&workspace, "a.txt"), Some(vec!["*.txt".to_owned()]));
        assert_eq!(locate_patterns(&workspace, "events/*.txt"), None);
        assert_eq!(locate_patterns(&workspace, "../x/a.txt"), None);
        assert_eq!(locate_patterns(&workspace, "events/noext"), None);
    }

    fn document() -> Document {
        Document::parse(b"focus_tree = {\n\tid = tree\n\tfocus = {\n\t\tid = a\n\t\tcost = 5\n\t}\n\tfocus = {\n\t\tid = b\n\t}\n}\n")
    }

    #[test]
    fn navigates_repeated_keys_by_occurrence_and_refuses_an_ambiguous_one() {
        let document = document();
        let Node::Assignment(tree) = &document.root.entries[0] else { panic!("tree") };
        let options = NavigateOptions { structure: false, max_children: 20, child_offset: 0, max_lines: 30, from_line: None, from_column: None };
        let second = navigate(&document, (tree.start, tree.end), &[json!({ "key": "focus", "occurrence": 1 })], &options).unwrap();
        assert_eq!(second.navigation["startLine"], 7);
        assert!(second.read.text.contains("id = b"));
        let ambiguous = navigate(&document, (tree.start, tree.end), &[json!({ "key": "focus" })], &options).unwrap_err();
        assert_eq!(ambiguous.code, "SOURCE_PATH_AMBIGUOUS");
        let unknown = navigate(&document, (tree.start, tree.end), &[json!({ "key": "nope" })], &options).unwrap_err();
        assert_eq!(unknown.code, "SOURCE_PATH_UNKNOWN");
        let scalar = navigate(&document, (tree.start, tree.end), &[json!({ "key": "id" }), json!({ "key": "x" })], &options).unwrap_err();
        assert_eq!(scalar.code, "SOURCE_PATH_NOT_BLOCK");
    }

    #[test]
    fn the_structure_view_lists_children_with_their_occurrence() {
        let document = document();
        let Node::Assignment(tree) = &document.root.entries[0] else { panic!("tree") };
        let options = NavigateOptions { structure: true, max_children: 2, child_offset: 0, max_lines: 30, from_line: None, from_column: None };
        let view = navigate(&document, (tree.start, tree.end), &[], &options).unwrap();
        let children = view.navigation["children"].as_array().unwrap();
        assert_eq!(children.len(), 2);
        assert_eq!(children[1]["key"], "focus");
        assert_eq!(children[1]["occurrence"], 0);
        assert_eq!(view.navigation["nextChildOffset"], 2);
        let past = NavigateOptions { child_offset: 9, ..options };
        assert_eq!(navigate(&document, (tree.start, tree.end), &[], &past).unwrap_err().code, "SOURCE_CHILD_OFFSET_OUTSIDE_SELECTION");
    }
}
