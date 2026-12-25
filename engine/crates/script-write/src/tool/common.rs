//! `tool.common_write`: add, replace or remove one definition of a descriptor-driven
//! `common/<folder>` file (balance of power, AI strategy, AI strategy plan, on_action).
//!
//! Ported from `src/hoi4_agent_tools/common-write/write-operations.ts` (`holders`, `targetFile`,
//! `computeCommonWrite`, `previewCommonWrite`, `prepareCommonWrite`, `completeCommonWrite`),
//! `limits.ts`, `paths.ts` and `documented-lists.ts`, commit `b55a8aad`.
//!
//! Difference from the TypeScript: the two documented name lists are read from the installed
//! game's `common/ai_strategy/_documentation.md` and `common/on_actions/_documentation.md`
//! directly, with the same parse, instead of through the reference index's `game_doc` sections.

use std::fs;
use std::path::Path;

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read, utf16_prefix};
use super::{flag, malformed, parse_request, plan_input, preview_diff, same_bytes, text};
use crate::common::{self, CommonWriteInput};
use crate::source::{WriteResult, fail};

const SPEC: Spec = Spec {
    operation_kind: "common-changes",
    check_slug: "common",
    noun: "definition file",
    preview_code: "COMMON_WRITE_PREVIEW",
    applied_code: "COMMON_WRITE_APPLIED",
    unchanged_code: "COMMON_WRITE_UNCHANGED",
    blocked_code: "COMMON_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

const MAX_FINDINGS: usize = 50;
const MAX_DIAGNOSTICS: usize = 20;
const MAX_NAME_LENGTH: usize = 256;
const MAX_MESSAGE_LENGTH: usize = 1_024;

fn folder_of(kind: &str) -> &'static str {
    match kind {
        "bop" => "common/bop/",
        "ai_strategy" => "common/ai_strategy/",
        "ai_strategy_plan" => "common/ai_strategy_plans/",
        _ => "common/on_actions/",
    }
}

fn is_plain_segment(part: &str) -> bool {
    if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) {
        return false;
    }
    if part.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\\')) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || ((stem.starts_with("com") || stem.starts_with("lpt")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    !reserved
}

/// The strategy tokens and on_action names the installed game documents (`parseDocumentedLists`).
fn documented_lists(workspace: &ToolWorkspace) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let Some(root) = workspace.game_root.as_deref() else { return (None, None) };
    let read_lines = |relative: &str| -> Vec<String> {
        fs::read(Path::new(root).join(relative))
            .map(|bytes| String::from_utf8_lossy(&bytes).split('\n').map(|line| line.trim_end_matches('\r').to_owned()).collect())
            .unwrap_or_default()
    };
    let bullet = |line: &str| -> Option<String> {
        let rest = line.trim_start();
        let rest = rest.strip_prefix('-').or_else(|| rest.strip_prefix('*'))?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let rest = rest.trim_start().strip_prefix('`')?;
        let name: String = rest.chars().take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_').collect();
        let valid = name.chars().next().is_some_and(|c| c.is_ascii_lowercase());
        (valid && rest[name.len()..].starts_with('`') || valid).then_some(name)
    };
    let mut tokens: Vec<String> = Vec::new();
    let mut in_list = false;
    for line in read_lines("common/ai_strategy/_documentation.md") {
        let trimmed = line.trim_end();
        let heading =
            trimmed.strip_prefix("##").is_some_and(|rest| rest.trim().eq_ignore_ascii_case("List of available strategy tokens") && !rest.starts_with('#'));
        let is_any_heading = (line.starts_with("# ") || line.starts_with("## ")) && !line.starts_with("###");
        if heading {
            in_list = true;
        } else if is_any_heading {
            in_list = false;
        } else if in_list
            && let Some(name) = bullet(&line)
            && !tokens.contains(&name)
        {
            tokens.push(name);
        }
    }
    let mut names: Vec<String> = Vec::new();
    for line in read_lines("common/on_actions/_documentation.md") {
        if let Some(name) = bullet(&line)
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    tokens.sort();
    names.sort();
    (if tokens.is_empty() { None } else { Some(tokens) }, if names.is_empty() { None } else { Some(names) })
}

