//! The placement of an oob edit in the file, and the checks that it touched nothing else.

use std::collections::BTreeSet;

use serde_json::json;

use super::check::{fact_checks, input_shape, target_of};
use super::render::{self, Node};
use super::{DivisionSelect, Facts, Kind, OobPlan, OobWriteInput, Operation};
use crate::idea::remove_edit;
use crate::source::{
    Block, Decoded, Entry, Replacement, Source, WriteResult, apply_replacements, assignments, blank, block_of, fail, key_of, line_indent, line_start, scalar_of,
};

/// The plan that creates a new `history/units` file holding one new block.
pub fn plan_new_oob_file(path: &str, input: &OobWriteInput, facts: &Facts) -> WriteResult<OobPlan> {
    if input.operation != Operation::Add {
        return fail("OOB_WRITE_FILE_NOT_FOUND", format!("{path} does not exist, and only add can create a file"), json!({}));
    }
    plan_oob_write(b"", path, input, facts)
}

fn scalar_child(block: &super::super::source::Block<'_>, key: &str) -> Option<String> {
    assignments(block, Some(key)).first().and_then(|entry| scalar_of(entry)).map(|v| v.into_owned())
}

/// The top-level blocks with `key`.
fn top<'b, 't>(source: &'b Source<'t>, key: &str) -> Vec<&'b Entry<'t>> {
    assignments(&source.document.root, Some(key)).into_iter().filter(|e| block_of(e).is_some()).collect()
}

/// The `key` blocks inside the top-level `container` blocks, with the container of each.
fn children<'b, 't>(source: &'b Source<'t>, container: &str, key: &str) -> Vec<(&'b Entry<'t>, &'b Entry<'t>)> {
    let mut found = Vec::new();
    for holder in top(source, container) {
        let block = block_of(holder).expect("filtered to blocks");
        for child in assignments(block, Some(key)) {
            if block_of(child).is_some() {
                found.push((holder, child));
            }
        }
    }
    found
}

fn indent_unit(source: &Source<'_>) -> String {
    for entry in source.document.root.assignments() {
        let Some(block) = block_of(entry) else { continue };
        let Some(first) = block.assignments().next() else { continue };
        let outer = line_indent(source.bytes(), source.entry_range(entry).start);
        let inner = line_indent(source.bytes(), source.entry_range(first).start);
        if inner.len() > outer.len() && inner.starts_with(&outer) && source.line_of_key(first) > source.line_of_key(entry) {
            return inner[outer.len()..].to_string();
        }
    }
    "\t".to_string()
}

/// The entries the edit must leave alone: each top-level entry, and each child of `units` and
/// `air_wings`, with where it starts.
fn leaves(source: &Source<'_>) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut push = |entry: &Entry<'_>| {
        let range = source.entry_range(entry);
        out.push((range.start, source.text()[range].to_string()));
    };
    for entry in source.document.root.assignments() {
        match (entry.key.value.as_ref(), block_of(entry)) {
            ("units" | "air_wings", Some(block)) => block.assignments().for_each(&mut push),
            _ => push(entry),
        }
    }
    out
}

fn layout(message: impl Into<String>, details: serde_json::Value) -> crate::source::WriteError {
    crate::source::WriteError::new("OOB_WRITE_LAYOUT_UNSUPPORTED", message, details)
}

/// After the line that `end` is on: the offset where the next line starts, and whether the text
/// ends without a line break there (so one is needed first).
fn after_line(source: &Source<'_>, end: usize) -> (usize, bool) {
    let bytes = source.bytes();
    match bytes[end..].iter().position(|&b| b == b'\n') {
        Some(at) => (end + at + 1, false),
        None => (bytes.len(), true),
    }
}

