//! `tool.doctrine_write`: add, replace or remove one grand doctrine, track or subdoctrine.
//!
//! Ported from `src/hoi4_agent_tools/doctrine/write-operations.ts` (`kindOfPath`, `targetFile`,
//! `referencesOf`, `computeDoctrineWrite`, `previewDoctrineWrite`, `prepareDoctrineWrite`,
//! `completeDoctrineWrite`), commit `b55a8aad`.

use hoi4_core::diagnostics::Diagnostic;
use hoi4_engine::symbol_index::{ScannedFile, SymbolKind};
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{Snapshot, normalized, read};
use super::{distinct, flag, malformed, named, names, parse_request, plan_input, preview_diff, probe, same_bytes, scalar_in, text, warning};
use crate::doctrine::{self, DoctrineWriteInput};
use crate::source::{Value as Node, WriteResult, assignments, fail};

const PATTERNS: [&str; 4] = ["common/doctrines/**/*.txt", "interface/**/*.gfx", "localisation/english/**/*.{yml,yaml}", "localisation/*.{yml,yaml}"];
const MAX_TRACKS: usize = 20;

/// `KINDS`: the kind name, its folder and the index kind of its definitions.
const KINDS: [(&str, &str, SymbolKind); 3] = [
    ("grand_doctrine", "common/doctrines/grand_doctrines/", SymbolKind::GrandDoctrine),
    ("track", "common/doctrines/tracks/", SymbolKind::DoctrineTrack),
    ("subdoctrine", "common/doctrines/subdoctrines/", SymbolKind::Subdoctrine),
];

const SPEC: Spec = Spec {
    operation_kind: "doctrine-changes",
    check_slug: "doctrine",
    noun: "doctrine file",
    preview_code: "DOCTRINE_WRITE_PREVIEW",
    applied_code: "DOCTRINE_WRITE_APPLIED",
    unchanged_code: "DOCTRINE_WRITE_UNCHANGED",
    blocked_code: "DOCTRINE_WRITE_BLOCKED",
    inline_paths: 8,
    nothing_code: None,
};

fn kind_of_path(path: &str) -> Option<&'static str> {
    let lower = normalized(path);
    KINDS.iter().find(|(_, directory, _)| lower.starts_with(directory)).map(|(name, _, _)| *name)
}

fn directory_of(kind: &str) -> &'static str {
    KINDS.iter().find(|(name, _, _)| *name == kind).map(|(_, directory, _)| *directory).unwrap_or("")
}

fn index_kind(kind: &str) -> SymbolKind {
    KINDS.iter().find(|(name, _, _)| *name == kind).map(|(_, _, index)| *index).unwrap_or(SymbolKind::GrandDoctrine)
}

enum Target<'a> {
    File(&'a ScannedFile, &'static str),
    New(String, &'static str),
}

impl Target<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Target::File(_, kind) | Target::New(_, kind) => kind,
        }
    }
}

fn name_of(kind: &str) -> &'static str {
    KINDS.iter().find(|(name, _, _)| *name == kind).map(|(name, _, _)| *name).unwrap_or("track")
}

