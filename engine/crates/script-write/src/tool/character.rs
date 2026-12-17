//! `tool.character_write`: add, replace or remove one character of a mod `common/characters` file.
//!
//! Ported from `src/hoi4_agent_tools/characters/write-operations.ts` (`targetFile`, `referencesOf`,
//! `computeCharacterWrite`, `previewCharacterWrite`, `prepareCharacterWrite`,
//! `completeCharacterWrite`), commit `b55a8aad`.

use hoi4_core::diagnostics::Diagnostic;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::{
    Named, distinct, explicit_file, flag, malformed, names, new_file_path, parse_request, plan_input, preview_diff, probe, same_bytes, scalar_in, text, warning,
};
use crate::character::{self, CharacterWriteInput};
use crate::source::{Entry, Value as Node, WriteResult, assignments, fail};

const PATTERNS: [&str; 4] = ["common/characters/**/*.txt", "interface/**/*.gfx", "localisation/english/**/*.{yml,yaml}", "localisation/*.{yml,yaml}"];
const MAX_PORTRAITS: usize = 10;

const SPEC: Spec = Spec {
    operation_kind: "character-changes",
    check_slug: "character",
    noun: "character file",
    preview_code: "CHARACTER_WRITE_PREVIEW",
    applied_code: "CHARACTER_WRITE_APPLIED",
    unchanged_code: "CHARACTER_WRITE_UNCHANGED",
    blocked_code: "CHARACTER_WRITE_BLOCKED",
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
        return match explicit_file("CHARACTER_WRITE", "a common/characters file of the mod", files, file, arguments)? {
            Named::Existing(found) => Ok(Target::File(found)),
            Named::Create => match new_file_path(file, "common/characters/", &[]) {
                Some(path) => Ok(Target::New(path)),
                None => fail(
                    "CHARACTER_WRITE_FILE_INVALID",
                    format!("{file} is not a .txt file under common/characters, so a new character file cannot go there"),
                    json!({ "file": file }),
                ),
            },
        };
    }
    let definitions = snapshot.find_all(SymbolKind::Leader, id);
    let in_mod: Vec<&str> = definitions.iter().map(|(_, path)| *path).filter(|path| path.starts_with("mod:")).collect();
    if operation == "add" {
        if let Some(first) = in_mod.first() {
            return fail("CHARACTER_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first }));
        }
        if files.len() == 1 {
            return Ok(Target::File(files[0]));
        }
        let message = if files.is_empty() {
            "The mod has no common/characters file; name a new one with file and createFile: true".to_owned()
        } else {
            format!("{} files of the mod hold characters; name one with file", files.len())
        };
        return fail("CHARACTER_WRITE_FILE_REQUIRED", message, json!({ "files": names(files, 20) }));
    }
    if in_mod.is_empty() {
        if let Some((_, path)) = definitions.first() {
            return fail(
                "CHARACTER_WRITE_NOT_IN_MOD",
                format!("{id} is defined in the game files, not in the mod; add it to a mod file to override it"),
                json!({ "id": id, "path": path }),
            );
        }
        return fail("CHARACTER_WRITE_NOT_FOUND", format!("{id} is not defined"), json!({ "id": id }));
    }
    let paths = distinct(&in_mod);
    if paths.len() > 1 {
        return fail("CHARACTER_WRITE_FILE_REQUIRED", format!("{id} is defined in {} files; name one with file", paths.len()), json!({ "files": paths }));
    }
    match files.iter().find(|file| file.display == paths[0]) {
        Some(found) => Ok(Target::File(found)),
        None => fail("CHARACTER_WRITE_NOT_FOUND", format!("{id} is not in an active mod file"), json!({ "path": paths[0] })),
    }
}

fn collect_portraits(block: &crate::source::Block<'_>, in_portraits: bool, out: &mut Vec<String>) {
    for entry in assignments(block, None) {
        collect_entry(entry, in_portraits, out);
    }
}

fn collect_entry(entry: &Entry<'_>, in_portraits: bool, out: &mut Vec<String>) {
    match &entry.value {
        Node::Block(inner) => collect_portraits(inner, in_portraits || entry.key.value == "portraits", out),
        Node::Scalar(scalar) => {
            let key = entry.key.value.as_ref();
            if in_portraits && (key == "large" || key == "small") && scalar.value.starts_with("GFX_") && !out.contains(&scalar.value.to_string()) {
                out.push(scalar.value.to_string());
            }
        }
    }
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let files = snapshot.mod_files(|relative| normalized(relative).starts_with("common/characters/") && relative.to_lowercase().ends_with(".txt"));
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let id = text(&arguments, "id").unwrap_or_default().to_owned();
    let target = target(&snapshot, &arguments, &files)?;
    let input: CharacterWriteInput =
        serde_json::from_value(plan_input(&arguments, &["operation", "id", "body"])).map_err(|error| malformed("character", error))?;
    let (plan, before) = match &target {
        Target::File(file) => {
            let content = read(file)?;
            (character::plan_character_write(&content.bytes, &file.relative, &input)?, Some(content.bytes))
        }
        Target::New(path) => {
            if let Some(path) = snapshot.in_mod(SymbolKind::Leader, &id).first() {
                return fail("CHARACTER_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": path }));
            }
            (character::plan_new_character_file(path, &input)?, None)
        }
    };
    let mut missing_localisation: Vec<String> = Vec::new();
    let mut missing_portrait: Vec<String> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if operation != "remove"
        && let Some(body) = text(&arguments, "body")
    {
        let (name, portraits) = probe(&id, body, |block| {
            let mut portraits = Vec::new();
            collect_portraits(block, false, &mut portraits);
            (scalar_in(block, "name"), portraits)
        })
        .unwrap_or((None, Vec::new()));
        if let Some(name) = name
            && snapshot.find(SymbolKind::Localisation, &format!("l_english:{name}")).is_none()
        {
            diagnostics.push(warning(
                "CHARACTER_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for the localisation key {name}; hoi4.localisation_write adds it"),
                json!({ "key": name }),
            ));
            missing_localisation.push(name);
        }
        for sprite in portraits.into_iter().take(MAX_PORTRAITS) {
            if snapshot.find(SymbolKind::Sprite, &sprite).is_some() {
                continue;
            }
            diagnostics.push(warning(
                "CHARACTER_WRITE_PORTRAIT_UNDEFINED",
                format!("The sprite {sprite} is not defined, so the character shows no portrait"),
                json!({ "sprite": sprite }),
            ));
            missing_portrait.push(sprite);
        }
    }
    let (diff, truncated) = preview_diff(before.as_deref(), &plan.text, &plan.path);
    let mut data = Map::new();
    data.insert("operation".into(), json!(plan.operation.name()));
    data.insert("id".into(), json!(plan.id));
    data.insert("path".into(), json!(plan.path));
    data.insert("diff".into(), json!(diff));
    data.insert("diffTruncated".into(), json!(truncated));
    data.insert("untouchedDefinitions".into(), json!(plan.untouched_definitions));
    data.insert("missing".into(), json!({ "localisation": missing_localisation, "portrait": missing_portrait }));
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {}", plan.operation.name(), plan.id),
        operation_data: json!({ "id": plan.id }),
        operation_id: format!("character-{}", plan.operation.name()),
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
