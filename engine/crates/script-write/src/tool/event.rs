//! `tool.event_write`: add, replace or remove one event of a mod `events` file.
//!
//! Ported from `src/hoi4_agent_tools/event/write-operations.ts` (`modEventFiles`, `targetFile`,
//! `referencesOf`, `computeEventWrite`, `previewEventWrite`, `prepareEventWrite`,
//! `completeEventWrite`), commit `b55a8aad`.
//!
//! Not ported yet: the `chain: true` report of `event/write-chain.ts`, which compares the event
//! graph before and after the edit. The graph and its comparison belong to packet at5-event
//! (`hoi4-event`); until its API lands the operation answers `chain: { computed: false, reason }`
//! and the `EVENT_WRITE_CHAIN_UNAVAILABLE` warning the TypeScript code gave for a comparison that
//! could not run.

use hoi4_core::diagnostics::Diagnostic;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::{Named, distinct, explicit_file, flag, malformed, names, new_file_path, parse_request, plan_input, preview_diff, probe, same_bytes, text, warning};
use crate::event::{self, EventWriteInput, namespace_of};
use crate::source::{Block, Value as Node, WriteResult, assignments, fail};

const PATTERNS: [&str; 4] = ["events/**/*.txt", "interface/**/*.gfx", "localisation/english/**/*.{yml,yaml}", "localisation/*.{yml,yaml}"];
const MAX_KEYS: usize = 20;

const SPEC: Spec = Spec {
    operation_kind: "event-changes",
    check_slug: "event",
    noun: "event file",
    preview_code: "EVENT_WRITE_PREVIEW",
    applied_code: "EVENT_WRITE_APPLIED",
    unchanged_code: "EVENT_WRITE_UNCHANGED",
    blocked_code: "EVENT_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

struct ModFile<'a> {
    file: &'a ScannedFile,
    ids: Vec<String>,
    namespaces: Vec<String>,
}

enum Target<'a> {
    File(&'a ScannedFile),
    New(String),
}

fn target<'a>(snapshot: &Snapshot, files: &[ModFile<'a>], arguments: &Map<String, Value>) -> WriteResult<Target<'a>> {
    let operation = text(arguments, "operation").unwrap_or_default();
    let id = text(arguments, "id").unwrap_or_default();
    let scanned: Vec<&ScannedFile> = files.iter().map(|entry| entry.file).collect();
    if let Some(file) = text(arguments, "file") {
        return match explicit_file("EVENT_WRITE", "an events file of the mod", &scanned, file, arguments)? {
            Named::Existing(found) => Ok(Target::File(found)),
            Named::Create => match new_file_path(file, "events/", &[]) {
                Some(path) => Ok(Target::New(path)),
                None => fail(
                    "EVENT_WRITE_FILE_INVALID",
                    format!("{file} is not a .txt file under events, so a new event file cannot go there"),
                    json!({ "file": file }),
                ),
            },
        };
    }
    let definitions = snapshot.find_all(SymbolKind::Event, id);
    let in_mod: Vec<&str> = definitions.iter().map(|(_, path)| *path).filter(|path| path.starts_with("mod:")).collect();
    if operation == "add" {
        if let Some(first) = in_mod.first() {
            return fail("EVENT_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first }));
        }
        let namespace = namespace_of(id);
        let same: Vec<&ModFile<'_>> = files.iter().filter(|entry| entry.ids.iter().any(|other| namespace_of(other) == namespace)).collect();
        if same.len() == 1 {
            return Ok(Target::File(same[0].file));
        }
        if same.is_empty() {
            let declaring: Vec<&ModFile<'_>> = files.iter().filter(|entry| entry.namespaces.iter().any(|name| name == namespace)).collect();
            if declaring.len() == 1 {
                return Ok(Target::File(declaring[0].file));
            }
            if declaring.is_empty() && files.len() == 1 {
                return Ok(Target::File(files[0].file));
            }
        }
        let message = if files.is_empty() {
            "The mod has no events file; name a new one with file and createFile: true".to_owned()
        } else if same.len() > 1 {
            format!("{} files of the mod hold events of the namespace {namespace}; name one with file", same.len())
        } else {
            format!("No single file of the mod holds the namespace {namespace}; name one with file")
        };
        return fail("EVENT_WRITE_FILE_REQUIRED", message, json!({ "files": names(&scanned, 20) }));
    }
    if in_mod.is_empty() {
        if let Some((_, path)) = definitions.first() {
            return fail(
                "EVENT_WRITE_NOT_IN_MOD",
                format!("{id} is defined in the game files, not in the mod; add it to a mod file to override it"),
                json!({ "id": id, "path": path }),
            );
        }
        return fail("EVENT_WRITE_NOT_FOUND", format!("{id} is not defined"), json!({ "id": id }));
    }
    let paths = distinct(&in_mod);
    if paths.len() > 1 {
        return fail("EVENT_WRITE_FILE_REQUIRED", format!("{id} is defined in {} files; name one with file", paths.len()), json!({ "files": paths }));
    }
    match files.iter().find(|entry| entry.file.display == paths[0]) {
        Some(found) => Ok(Target::File(found.file)),
        None => fail("EVENT_WRITE_NOT_FOUND", format!("{id} is not in an active mod file"), json!({ "path": paths[0] })),
    }
}

fn text_keys(block: &Block<'_>, keys: &mut Vec<String>) {
    for entry in assignments(block, None) {
        match &entry.value {
            Node::Block(inner) => text_keys(inner, keys),
            Node::Scalar(scalar) => {
                if entry.key.value == "text" && !keys.contains(&scalar.value.to_string()) {
                    keys.push(scalar.value.to_string());
                }
            }
        }
    }
}