/// An edit that puts `node` as the last thing of `container`, or right after `anchor` in it.
fn insert_in(source: &Source<'_>, container: &Entry<'_>, anchor: Option<&Entry<'_>>, node: &Node, unit: &str) -> WriteResult<Replacement> {
    let bytes = source.bytes();
    let newline = source.newline();
    let block = block_of(container).expect("a container is a block");
    let Some(close) = source.close_range(block) else {
        return Err(layout(format!("The {} block has no closing brace", container.key.value), json!({})));
    };
    let first = block.assignments().next();
    let indent = match first.or(anchor) {
        Some(child) => line_indent(bytes, source.entry_range(child).start),
        None => format!("{}{unit}", line_indent(bytes, source.entry_range(container).start)),
    };
    let close_line = line_start(bytes, close.start);
    let at = match anchor {
        Some(anchor) => {
            let (at, _) = after_line(source, anchor.end() as usize);
            if at > close.start {
                return Err(layout(
                    format!("The closing brace of {} shares a line with its last entry", container.key.value),
                    json!({ "line": source.line_of(close.start) }),
                ));
            }
            at
        }
        None => {
            if !blank(&bytes[close_line..close.start]) {
                return Err(layout(
                    format!("The closing brace of {} shares its line with other text, so the new block has no line to go on", container.key.value),
                    json!({ "line": source.line_of(close.start) }),
                ));
            }
            close_line
        }
    };
    Ok(Replacement { start: at, end: at, text: render::render(std::slice::from_ref(node), &indent, unit, newline), description: String::new() })
}

/// Where a new top-level block goes.
enum Top<'b, 't> {
    After(&'b Entry<'t>),
    Before(&'b Entry<'t>),
    End,
}

fn insert_top(source: &Source<'_>, place: Top<'_, '_>, node: &Node, unit: &str) -> Replacement {
    let bytes = source.bytes();
    let newline = source.newline();
    let text = |indent: &str| render::render(std::slice::from_ref(node), indent, unit, newline);
    let description = String::new();
    match place {
        Top::After(anchor) => {
            let indent = line_indent(bytes, source.entry_range(anchor).start);
            let (at, needs_break) = after_line(source, anchor.end() as usize);
            let lead = if needs_break { newline } else { "" };
            Replacement { start: at, end: at, text: format!("{lead}{}", text(&indent)), description }
        }
        Top::Before(next) => {
            let at = line_start(bytes, source.entry_range(next).start);
            Replacement { start: at, end: at, text: format!("{}{newline}", text("")), description }
        }
        Top::End => {
            let at = bytes.len();
            let content = !blank_text(bytes);
            let mut lead = String::new();
            if content {
                if !bytes.ends_with(b"\n") {
                    lead.push_str(newline);
                }
                let tail_blank = {
                    let before = if bytes.ends_with(b"\n") { &bytes[..bytes.len() - 1] } else { bytes };
                    let start = before.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
                    bytes.ends_with(b"\n") && blank(&before[start..]) && !before.is_empty()
                        || before.ends_with(b"\r") && blank(&before[start..before.len() - 1])
                };
                if !tail_blank {
                    lead.push_str(newline);
                }
            }
            Replacement { start: at, end: at, text: format!("{lead}{}", text("")), description }
        }
    }
}

fn blank_text(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

/// The keys each kind of block can hold when this writer renders it, as paths from the block;
/// `*` stands for any key (a sub-unit, an equipment or an air base). A replace rewrites the whole
/// block, so an old block with any other key (`priority`, `is_locked`, `override_model`,
/// `creator` and others the game knows) is refused instead of losing that key.
fn writable_paths(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::DivisionTemplate => &["name", "division_names_group", "regiments.*.x", "regiments.*.y", "support.*.x", "support.*.y"],
        Kind::Division => &[
            "division_name.is_name_ordered",
            "division_name.name_order",
            "location",
            "division_template",
            "start_experience_factor",
            "start_equipment_factor",
            "force_equipment_variants.*.owner",
            "force_equipment_variants.*.amount",
            "force_equipment_variants.*.version_name",
        ],
        Kind::Fleet => &[
            "name",
            "naval_base",
            "task_force.name",
            "task_force.location",
            "task_force.ship.name",
            "task_force.ship.definition",
            "task_force.ship.pride_of_the_fleet",
            "task_force.ship.equipment.*.owner",
            "task_force.ship.equipment.*.amount",
            "task_force.ship.equipment.*.version_name",
        ],
        Kind::AirWings => &["*.owner", "*.amount", "*.version_name"],
    }
}

