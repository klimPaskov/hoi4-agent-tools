//! `tool.tech_write`: add, replace or remove one technology of a mod `common/technologies` file.
//!
//! Ported from `src/hoi4_agent_tools/technology/write-operations.ts` (`targetFile`,
//! `referencesOf`, `computeTechWrite`, `previewTechWrite`, `prepareTechWrite`,
//! `completeTechWrite`), commit `b55a8aad`.
//!
//! Not ported yet: the `placement: true` report of `technology/write-placement.ts`, which compares
//! the technology graph before and after the edit; see `tech_inspect` of the same packet. Until the
//! comparison is ported the operation answers `placement: { computed: false, reason }` and the
//! `TECH_WRITE_PLACEMENT_UNAVAILABLE` warning the TypeScript code gave for a comparison that could
//! not run.

use hoi4_core::diagnostics::Diagnostic;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::{Named, distinct, explicit_file, flag, malformed, names, new_file_path, parse_request, plan_input, preview_diff, probe, same_bytes, text, warning};
use crate::source::{Item, Value as Node, WriteResult, assignments, fail};
use crate::tech::{self, TechWriteInput};

const PATTERNS: [&str; 6] = [
    "common/technologies/**/*.txt",
    "common/technology_tags/**/*.txt",
    "common/units/**/*.txt",
    "interface/**/*.gfx",
    "localisation/english/**/*.{yml,yaml}",
    "localisation/*.{yml,yaml}",
];
const MAX_UNLOCKS: usize = 20;

const SPEC: Spec = Spec {
    operation_kind: "tech-changes",
    check_slug: "tech",
    noun: "technology file",
    preview_code: "TECH_WRITE_PREVIEW",
    applied_code: "TECH_WRITE_APPLIED",
    unchanged_code: "TECH_WRITE_UNCHANGED",
    blocked_code: "TECH_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

/// The unlock lists of a technology and the index kind each entry must resolve to.
const UNLOCKS: [(&str, SymbolKind, &str); 3] = [
    ("enable_equipments", SymbolKind::Equipment, "equipment"),
    ("enable_equipment_modules", SymbolKind::EquipmentModule, "equipment_module"),
    ("enable_subunits", SymbolKind::SubUnit, "sub_unit"),
];

enum Target<'a> {
    File(&'a ScannedFile),
    New(String),
}

fn target<'a>(snapshot: &Snapshot, arguments: &Map<String, Value>, files: &[&'a ScannedFile]) -> WriteResult<Target<'a>> {
    let operation = text(arguments, "operation").unwrap_or_default();
    let id = text(arguments, "id").unwrap_or_default();
    if let Some(file) = text(arguments, "file") {
        return match explicit_file("TECH_WRITE", "a common/technologies file of the mod", files, file, arguments)? {
            Named::Existing(found) => Ok(Target::File(found)),
            Named::Create => match new_file_path(file, "common/technologies/", &[]) {
                Some(path) => Ok(Target::New(path)),
                None => fail(
                    "TECH_WRITE_FILE_INVALID",
                    format!("{file} is not a .txt file under common/technologies, so a new technology file cannot go there"),
                    json!({ "file": file }),
                ),
            },
        };
    }
    let definitions = snapshot.find_all(SymbolKind::Technology, id);
    let in_mod: Vec<&str> = definitions.iter().map(|(_, path)| *path).filter(|path| path.starts_with("mod:")).collect();
    if operation == "add" {
        if let Some(first) = in_mod.first() {
            return fail("TECH_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first }));
        }
        if files.len() == 1 {
            return Ok(Target::File(files[0]));
        }
        let message = if files.is_empty() {
            "The mod has no common/technologies file; name a new one with file and createFile: true".to_owned()
        } else {
            format!("{} files of the mod hold technologies; name one with file", files.len())
        };
        return fail("TECH_WRITE_FILE_REQUIRED", message, json!({ "files": names(files, 20) }));
    }
    if in_mod.is_empty() {
        if let Some((_, path)) = definitions.first() {
            return fail(
                "TECH_WRITE_NOT_IN_MOD",
                format!("{id} is defined in the game files, not in the mod; add it to a mod file to override it"),
                json!({ "id": id, "path": path }),
            );
        }
        return fail("TECH_WRITE_NOT_FOUND", format!("{id} is not defined"), json!({ "id": id }));
    }
    let paths = distinct(&in_mod);
    if paths.len() > 1 {
        return fail("TECH_WRITE_FILE_REQUIRED", format!("{id} is defined in {} files; name one with file", paths.len()), json!({ "files": paths }));
    }
    match files.iter().find(|file| file.display == paths[0]) {
        Some(found) => Ok(Target::File(found)),
        None => fail("TECH_WRITE_NOT_FOUND", format!("{id} is not in an active mod file"), json!({ "path": paths[0] })),
    }
}