struct Holders<'a> {
    holding: Vec<&'a ScannedFile>,
    unreadable: Vec<String>,
}

fn holders<'a>(files: &[&'a ScannedFile], kind: &str, id: &str) -> WriteResult<Holders<'a>> {
    let mut found = Holders { holding: Vec::new(), unreadable: Vec::new() };
    for file in files {
        let input: CommonWriteInput =
            serde_json::from_value(json!({ "kind": kind, "operation": "remove", "id": id })).map_err(|error| malformed("common", error))?;
        let content = read(file)?;
        match common::plan_common_write(&content.bytes, &file.relative, &input, false) {
            Ok(_) => found.holding.push(file),
            Err(error) if error.code == "COMMON_WRITE_NOT_FOUND" => {}
            Err(error) if error.code == "COMMON_WRITE_DUPLICATE_ID" => found.holding.push(file),
            Err(_) => found.unreadable.push(file.relative.clone()),
        }
    }
    Ok(found)
}

enum Target<'a> {
    File(&'a ScannedFile),
    New(String),
}

fn listed(files: &[&ScannedFile]) -> Vec<String> {
    files.iter().take(20).map(|file| file.relative.clone()).collect()
}

fn target<'a>(arguments: &Map<String, Value>, files: &[&'a ScannedFile]) -> WriteResult<Target<'a>> {
    let kind = text(arguments, "kind").unwrap_or_default();
    let operation = text(arguments, "operation").unwrap_or_default();
    let id = text(arguments, "id").unwrap_or_default();
    let folder = folder_of(kind);
    let names = listed(files);
    if flag(arguments, "createFile") && operation != "add" {
        return fail("COMMON_WRITE_FILE_UNEXPECTED", "createFile applies to add only", json!({}));
    }
    let searched = if operation == "add" && kind != "on_action" { Some(holders(files, kind, id)?) } else { None };
    if let Some(searched) = &searched {
        if !searched.unreadable.is_empty() {
            return fail(
                "COMMON_WRITE_FILES_UNREADABLE",
                format!(
                    "{} {folder} file(s) of the mod could not be read, so the add cannot tell whether {id} is already defined; fix them first",
                    searched.unreadable.len()
                ),
                json!({ "id": id, "unreadable": searched.unreadable.iter().take(20).collect::<Vec<_>>() }),
            );
        }
        if let Some(first) = searched.holding.first() {
            return fail("COMMON_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first.relative }));
        }
    }
    if let Some(file) = text(arguments, "file") {
        let wanted = normalized(file);
        if let Some(found) = files.iter().copied().find(|candidate| normalized(&candidate.relative) == wanted) {
            if flag(arguments, "createFile") {
                return fail(
                    "COMMON_WRITE_FILE_EXISTS",
                    format!("{} already exists; drop createFile to add to it", found.relative),
                    json!({ "file": found.relative }),
                );
            }
            return Ok(Target::File(found));
        }
        if operation != "add" || !flag(arguments, "createFile") {
            let hint = if operation == "add" { "; pass createFile: true to create it" } else { "" };
            return fail("COMMON_WRITE_FILE_NOT_FOUND", format!("{file} is not a {folder} file of the mod{hint}"), json!({ "file": file, "files": names }));
        }
        let path = file.replace('\\', "/");
        let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
        if !normalized(&path).starts_with(folder) || !path.to_lowercase().ends_with(".txt") || !path.split('/').all(is_plain_segment) {
            return fail(
                "COMMON_WRITE_FILE_INVALID",
                format!("{file} is not a plain .txt path under {folder}, so a new file cannot go there"),
                json!({ "file": file }),
            );
        }
        return Ok(Target::New(path));
    }
    let found = match searched {
        Some(found) => found,
        None => holders(files, kind, id)?,
    };
    let Holders { holding, unreadable } = found;
    if operation == "add" {
        if flag(arguments, "createFile") {
            return fail("COMMON_WRITE_FILE_REQUIRED", "createFile needs file, the path of the new file", json!({ "files": names }));
        }
        if !holding.is_empty() && kind != "on_action" {
            return fail("COMMON_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": holding[0].relative }));
        }
        let choices: Vec<&ScannedFile> = if holding.is_empty() { files.to_vec() } else { holding };
        if choices.len() == 1 {
            return Ok(Target::File(choices[0]));
        }
        let message = if choices.is_empty() {
            format!("The mod has no {folder} file; name a new one with file and createFile: true")
        } else {
            format!("{} files of the mod could hold {id}; name one with file", choices.len())
        };
        return fail("COMMON_WRITE_FILE_REQUIRED", message, json!({ "files": listed(&choices) }));
    }
    if holding.is_empty() {
        let suffix = if unreadable.is_empty() { String::new() } else { format!("; {} file(s) could not be searched", unreadable.len()) };
        let mut details = json!({ "id": id, "files": names });
        if !unreadable.is_empty() {
            details["unreadable"] = json!(unreadable);
        }
        return fail("COMMON_WRITE_NOT_FOUND", format!("{id} is not defined in a {folder} file of the mod{suffix}"), details);
    }
    if holding.len() > 1 {
        return fail(
            "COMMON_WRITE_FILE_REQUIRED",
            format!("{id} is defined in {} files; name one with file", holding.len()),
            json!({ "files": holding.iter().map(|file| file.relative.clone()).collect::<Vec<_>>() }),
        );
    }
    Ok(Target::File(holding[0]))
}