/// Whether `path` is one of `patterns` (a scalar) or leads into one (a block).
fn path_is_writable(path: &[String], patterns: &[&str], is_block: bool) -> bool {
    patterns.iter().any(|pattern| {
        let parts: Vec<&str> = pattern.split('.').collect();
        let fits = |len: usize| path.iter().zip(&parts[..len]).all(|(key, part)| *part == "*" || part == key);
        if is_block { parts.len() > path.len() && fits(path.len()) } else { parts.len() == path.len() && fits(path.len()) }
    })
}

/// The first key of the old block that a replace could not write back, with its line.
fn unwritable_key(entry: &Entry<'_>, patterns: &[&str]) -> Option<(String, u32)> {
    fn walk(block: &Block<'_>, path: &mut Vec<String>, patterns: &[&str]) -> Option<(String, u32)> {
        for child in assignments(block, None) {
            path.push(key_of(child));
            let inner = block_of(child);
            let found = if !path_is_writable(path, patterns, inner.is_some()) {
                Some((path.join("."), child.key.line))
            } else {
                inner.and_then(|inner| walk(inner, path, patterns))
            };
            path.pop();
            if found.is_some() {
                return found;
            }
        }
        None
    }
    walk(block_of(entry)?, &mut Vec::new(), patterns)
}

/// Refuses a replace that would drop a key of the old block the writer cannot represent.
fn check_replace(entry: &Entry<'_>, kind: Kind, what: &str) -> WriteResult<()> {
    match unwritable_key(entry, writable_paths(kind)) {
        None => Ok(()),
        Some((key, line)) => Err(layout(
            format!(
                "{what} holds `{key}` (line {line}), which this writer cannot write back, so a replace would delete it; edit the block by hand, or remove and add it"
            ),
            json!({ "key": key, "line": line }),
        )),
    }
}

fn replace_entry(source: &Source<'_>, entry: &Entry<'_>, node: &Node, unit: &str, description: String) -> Replacement {
    let range = source.entry_range(entry);
    let indent = line_indent(source.bytes(), range.start);
    let newline = source.newline();
    let rendered = render::render(std::slice::from_ref(node), &indent, unit, newline);
    let text = rendered[indent.len()..].strip_suffix(newline).unwrap_or(&rendered[indent.len()..]).to_string();
    Replacement { start: range.start, end: range.end, text, description }
}

fn selector_text(select: &DivisionSelect) -> String {
    match select.name_order {
        Some(order) => format!("{}@{}#{order}", select.template, select.location),
        None => format!("{}@{}", select.template, select.location),
    }
}

fn matching_divisions<'b, 't>(source: &'b Source<'t>, select: &DivisionSelect) -> Vec<(&'b Entry<'t>, &'b Entry<'t>)> {
    children(source, "units", "division")
        .into_iter()
        .filter(|(_, division)| {
            let block = block_of(division).expect("filtered");
            scalar_child(block, "division_template").as_deref() == Some(select.template.as_str())
                && scalar_child(block, "location") == Some(select.location.to_string())
                && select.name_order.is_none_or(|order| {
                    assignments(block, Some("division_name")).first().and_then(|n| block_of(n)).and_then(|n| scalar_child(n, "name_order"))
                        == Some(order.to_string())
                })
        })
        .collect()
}

fn lines_of(found: &[(&Entry<'_>, &Entry<'_>)]) -> Vec<u32> {
    found.iter().map(|(_, e)| e.key.line).collect()
}

struct Edit {
    id: String,
    edit: Replacement,
    skip: Option<usize>,
}

fn not_found(what: &str, id: &str, in_country: bool) -> crate::source::WriteError {
    crate::source::WriteError::new(
        "OOB_WRITE_NOT_FOUND",
        if in_country {
            format!("{what} {id} is not in this file; the country's other oob files define it")
        } else {
            format!("{what} {id} is not defined in this file")
        },
        json!({ "id": id, "inOtherFile": in_country }),
    )
}