struct References {
    sprite: Option<String>,
    folder: Option<String>,
    unlocks: Vec<(SymbolKind, &'static str, String)>,
}

fn references_of(id: &str, body: &str) -> References {
    probe(id, body, |block| {
        let mut references = References { sprite: None, folder: None, unlocks: Vec::new() };
        if assignments(block, Some("picture")).is_empty() {
            references.sprite = Some(format!("GFX_{id}_medium"));
        }
        if let Some(folder) = assignments(block, Some("folder")).into_iter().next()
            && let Node::Block(inner) = &folder.value
            && let Some(name) = assignments(inner, Some("name")).into_iter().next()
            && let Node::Scalar(scalar) = &name.value
        {
            references.folder = Some(scalar.value.to_string());
        }
        for (key, kind, label) in UNLOCKS {
            for list in assignments(block, Some(key)) {
                if let Node::Block(inner) = &list.value {
                    for entry in &inner.entries {
                        if let Item::Scalar(scalar) = entry {
                            references.unlocks.push((kind, label, scalar.value.to_string()));
                        }
                    }
                }
            }
        }
        references
    })
    .unwrap_or(References { sprite: None, folder: None, unlocks: Vec::new() })
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let files = snapshot.mod_files(|relative| normalized(relative).starts_with("common/technologies/") && relative.to_lowercase().ends_with(".txt"));
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let id = text(&arguments, "id").unwrap_or_default().to_owned();
    let target = target(&snapshot, &arguments, &files)?;
    let input: TechWriteInput = serde_json::from_value(plan_input(&arguments, &["operation", "id", "body"])).map_err(|error| malformed("technology", error))?;
    let (plan, before) = match &target {
        Target::File(file) => {
            let content = read(file)?;
            (tech::plan_technology_write(&content.bytes, &file.relative, &input)?, Some(content.bytes))
        }
        Target::New(path) => {
            if let Some(path) = snapshot.in_mod(SymbolKind::Technology, &id).first() {
                return fail("TECH_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": path }));
            }
            (tech::plan_new_technology_file(path, &input)?, None)
        }
    };
    let mut missing = (Vec::<String>::new(), Vec::<String>::new(), Vec::<String>::new(), Vec::<String>::new());
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if operation != "remove"
        && let Some(body) = text(&arguments, "body")
    {
        let references = references_of(&id, body);
        for key in [id.clone(), format!("{id}_desc")] {
            if snapshot.find(SymbolKind::Localisation, &format!("l_english:{key}")).is_some() {
                continue;
            }
            diagnostics.push(warning(
                "TECH_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for the localisation key {key}; hoi4.localisation_write adds it"),
                json!({ "key": key }),
            ));
            missing.0.push(key);
        }
        if let Some(sprite) = references.sprite
            && snapshot.find(SymbolKind::Sprite, &sprite).is_none()
        {
            diagnostics.push(warning(
                "TECH_WRITE_SPRITE_UNDEFINED",
                format!("The sprite {sprite} is not defined, so the technology shows no icon"),
                json!({ "sprite": sprite }),
            ));
            missing.1.push(sprite);
        }
        if let Some(folder) = references.folder
            && snapshot.find(SymbolKind::TechnologyFolder, &folder).is_none()
        {
            diagnostics.push(warning(
                "TECH_WRITE_FOLDER_UNDEFINED",
                format!("No technology folder {folder} is defined, so the technology has no tree to sit in"),
                json!({ "folder": folder }),
            ));
            missing.3.push(folder);
        }
        for (kind, label, name) in references.unlocks.into_iter().take(MAX_UNLOCKS) {
            if snapshot.find(kind, &name).is_some() {
                continue;
            }
            diagnostics.push(warning(
                "TECH_WRITE_UNLOCK_UNRESOLVED",
                format!("The {} {name} that the technology unlocks is not defined", label.replacen('_', " ", 1)),
                json!({ "kind": label, "name": name }),
            ));
            missing.2.push(name);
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
    if flag(&arguments, "placement") {
        let reason = "ENGINE_UNAVAILABLE: the Rust technology tree comparison is not available yet";
        data.insert("placement".into(), json!({ "computed": false, "reason": reason }));
        diagnostics.push(warning(
            "TECH_WRITE_PLACEMENT_UNAVAILABLE",
            format!("The effect on the technology trees could not be computed ({reason}); the edit is not affected"),
            json!({}),
        ));
        if let Some(last) = diagnostics.last_mut() {
            last.details = None;
        }
    }
    data.insert("missing".into(), json!({ "localisation": missing.0, "sprite": missing.1, "unlock": missing.2, "folder": missing.3 }));
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {}", plan.operation.name(), plan.id),
        operation_data: json!({ "id": plan.id }),
        operation_id: format!("tech-{}", plan.operation.name()),
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