fn cap_list(items: &[String], limit: usize) -> (Vec<String>, usize) {
    (items.iter().take(limit).map(|item| utf16_prefix(item, MAX_NAME_LENGTH).to_owned()).collect(), items.len().saturating_sub(limit))
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let kind = text(&arguments, "kind").unwrap_or_default().to_owned();
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let folder = folder_of(&kind);
    let pattern = format!("{folder}**/*.txt");
    let patterns: [&str; 6] = [
        &pattern,
        "common/decisions/**/*.txt",
        "common/national_focus/**/*.txt",
        "interface/**/*.gfx",
        "localisation/english/**/*.{yml,yaml}",
        "localisation/*.{yml,yaml}",
    ];
    let snapshot = Snapshot::scan(&workspace, &patterns)?;
    let files = snapshot.mod_files(|relative| normalized(relative).starts_with(folder) && relative.to_lowercase().ends_with(".txt"));
    let (tokens, known_names) = if operation == "remove" { (None, None) } else { documented_lists(&workspace) };
    let mut input_json = plan_input(&arguments, &["kind", "operation", "id", "body", "blockIndex"]);
    if kind == "ai_strategy"
        && let Some(tokens) = tokens
    {
        input_json["knownTokens"] = json!(tokens);
    }
    if kind == "on_action"
        && let Some(names) = known_names
    {
        input_json["knownNames"] = json!(names);
    }
    let input: CommonWriteInput = serde_json::from_value(input_json).map_err(|error| malformed("common", error))?;
    let target = target(&arguments, &files)?;
    let (plan, before) = match &target {
        Target::File(file) => {
            let content = read(file)?;
            (common::plan_common_write(&content.bytes, &file.relative, &input, false)?, Some(content.bytes))
        }
        Target::New(path) => (common::plan_common_write(&[], path, &input, true)?, None),
    };
    let mut missing: [Vec<String>; 4] = Default::default();
    let mut diagnostics: Vec<Diagnostic> = plan
        .findings
        .iter()
        .map(|finding| {
            let severity = if finding.severity == "error" { Severity::Error } else { Severity::Warning };
            let mut diagnostic = Diagnostic::new(format!("COMMON_WRITE_{}", finding.code), severity, Category::Reference, finding.message.clone());
            diagnostic.details = json!({ "id": plan.id }).as_object().cloned();
            diagnostic
        })
        .collect();
    if operation != "remove" {
        for key in &plan.references.localisation {
            if snapshot.find(SymbolKind::Localisation, &format!("l_english:{key}")).is_none() {
                missing[0].push(key.clone());
            }
        }
        for sprite in &plan.references.sprites {
            if snapshot.find(SymbolKind::Sprite, sprite).is_none() {
                missing[1].push(sprite.clone());
            }
        }
        for category in &plan.references.categories {
            if snapshot.find(SymbolKind::DecisionCategory, category).is_none() {
                missing[2].push(category.clone());
            }
        }
        for focus in &plan.references.focuses {
            if snapshot.find(SymbolKind::Focus, focus).is_none() {
                missing[3].push(focus.clone());
            }
        }
        let lines = [
            (0, "LOCALISATION_MISSING", "No English text is defined for the localisation key"),
            (1, "SPRITE_UNDEFINED", "The sprite is not defined:"),
            (2, "CATEGORY_UNDEFINED", "No decision category is defined with the name"),
            (3, "FOCUS_UNDEFINED", "No focus is defined with the id"),
        ];
        for (field, code, label) in lines {
            for name in &missing[field] {
                let mut diagnostic = Diagnostic::new(format!("COMMON_WRITE_{code}"), Severity::Warning, Category::Reference, format!("{label} {name}"));
                diagnostic.details = json!({ "name": name }).as_object().cloned();
                diagnostics.push(diagnostic);
            }
        }
    }
    let omitted_diagnostics = diagnostics.len().saturating_sub(MAX_DIAGNOSTICS);
    let (diff, truncated) = preview_diff(before.as_deref(), &plan.text, &plan.path);
    let kept_findings: Vec<Value> = plan
        .findings
        .iter()
        .take(MAX_FINDINGS)
        .map(|finding| json!({ "severity": finding.severity, "code": utf16_prefix(finding.code, 128), "message": utf16_prefix(&finding.message, MAX_MESSAGE_LENGTH) }))
        .collect();
    let (localisation, localisation_omitted) = cap_list(&missing[0], 50);
    let (sprites, sprites_omitted) = cap_list(&missing[1], 20);
    let (categories, categories_omitted) = cap_list(&missing[2], 5);
    let (focuses, focuses_omitted) = cap_list(&missing[3], 100);
    diagnostics.truncate(MAX_DIAGNOSTICS);
    let mut data = Map::new();
    data.insert("operation".into(), json!(plan.operation.name()));
    data.insert("kind".into(), json!(plan.kind));
    data.insert("id".into(), json!(plan.id));
    data.insert("path".into(), json!(utf16_prefix(&plan.path, 1024)));
    data.insert("diff".into(), json!(diff));
    data.insert("diffTruncated".into(), json!(truncated));
    data.insert("untouchedDefinitions".into(), json!(plan.untouched_definitions));
    data.insert("findings".into(), json!(kept_findings));
    data.insert("missing".into(), json!({ "localisation": localisation, "sprites": sprites, "categories": categories, "focuses": focuses }));
    data.insert(
        "omitted".into(),
        json!({
            "findings": plan.findings.len().saturating_sub(MAX_FINDINGS),
            "diagnostics": omitted_diagnostics,
            "localisation": localisation_omitted,
            "sprites": sprites_omitted,
            "categories": categories_omitted,
            "focuses": focuses_omitted,
        }),
    );
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {} ({})", plan.operation.name(), plan.id, plan.kind),
        operation_data: json!({ "id": plan.id, "kind": plan.kind }),
        operation_id: format!("common-{}-{}", plan.kind, plan.operation.name()),
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