fn ambiguous(what: &str, id: &str, lines: Vec<u32>) -> crate::source::WriteError {
    crate::source::WriteError::new(
        "OOB_WRITE_SELECTOR_AMBIGUOUS",
        format!("{what} {id} matches {} blocks of this file; a block must be found exactly", lines.len()),
        json!({ "id": id, "lines": lines }),
    )
}

fn duplicate(what: &str, id: &str, line: u32) -> crate::source::WriteError {
    crate::source::WriteError::new("OOB_WRITE_DUPLICATE", format!("{what} {id} is already defined; use replace"), json!({ "id": id, "line": line }))
}

fn plan_template(source: &Source<'_>, input: &OobWriteInput, facts: &Facts, unit: &str) -> WriteResult<Edit> {
    let name = target_of(input)?;
    let all = top(source, "division_template");
    let found: Vec<&Entry> = all.into_iter().filter(|e| scalar_child(block_of(e).expect("block"), "name").as_deref() == Some(name.as_str())).collect();
    let elsewhere = facts.templates.as_ref().is_some_and(|t| t.contains(&name));
    match input.operation {
        Operation::Add => {
            if let Some(first) = found.first() {
                return Err(duplicate("The division template", &name, first.key.line));
            }
            if elsewhere {
                return fail(
                    "OOB_WRITE_TEMPLATE_DUPLICATE",
                    format!("The country already defines the division template {name} in another oob file"),
                    json!({ "template": name }),
                );
            }
            let node = render::template(input.template.as_ref().expect("checked by input_shape"));
            let last = top(source, "division_template").pop();
            let place = match (last, top(source, "units").first().copied()) {
                (Some(last), _) => Top::After(last),
                (None, Some(units)) => Top::Before(units),
                (None, None) => Top::End,
            };
            let mut edit = insert_top(source, place, &node, unit);
            edit.description = format!("add the division template {name}");
            Ok(Edit { id: name, edit, skip: None })
        }
        Operation::Replace | Operation::Remove => {
            let [entry] = found.as_slice() else {
                return Err(if found.is_empty() {
                    not_found("The division template", &name, elsewhere)
                } else {
                    ambiguous("The division template", &name, found.iter().map(|e| e.key.line).collect())
                });
            };
            let range = source.entry_range(entry);
            if input.operation == Operation::Replace {
                check_replace(entry, Kind::DivisionTemplate, &format!("The division template {name}"))?;
                let node = render::template(input.template.as_ref().expect("checked by input_shape"));
                return Ok(Edit {
                    id: name.clone(),
                    edit: replace_entry(source, entry, &node, unit, format!("replace the division template {name}")),
                    skip: Some(range.start),
                });
            }
            let users: Vec<u32> = children(source, "units", "division")
                .into_iter()
                .filter(|(_, d)| scalar_child(block_of(d).expect("block"), "division_template").as_deref() == Some(name.as_str()))
                .map(|(_, d)| d.key.line)
                .collect();
            if !users.is_empty() || !facts.template_users.is_empty() {
                return fail(
                    "OOB_WRITE_TEMPLATE_IN_USE",
                    format!(
                        "The division template {name} is still used by {} division(s); remove or change them first",
                        users.len() + facts.template_users.len()
                    ),
                    json!({ "template": name, "lines": users, "files": facts.template_users }),
                );
            }
            Ok(Edit { id: name.clone(), edit: remove_edit(source, &name, range.start, range.end, true), skip: Some(range.start) })
        }
    }
}