fn target<'a>(snapshot: &Snapshot, arguments: &Map<String, Value>, files: &[&'a ScannedFile]) -> WriteResult<Target<'a>> {
    let operation = text(arguments, "operation").unwrap_or_default();
    let id = text(arguments, "id").unwrap_or_default();
    let wanted_kind = text(arguments, "kind");
    if let Some(file) = text(arguments, "file") {
        if let Some(found) = named(files, file) {
            if operation == "add" && flag(arguments, "createFile") {
                return fail(
                    "DOCTRINE_WRITE_FILE_EXISTS",
                    format!("{} already exists; drop createFile to add to it", found.relative),
                    json!({ "file": found.relative }),
                );
            }
            let kind = kind_of_path(&found.relative).unwrap_or("track");
            if let Some(wanted) = wanted_kind
                && wanted != kind
            {
                return fail(
                    "DOCTRINE_WRITE_KIND_MISMATCH",
                    format!("{} holds {kind} definitions, not {wanted}", found.relative),
                    json!({ "file": found.relative, "kind": kind }),
                );
            }
            return Ok(Target::File(found, name_of(kind)));
        }
        if operation != "add" || !flag(arguments, "createFile") {
            let hint = if operation == "add" { "; pass createFile: true to create it" } else { "" };
            return fail(
                "DOCTRINE_WRITE_FILE_NOT_FOUND",
                format!("{file} is not a doctrine file of the mod{hint}"),
                json!({ "file": file, "files": names(files, 20) }),
            );
        }
        let Some(kind) = wanted_kind.or_else(|| kind_of_path(file)) else {
            return fail("DOCTRINE_WRITE_KIND_REQUIRED", "a new file needs kind, or a path under grand_doctrines, tracks or subdoctrines", json!({}));
        };
        let kind = name_of(kind);
        let path = file.replace('\\', "/");
        let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
        let bad = path.split('/').any(|part| part.is_empty() || part == "." || part == "..");
        if !normalized(&path).starts_with(directory_of(kind)) || !path.to_lowercase().ends_with(".txt") || bad {
            return fail(
                "DOCTRINE_WRITE_FILE_INVALID",
                format!("{file} is not a .txt file under {}, so a new {kind} file cannot go there", directory_of(kind)),
                json!({ "file": file, "kind": kind }),
            );
        }
        return Ok(Target::New(path, kind));
    }
    if operation == "add" {
        let Some(kind) = wanted_kind else {
            return fail("DOCTRINE_WRITE_KIND_REQUIRED", "add needs kind, or file naming where it goes", json!({}));
        };
        let kind = name_of(kind);
        let in_mod = snapshot.in_mod(index_kind(kind), id);
        if let Some(first) = in_mod.first() {
            return fail("DOCTRINE_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": first }));
        }
        let of_kind: Vec<&ScannedFile> = files.iter().copied().filter(|file| kind_of_path(&file.relative) == Some(kind)).collect();
        if of_kind.len() == 1 {
            return Ok(Target::File(of_kind[0], kind));
        }
        let message = if of_kind.is_empty() {
            format!("The mod has no {kind} file; name a new one with file and createFile: true")
        } else {
            format!("{} files of the mod hold {kind} definitions; name one with file", of_kind.len())
        };
        return fail("DOCTRINE_WRITE_FILE_REQUIRED", message, json!({ "files": names(files, 20) }));
    }
    let mut found: Vec<(&'static str, String)> = Vec::new();
    for (kind, _, index) in KINDS {
        for (_, path) in snapshot.find_all(index, id) {
            found.push((kind, path.to_owned()));
        }
    }
    let in_mod: Vec<&(&'static str, String)> = found.iter().filter(|(_, path)| path.starts_with("mod:")).collect();
    if in_mod.is_empty() {
        if let Some((_, path)) = found.first() {
            return fail(
                "DOCTRINE_WRITE_NOT_IN_MOD",
                format!("{id} is defined in the game files, not in the mod; add it to a mod file to override it"),
                json!({ "id": id, "path": path }),
            );
        }
        return fail("DOCTRINE_WRITE_NOT_FOUND", format!("{id} is not defined"), json!({ "id": id }));
    }
    let all_paths: Vec<&str> = in_mod.iter().map(|(_, path)| path.as_str()).collect();
    let paths = distinct(&all_paths);
    if paths.len() > 1 {
        return fail("DOCTRINE_WRITE_FILE_REQUIRED", format!("{id} is defined in {} files; name one with file", paths.len()), json!({ "files": paths }));
    }
    match files.iter().find(|file| file.display == paths[0]) {
        Some(file) => Ok(Target::File(file, in_mod[0].0)),
        None => fail("DOCTRINE_WRITE_NOT_FOUND", format!("{id} is not in an active mod file"), json!({ "path": paths[0] })),
    }
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let snapshot = Snapshot::scan(&workspace, &PATTERNS)?;
    let files = snapshot.mod_files(|relative| relative.to_lowercase().ends_with(".txt") && kind_of_path(relative).is_some());
    let operation = text(&arguments, "operation").unwrap_or_default().to_owned();
    let id = text(&arguments, "id").unwrap_or_default().to_owned();
    let target = target(&snapshot, &arguments, &files)?;
    let kind = target.kind();
    let input: DoctrineWriteInput =
        serde_json::from_value(plan_input(&arguments, &["operation", "id", "body"])).map_err(|error| malformed("doctrine", error))?;
    let (plan, before) = match &target {
        Target::File(file, _) => {
            let content = read(file)?;
            (doctrine::plan_doctrine_write(&content.bytes, &file.relative, &input)?, Some(content.bytes))
        }
        Target::New(path, _) => {
            if let Some(path) = snapshot.in_mod(index_kind(kind), &id).first() {
                return fail("DOCTRINE_WRITE_DUPLICATE_ID", format!("{id} is already defined in the mod"), json!({ "id": id, "path": path }));
            }
            (doctrine::plan_new_doctrine_file(path, &input)?, None)
        }
    };
    let mut missing = (Vec::<String>::new(), Vec::<String>::new(), Vec::<String>::new(), Vec::<String>::new());
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    if operation != "remove"
        && let Some(body) = text(&arguments, "body")
    {
        let references = probe(&id, body, |block| {
            let mut tracks = Vec::new();
            for list in assignments(block, Some("tracks")) {
                if let Node::Block(inner) = &list.value {
                    for entry in &inner.entries {
                        if let crate::source::Item::Scalar(scalar) = entry {
                            tracks.push(scalar.value.to_string());
                        }
                    }
                }
            }
            (scalar_in(block, "name"), scalar_in(block, "icon"), scalar_in(block, "folder"), tracks)
        })
        .unwrap_or((None, None, None, Vec::new()));
        let (name, icon, folder, tracks) = references;
        if let Some(name) = name
            && snapshot.find(SymbolKind::Localisation, &format!("l_english:{name}")).is_none()
        {
            diagnostics.push(warning(
                "DOCTRINE_WRITE_LOCALISATION_MISSING",
                format!("No English text is defined for the localisation key {name}; hoi4.localisation_write adds it"),
                json!({ "key": name }),
            ));
            missing.0.push(name);
        }
        if let Some(icon) = icon
            && snapshot.find(SymbolKind::Sprite, &icon).is_none()
        {
            diagnostics.push(warning(
                "DOCTRINE_WRITE_ICON_UNDEFINED",
                format!("The sprite {icon} is not defined, so the doctrine shows no icon"),
                json!({ "sprite": icon }),
            ));
            missing.1.push(icon);
        }
        if let Some(folder) = folder
            && snapshot.find(SymbolKind::DoctrineFolder, &folder).is_none()
        {
            diagnostics.push(warning(
                "DOCTRINE_WRITE_FOLDER_UNDEFINED",
                format!("No doctrine folder {folder} is defined, so the doctrine has no tree to sit in"),
                json!({ "folder": folder }),
            ));
            missing.2.push(folder);
        }
        for track in tracks.into_iter().take(MAX_TRACKS) {
            if snapshot.find(SymbolKind::DoctrineTrack, &track).is_some() {
                continue;
            }
            diagnostics.push(warning(
                "DOCTRINE_WRITE_TRACK_UNDEFINED",
                format!("The track {track} that the doctrine lists is not defined"),
                json!({ "track": track }),
            ));
            missing.3.push(track);
        }
    }
    let (diff, truncated) = preview_diff(before.as_deref(), &plan.text, &plan.path);
    let mut data = Map::new();
    data.insert("operation".into(), json!(plan.operation.name()));
    data.insert("id".into(), json!(plan.id));
    data.insert("kind".into(), json!(kind));
    data.insert("path".into(), json!(plan.path));
    data.insert("diff".into(), json!(diff));
    data.insert("diffTruncated".into(), json!(truncated));
    data.insert("untouchedDefinitions".into(), json!(plan.untouched_definitions));
    data.insert("missing".into(), json!({ "localisation": missing.0, "icon": missing.1, "folder": missing.2, "track": missing.3 }));
    let prepared = Prepared {
        unchanged: same_bytes(before.as_deref(), &plan.bytes),
        proposed: vec![plan.path.clone()],
        summary: format!("{} {}", plan.operation.name(), plan.id),
        operation_data: json!({ "id": plan.id, "kind": kind }),
        operation_id: format!("doctrine-{}", plan.operation.name()),
        changes: vec![Change { path: plan.path.clone(), before, after: plan.bytes, delete: false }],
        data,
        diagnostics,
    };
    finish(&workspace, &SPEC, flag(&arguments, "apply"), prepared)
}
