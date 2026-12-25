//! `tool.decision_write`: add, replace or remove one decision of a mod `common/decisions` file.
//!
//! Ported from `src/hoi4_agent_tools/decision/write-operations.ts` (`targetFile`, `referencesOf`,
//! `computeDecisionWrite`, `previewDecisionWrite`, `prepareDecisionWrite`,
//! `completeDecisionWrite`), commit `b55a8aad`.

use hoi4_core::diagnostics::Diagnostic;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::{
    Named, distinct, explicit_file, flag, malformed, names, new_file_path, parse_request, plan_input, preview_diff, probe, same_bytes, scalar_in, text, warning,
};
use crate::decision::{self, DecisionWriteInput};
use crate::source::{WriteResult, fail};

const PATTERNS: [&str; 4] = ["common/decisions/**/*.txt", "interface/**/*.gfx", "localisation/english/**/*.{yml,yaml}", "localisation/*.{yml,yaml}"];

const SPEC: Spec = Spec {
    operation_kind: "decision-changes",
    check_slug: "decision",
    noun: "decision file",
    preview_code: "DECISION_WRITE_PREVIEW",
    applied_code: "DECISION_WRITE_APPLIED",
    unchanged_code: "DECISION_WRITE_UNCHANGED",
    blocked_code: "DECISION_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

enum Target<'a> {
    File(&'a ScannedFile),
    New(String),
}

fn target<'a>(snapshot: &Snapshot, arguments: &Map<String, Value>, files: &[&'a ScannedFile]) -> WriteResult<Target<'a>> {
    let operation = text(arguments, "operation").unwrap_or_default();
    let id = text(arguments, "id").unwrap_or_default();
    if let Some(file) = text(arguments, "file") {
        return match explicit_file("DECISION_WRITE", "a common/decisions file of the mod", files, file, arguments)? {
            Named::Existing(found) => Ok(Target::File(found)),
            Named::Create => match new_file_path(file, "common/decisions/", &["common/decisions/categories/"]) {
                Some(path) => Ok(Target::New(path)),
                None => fail(
                    "DECISION_WRITE_FILE_INVALID",
                    format!("{file} is not a .txt file under common/decisions (outside categories), so a new decision file cannot go there"),
                    json!({ "file": file }),
                ),
            },
        };
    }
    let definitions = snapshot.find_all(SymbolKind::Decision, id);
    let in_mod: Vec<&str> = definitions.iter().map(|(_, path)| *path).filter(|path| path.starts_with("mod:")).collect();
    if operation == "add" {
        if let Some(first) = in_mod.first() {
            return fail("DECISION_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first }));
        }
        let Some(category) = text(arguments, "category") else {
            return fail("DECISION_WRITE_CATEGORY_REQUIRED", "add needs the category block the decision goes in", json!({}));
        };
        let mut by_file: Vec<Vec<String>> = Vec::new();
        for file in files {
            by_file.push(decision::decision_categories(&read(file)?.bytes, &file.relative));
        }
        let holding: Vec<&ScannedFile> =
            files.iter().copied().zip(&by_file).filter(|(_, categories)| categories.iter().any(|c| c == category)).map(|(file, _)| file).collect();
        if holding.is_empty() {
            if flag(arguments, "createCategory") {
                if files.len() == 1 {
                    return Ok(Target::File(files[0]));
                }
                let message = if files.is_empty() {
                    "The mod has no common/decisions file; name a new one with file and createFile: true".to_owned()
                } else {
                    format!("{} files of the mod could hold the new {category} category; name one with file", files.len())
                };
                return fail("DECISION_WRITE_FILE_REQUIRED", message, json!({ "files": names(files, 20) }));
            }
            let mut categories: Vec<&String> = Vec::new();
            for category in by_file.iter().flatten() {
                if !categories.contains(&category) {
                    categories.push(category);
                }
            }
            return fail(
                "DECISION_WRITE_CATEGORY_NOT_FOUND",
                format!("No common/decisions file of the mod has a {category} category; pass createCategory: true to create it"),
                json!({ "category": category, "categories": categories }),
            );
        }
        if holding.len() > 1 {
            return fail(
                "DECISION_WRITE_FILE_REQUIRED",
                format!("{} files of the mod have a {category} category; name one with file", holding.len()),
                json!({ "files": holding.iter().map(|file| file.relative.clone()).collect::<Vec<_>>() }),
            );
        }
        return Ok(Target::File(holding[0]));
    }
    if in_mod.is_empty() {
        if let Some((_, path)) = definitions.first() {
            return fail(
                "DECISION_WRITE_NOT_IN_MOD",
                format!("{id} is defined in the game files, not in the mod; add it to a mod file to override it"),
                json!({ "id": id, "path": path }),
            );
        }
        return fail("DECISION_WRITE_NOT_FOUND", format!("{id} is not defined"), json!({ "id": id }));
    }
    let paths = distinct(&in_mod);
    if paths.len() > 1 {
        return fail("DECISION_WRITE_FILE_REQUIRED", format!("{id} is defined in {} files; name one with file", paths.len()), json!({ "files": paths }));
    }
    match files.iter().find(|file| file.display == paths[0]) {
        Some(found) => Ok(Target::File(found)),
        None => fail("DECISION_WRITE_NOT_FOUND", format!("{id} is not in an active mod file"), json!({ "path": paths[0] })),
    }
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let files = snapshot.mod_files(|relative| {
        let lower = normalized(relative);
        lower.starts_with("common/decisions/") && !lower.starts_with("common/decisions/categories/") && relative.to_lowercase().ends_with(".txt")
    });
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let id = text(&arguments, "id").unwrap_or_default().to_owned();
    let target = target(&snapshot, &arguments, &files)?;
    let input: DecisionWriteInput = serde_json::from_value(plan_input(&arguments, &["operation", "id", "category", "createCategory", "body"]))
        .map_err(|error| malformed("decision", error))?;
    let (plan, before) = match &target {
        Target::File(file) => {
            let content = read(file)?;
            (decision::plan_decision_write(&content.bytes, &file.relative, &input)?, Some(content.bytes))
        }
        Target::New(path) => {
            if let Some(path) = snapshot.in_mod(SymbolKind::Decision, &id).first() {
                return fail("DECISION_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": path }));
            }
            (decision::plan_new_decision_file(path, &input)?, None)
        }
    };
    let mut missing_localisation: Vec<String> = Vec::new();
    let mut missing_icon: Vec<String> = Vec::new();
    let mut missing_category: Vec<String> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if operation == "add" && snapshot.find(SymbolKind::DecisionCategory, &plan.category).is_none() {
        diagnostics.push(warning(
            "DECISION_WRITE_CATEGORY_UNDEFINED",
            format!("No decision category {} is defined in common/decisions/categories, so the game will not show these decisions", plan.category),
            json!({ "category": plan.category }),
        ));
        missing_category.push(plan.category.clone());
    }
    if operation != "remove"
        && let Some(body) = text(&arguments, "body")
    {
        let (name, icon) = probe(&id, body, |block| (scalar_in(block, "name"), scalar_in(block, "icon"))).unwrap_or((None, None));
        let name = name.unwrap_or_else(|| id.clone());
        let icon = icon.map(|icon| if icon.starts_with("GFX_") { icon } else { format!("GFX_decision_{icon}") });
        if snapshot.find(SymbolKind::Localisation, &format!("l_english:{name}")).is_none() {
            diagnostics.push(warning(
                "DECISION_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for the localisation key {name}; hoi4.localisation_write adds it"),
                json!({ "key": name }),
            ));
            missing_localisation.push(name);
        }
        if let Some(icon) = icon
            && snapshot.find(SymbolKind::Sprite, &icon).is_none()
        {
            diagnostics.push(warning(
                "DECISION_WRITE_ICON_UNDEFINED",
                format!("The sprite {icon} is not defined, so the decision shows no icon"),
                json!({ "sprite": icon }),
            ));
            missing_icon.push(icon);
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
    data.insert("missing".into(), json!({ "localisation": missing_localisation, "icon": missing_icon, "category": missing_category }));
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {} in {}", plan.operation.name(), plan.id, plan.category),
        operation_data: json!({ "id": plan.id, "category": plan.category }),
        operation_id: format!("decision-{}", plan.operation.name()),
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