fn plan_division(source: &Source<'_>, input: &OobWriteInput, unit: &str) -> WriteResult<Edit> {
    if input.operation == Operation::Add {
        let division = input.division.as_ref().expect("checked by input_shape");
        let id = selector_text(&DivisionSelect { template: division.template.clone(), location: division.location, name_order: division.name_order });
        let node = render::division(division);
        let holders = top(source, "units");
        let mut edit = match holders.as_slice() {
            [] => insert_top(source, Top::End, &render::wrapper("units", node), unit),
            [holder] => {
                let anchor = children(source, "units", "division").pop().map(|(_, d)| d);
                insert_in(source, holder, anchor, &node, unit)?
            }
            many => {
                return Err(layout(
                    format!("The file has {} units blocks, so a new division has no single place", many.len()),
                    json!({ "blocks": many.len() }),
                ));
            }
        };
        edit.description = format!("add the division {id}");
        return Ok(Edit { id, edit, skip: None });
    }
    let select = input.select.as_ref().expect("checked by input_shape");
    let id = selector_text(select);
    let found = matching_divisions(source, select);
    let [(_, entry)] = found.as_slice() else {
        return Err(if found.is_empty() { not_found("The division", &id, false) } else { ambiguous("The division", &id, lines_of(&found)) });
    };
    let range = source.entry_range(entry);
    if input.operation == Operation::Replace {
        check_replace(entry, Kind::Division, &format!("The division {id}"))?;
        let node = render::division(input.division.as_ref().expect("checked by input_shape"));
        return Ok(Edit { id: id.clone(), edit: replace_entry(source, entry, &node, unit, format!("replace the division {id}")), skip: Some(range.start) });
    }
    Ok(Edit { id: id.clone(), edit: remove_edit(source, &id, range.start, range.end, false), skip: Some(range.start) })
}

fn plan_fleet(source: &Source<'_>, input: &OobWriteInput, unit: &str) -> WriteResult<Edit> {
    let name = target_of(input)?;
    let found: Vec<(&Entry, &Entry)> = children(source, "units", "fleet")
        .into_iter()
        .filter(|(_, f)| scalar_child(block_of(f).expect("block"), "name").as_deref() == Some(name.as_str()))
        .collect();
    match input.operation {
        Operation::Add => {
            if let Some((_, first)) = found.first() {
                return Err(duplicate("The fleet", &name, first.key.line));
            }
            let node = render::fleet(input.fleet.as_ref().expect("checked by input_shape"));
            let holders = top(source, "units");
            let mut edit = match holders.as_slice() {
                [] => insert_top(source, Top::End, &render::wrapper("units", node), unit),
                [holder] => {
                    let anchor = children(source, "units", "fleet").pop().map(|(_, f)| f);
                    insert_in(source, holder, anchor, &node, unit)?
                }
                many => {
                    return Err(layout(
                        format!("The file has {} units blocks, so a new fleet has no single place", many.len()),
                        json!({ "blocks": many.len() }),
                    ));
                }
            };
            edit.description = format!("add the fleet {name}");
            Ok(Edit { id: name, edit, skip: None })
        }
        Operation::Replace | Operation::Remove => {
            let [(_, entry)] = found.as_slice() else {
                return Err(if found.is_empty() { not_found("The fleet", &name, false) } else { ambiguous("The fleet", &name, lines_of(&found)) });
            };
            let range = source.entry_range(entry);
            if input.operation == Operation::Replace {
                check_replace(entry, Kind::Fleet, &format!("The fleet {name}"))?;
                let node = render::fleet(input.fleet.as_ref().expect("checked by input_shape"));
                return Ok(Edit {
                    id: name.clone(),
                    edit: replace_entry(source, entry, &node, unit, format!("replace the fleet {name}")),
                    skip: Some(range.start),
                });
            }
            Ok(Edit { id: name.clone(), edit: remove_edit(source, &name, range.start, range.end, false), skip: Some(range.start) })
        }
    }
}

