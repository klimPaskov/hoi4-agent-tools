//! `tool.idea_write`: add, replace or remove one idea of a mod `common/ideas` file.
//!
//! Ported from `src/hoi4_agent_tools/ideas/write-operations.ts` (`targetFile`, `referencesOf`,
//! `computeIdeaWrite`, `previewIdeaWrite`, `prepareIdeaWrite`, `completeIdeaWrite`) and
//! `src/hoi4_agent_tools/mcp/tools/idea-write.ts`, commit `b55a8aad`.

use hoi4_core::diagnostics::Diagnostic;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::{flag, named, names, new_file_path, parse_request, preview_diff, probe, same_bytes, scalar_in, text, warning};
use crate::idea::{self, IdeaWriteInput};
use crate::source::{WriteResult, fail};

const PATTERNS: [&str; 4] = ["common/ideas/**/*.txt", "interface/**/*.gfx", "localisation/english/**/*.{yml,yaml}", "localisation/*.{yml,yaml}"];

const SPEC: Spec = Spec {
    operation_kind: "idea-changes",
    check_slug: "idea",
    noun: "idea file",
    preview_code: "IDEA_WRITE_PREVIEW",
    applied_code: "IDEA_WRITE_APPLIED",
    unchanged_code: "IDEA_WRITE_UNCHANGED",
    blocked_code: "IDEA_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

enum Target<'a> {
    File(&'a ScannedFile),
    New(String),
}

fn mod_idea_files(snapshot: &Snapshot) -> Vec<&ScannedFile> {
    snapshot.mod_files(|relative| normalized(relative).starts_with("common/ideas/") && relative.to_lowercase().ends_with(".txt"))
}

fn target<'a>(snapshot: &'a Snapshot, arguments: &Map<String, Value>, files: &[&'a ScannedFile]) -> WriteResult<Target<'a>> {
    let operation = text(arguments, "operation").unwrap_or_default();
    let id = text(arguments, "id").unwrap_or_default();
    if let Some(file) = text(arguments, "file") {
        if let Some(found) = named(files, file) {
            if operation == "add" && flag(arguments, "createFile") {
                return fail(
                    "IDEA_WRITE_FILE_EXISTS",
                    format!("{} already exists; drop createFile to add to it", found.relative),
                    json!({ "file": found.relative }),
                );
            }
            return Ok(Target::File(found));
        }
        if operation != "add" || !flag(arguments, "createFile") {
            let hint = if operation == "add" { "; pass createFile: true to create it" } else { "" };
            return fail(
                "IDEA_WRITE_FILE_NOT_FOUND",
                format!("{file} is not a common/ideas file of the mod{hint}"),
                json!({ "file": file, "files": names(files, 20) }),
            );
        }
        return match new_file_path(file, "common/ideas/", &[]) {
            Some(path) => Ok(Target::New(path)),
            None => fail(
                "IDEA_WRITE_FILE_INVALID",
                format!("{file} is not a .txt file under common/ideas, so a new idea file cannot go there"),
                json!({ "file": file }),
            ),
        };
    }
    let definitions = snapshot.find_all(SymbolKind::Idea, id);
    let in_mod: Vec<&str> = definitions.iter().map(|(_, path)| *path).filter(|path| path.starts_with("mod:")).collect();
    if operation == "add" {
        if let Some(first) = in_mod.first() {
            return fail("IDEA_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first }));
        }
        let Some(category) = text(arguments, "category") else {
            return fail("IDEA_WRITE_CATEGORY_REQUIRED", "add needs the category block the idea goes in", json!({}));
        };
        let mut by_file: Vec<Vec<String>> = Vec::new();
        for file in files {
            by_file.push(idea::idea_categories(&read(file)?.bytes, &file.relative));
        }
        let holding: Vec<&ScannedFile> =
            files.iter().copied().zip(&by_file).filter(|(_, categories)| categories.iter().any(|c| c == category)).map(|(file, _)| file).collect();
        if holding.is_empty() {
            if flag(arguments, "createCategory") {
                if files.len() == 1 {
                    return Ok(Target::File(files[0]));
                }
                let message = if files.is_empty() {
                    "The mod has no common/ideas file; name a new one with file and createFile: true".to_owned()
                } else {
                    format!("{} files of the mod could hold the new {category} category; name one with file", files.len())
                };
                return fail("IDEA_WRITE_FILE_REQUIRED", message, json!({ "files": names(files, 20) }));
            }
            let mut categories: Vec<&String> = Vec::new();
            for category in by_file.iter().flatten() {
                if !categories.contains(&category) {
                    categories.push(category);
                }
            }
            return fail(
                "IDEA_WRITE_CATEGORY_NOT_FOUND",
                format!("No common/ideas file of the mod has a {category} category; pass createCategory: true to create it"),
                json!({ "category": category, "categories": categories }),
            );
        }
        if holding.len() > 1 {
            return fail(
                "IDEA_WRITE_FILE_REQUIRED",
                format!("{} files of the mod have a {category} category; name one with file", holding.len()),
                json!({ "files": holding.iter().map(|file| file.relative.clone()).collect::<Vec<_>>() }),
            );
        }
        return Ok(Target::File(holding[0]));
    }
    if in_mod.is_empty() {
        if let Some((_, path)) = definitions.first() {
            return fail(
                "IDEA_WRITE_NOT_IN_MOD",
                format!("{id} is defined in the game files, not in the mod; add it to a mod file to override it"),
                json!({ "id": id, "path": path }),
            );
        }
        return fail("IDEA_WRITE_NOT_FOUND", format!("{id} is not defined"), json!({ "id": id }));
    }
    let mut paths: Vec<&str> = Vec::new();
    for path in &in_mod {
        if !paths.contains(path) {
            paths.push(path);
        }
    }
    if paths.len() > 1 {
        return fail("IDEA_WRITE_FILE_REQUIRED", format!("{id} is defined in {} files; name one with file", paths.len()), json!({ "files": paths }));
    }
    match files.iter().find(|file| file.display == paths[0]) {
        Some(found) => Ok(Target::File(found)),
        None => fail("IDEA_WRITE_NOT_FOUND", format!("{id} is not in an active mod file"), json!({ "path": paths[0] })),
    }
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let files = mod_idea_files(&snapshot);
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let id = text(&arguments, "id").unwrap_or_default().to_owned();
    let target = target(&snapshot, &arguments, &files)?;
    let input: IdeaWriteInput = serde_json::from_value(json!({
        "operation": operation,
        "id": id,
        "category": arguments.get("category"),
        "createCategory": arguments.get("createCategory"),
        "body": arguments.get("body"),
    }))
    .map_err(|error| crate::source::WriteError::new("invalid_request", format!("The idea write request is malformed: {error}"), json!({})))?;
    let (plan, before): (idea::IdeaWritePlan, Option<Vec<u8>>) = match &target {
        Target::File(file) => {
            let content = read(file)?;
            let plan = idea::plan_idea_write(&content.bytes, &file.relative, &input)?;
            (plan, Some(content.bytes))
        }
        Target::New(path) => {
            if let Some(path) = snapshot.in_mod(SymbolKind::Idea, &id).first() {
                return fail("IDEA_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": path }));
            }
            (idea::plan_new_idea_file(path, &input)?, None)
        }
    };
    let mut missing_localisation: Vec<String> = Vec::new();
    let mut missing_picture: Vec<String> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if operation != "remove"
        && let Some(body) = text(&arguments, "body")
    {
        let (name, picture) = probe(&id, body, |block| (scalar_in(block, "name"), scalar_in(block, "picture"))).unwrap_or((None, None));
        let name = name.unwrap_or_else(|| id.clone());
        if snapshot.find(SymbolKind::Localisation, &format!("l_english:{name}")).is_none() {
            diagnostics.push(warning(
                "IDEA_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for the localisation key {name}; hoi4.localisation_write adds it"),
                json!({ "key": name }),
            ));
            missing_localisation.push(name);
        }
        if let Some(picture) = picture {
            let sprite = format!("GFX_idea_{picture}");
            if snapshot.find(SymbolKind::Sprite, &sprite).is_none() {
                diagnostics.push(warning(
                    "IDEA_WRITE_PICTURE_UNDEFINED",
                    format!("The sprite {sprite} is not defined, so the idea shows no picture"),
                    json!({ "sprite": sprite }),
                ));
                missing_picture.push(sprite);
            }
        }
    }
    let (diff, truncated) = preview_diff(before.as_deref(), &plan.text, &plan.path);
    let mut data = Map::new();
    data.insert("operation".into(), json!(plan.operation.name()));
    data.insert("id".into(), json!(plan.id));
    data.insert("category".into(), json!(plan.category));
    data.insert("path".into(), json!(plan.path));
    data.insert("diff".into(), json!(diff));
    data.insert("diffTruncated".into(), json!(truncated));
    data.insert("untouchedDefinitions".into(), json!(plan.untouched_definitions));
    data.insert("missing".into(), json!({ "localisation": missing_localisation, "picture": missing_picture }));
    let operation_id = format!("idea-{}", plan.operation.name());
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {} in {}", plan.operation.name(), plan.id, plan.category),
        operation_data: json!({ "id": plan.id, "category": plan.category }),
        operation_id,
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