fn add_key(entry: &crate::source::Entry<'_>, keys: &mut Vec<String>) {
    match &entry.value {
        Node::Scalar(scalar) => {
            if !keys.contains(&scalar.value.to_string()) {
                keys.push(scalar.value.to_string());
            }
        }
        Node::Block(inner) => text_keys(inner, keys),
    }
}

fn key_is_valid(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// The localisation keys and the picture sprites of the body, as `referencesOf` reads them.
fn references_of(kind: &str, body: &str) -> (Vec<String>, Vec<String>) {
    probe(kind, body, |block| {
        let mut keys: Vec<String> = Vec::new();
        let mut pictures: Vec<String> = Vec::new();
        for entry in assignments(block, None) {
            let key = entry.key.value.as_ref();
            if key == "title" || key == "desc" {
                add_key(entry, &mut keys);
            } else if key == "picture" {
                if let Node::Scalar(scalar) = &entry.value
                    && !pictures.contains(&scalar.value.to_string())
                {
                    pictures.push(scalar.value.to_string());
                }
            } else if key == "option"
                && let Node::Block(inner) = &entry.value
            {
                for name in assignments(inner, Some("name")) {
                    add_key(name, &mut keys);
                }
            }
        }
        (
            keys.into_iter().filter(|key| key_is_valid(key)).collect::<Vec<_>>(),
            pictures.into_iter().filter(|picture| picture.starts_with("GFX_")).collect::<Vec<_>>(),
        )
    })
    .unwrap_or_default()
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let scanned = snapshot.mod_files(|relative| normalized(relative).starts_with("events/") && relative.to_lowercase().ends_with(".txt"));
    let mut files = Vec::new();
    for file in &scanned {
        let content = read(file)?;
        let (ids, namespaces) = event::event_file_contents(&content.bytes, &file.relative);
        files.push(ModFile { file, ids, namespaces });
    }
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let id = text(&arguments, "id").unwrap_or_default().to_owned();
    let target = target(&snapshot, &files, &arguments)?;
    let namespace = namespace_of(&id).to_owned();
    let declared = files.iter().any(|entry| entry.namespaces.iter().any(|name| *name == namespace));
    let mut input_json = plan_input(&arguments, &["operation", "id", "kind", "body", "createNamespace"]);
    input_json["namespaceDeclared"] = json!(declared);
    let input: EventWriteInput = serde_json::from_value(input_json).map_err(|error| malformed("event", error))?;
    let (plan, before) = match &target {
        Target::File(file) => {
            let content = read(file)?;
            (event::plan_event_write(&content.bytes, &file.relative, &input)?, Some(content.bytes))
        }
        Target::New(path) => {
            if let Some(path) = snapshot.in_mod(SymbolKind::Event, &id).first() {
                return fail("EVENT_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": path }));
            }
            (event::plan_new_event_file(path, &input)?, None)
        }
    };
    let mut missing_localisation: Vec<String> = Vec::new();
    let mut missing_picture: Vec<String> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if operation != "remove"
        && let Some(body) = text(&arguments, "body")
    {
        let (keys, pictures) = references_of(&plan.kind, body);
        for key in keys.into_iter().take(MAX_KEYS) {
            if snapshot.find(SymbolKind::Localisation, &format!("l_english:{key}")).is_some() {
                continue;
            }
            diagnostics.push(warning(
                "EVENT_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for the localisation key {key}; hoi4.localisation_write adds it"),
                json!({ "key": key }),
            ));
            missing_localisation.push(key);
        }
        for sprite in pictures.into_iter().take(5) {
            if snapshot.find(SymbolKind::Sprite, &sprite).is_some() {
                continue;
            }
            diagnostics.push(warning(
                "EVENT_WRITE_PICTURE_UNDEFINED",
                format!("The sprite {sprite} is not defined, so the event shows no picture"),
                json!({ "sprite": sprite }),
            ));
            missing_picture.push(sprite);
        }
    }
    let (diff, truncated) = preview_diff(before.as_deref(), &plan.text, &plan.path);
    let mut data = Map::new();
    data.insert("operation".into(), json!(plan.operation.name()));
    data.insert("id".into(), json!(plan.id));
    data.insert("kind".into(), json!(plan.kind));
    data.insert("path".into(), json!(plan.path));
    data.insert("diff".into(), json!(diff));
    data.insert("diffTruncated".into(), json!(truncated));
    data.insert("untouchedDefinitions".into(), json!(plan.untouched_definitions));
    data.insert("namespaceAdded".into(), json!(plan.namespace_added));
    if flag(&arguments, "chain") {
        let reason = "ENGINE_UNAVAILABLE: the Rust event chain comparison is not available yet";
        data.insert("chain".into(), json!({ "computed": false, "reason": reason }));
        let mut unavailable = warning(
            "EVENT_WRITE_CHAIN_UNAVAILABLE",
            format!("The effect on the event chains could not be computed ({reason}); the edit is not affected"),
            json!({}),
        );
        unavailable.details = None;
        diagnostics.push(unavailable);
    }
    data.insert("missing".into(), json!({ "localisation": missing_localisation, "picture": missing_picture }));
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {}", plan.operation.name(), plan.id),
        operation_data: json!({ "id": plan.id, "kind": plan.kind }),
        operation_id: format!("event-{}", plan.operation.name()),
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