fn plan_air_wings(source: &Source<'_>, input: &OobWriteInput, unit: &str) -> WriteResult<Edit> {
    let key = target_of(input)?;
    let holders = top(source, "air_wings");
    let found: Vec<(&Entry, &Entry)> = holders
        .iter()
        .flat_map(|holder| {
            assignments(block_of(holder).expect("block"), Some(key.as_str())).into_iter().filter(|c| block_of(c).is_some()).map(move |c| (*holder, c))
        })
        .collect();
    match input.operation {
        Operation::Add => {
            if let Some((_, first)) = found.first() {
                return Err(duplicate("The air wings of", &key, first.key.line));
            }
            let node = render::air_wings(input.air_wings.as_ref().expect("checked by input_shape"));
            let mut edit = match holders.as_slice() {
                [] => insert_top(source, Top::End, &render::wrapper("air_wings", node), unit),
                [holder] => {
                    let anchor = block_of(holder).and_then(|b| b.assignments().filter(|c| block_of(c).is_some()).last());
                    insert_in(source, holder, anchor, &node, unit)?
                }
                many => {
                    return Err(layout(
                        format!("The file has {} air_wings blocks, so new air wings have no single place", many.len()),
                        json!({ "blocks": many.len() }),
                    ));
                }
            };
            edit.description = format!("add the air wings of {key}");
            Ok(Edit { id: key, edit, skip: None })
        }
        Operation::Replace | Operation::Remove => {
            let [(_, entry)] = found.as_slice() else {
                return Err(if found.is_empty() { not_found("The air wings of", &key, false) } else { ambiguous("The air wings of", &key, lines_of(&found)) });
            };
            let range = source.entry_range(entry);
            if input.operation == Operation::Replace {
                check_replace(entry, Kind::AirWings, &format!("The air wings of {key}"))?;
                let node = render::air_wings(input.air_wings.as_ref().expect("checked by input_shape"));
                return Ok(Edit {
                    id: key.clone(),
                    edit: replace_entry(source, entry, &node, unit, format!("replace the air wings of {key}")),
                    skip: Some(range.start),
                });
            }
            Ok(Edit { id: key.clone(), edit: remove_edit(source, &key, range.start, range.end, false), skip: Some(range.start) })
        }
    }
}

/// The edit of one oob block of an existing file.
pub fn plan_oob_write(bytes: &[u8], path: &str, input: &OobWriteInput, facts: &Facts) -> WriteResult<OobPlan> {
    input_shape(input)?;
    let decoded = Decoded::new(bytes);
    let source = Source::new(&decoded, path);
    if source.has_blocking() {
        return fail(
            "OOB_WRITE_SOURCE_INVALID",
            "The source has syntax errors and cannot be edited safely",
            json!({ "path": path, "diagnosticCodes": source.diagnostic_codes() }),
        );
    }
    let mut templates: BTreeSet<String> = facts.templates.clone().unwrap_or_default();
    for entry in top(&source, "division_template") {
        if let Some(name) = scalar_child(block_of(entry).expect("block"), "name") {
            templates.insert(name);
        }
    }
    let (width, warnings) = fact_checks(input, facts, &templates)?;
    let unit = indent_unit(&source);
    let Edit { id, edit, skip } = match input.kind {
        Kind::DivisionTemplate => plan_template(&source, input, facts, &unit)?,
        Kind::Division => plan_division(&source, input, &unit)?,
        Kind::Fleet => plan_fleet(&source, input, &unit)?,
        Kind::AirWings => plan_air_wings(&source, input, &unit)?,
    };
    let (after_text, new_bytes) = apply_replacements(&source, std::slice::from_ref(&edit))?;
    let written_decoded = Decoded::new(&new_bytes);
    let written = Source::new(&written_decoded, path);
    if written.has_blocking() {
        return fail("OOB_WRITE_RESULT_INVALID", "The edit would leave the file with syntax errors", json!({ "diagnosticCodes": written.diagnostic_codes() }));
    }
    let mut after = leaves(&written);
    let mut untouched = 0;
    for (start, text) in leaves(&source) {
        if Some(start) == skip {
            continue;
        }
        match after.iter().position(|(_, t)| *t == text) {
            Some(at) => {
                after.swap_remove(at);
                untouched += 1;
            }
            None => return fail("OOB_WRITE_RESULT_INVALID", "The edit would change a block it must not touch", json!({ "line": source.line_of(start) })),
        }
    }
    if written.text() != after_text {
        return fail("OOB_WRITE_RESULT_INVALID", "The written file does not match the planned edit", json!({}));
    }
    Ok(OobPlan {
        operation: input.operation,
        kind: input.kind,
        id,
        path: path.to_string(),
        bytes: new_bytes,
        edit,
        untouched_definitions: untouched,
        template: width,
        warnings,
    })
}
