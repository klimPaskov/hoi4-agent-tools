//! `hoi4.compat_check`: one mod against another in both load orders (mode `mod`), and what a game
//! patch changed under the mod's overrides (mode `patch`).
//!
//! Adapted from `src/hoi4_agent_tools/reference/compat.ts` and `compat-patch.ts`. The check runs
//! the engine's `check` analysis in process, as the TypeScript server ran `hoi4-engine check`.
//! The server resolves the other mod and passes it as `arguments.otherWorkspace`.

use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use hoi4_engine::findings::Severity;
use hoi4_engine::{Analysis, Vocabulary, Workspace, WorkspaceOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::paths::{canonical, is_within, normalise};
use crate::util::{
    ToolError, ToolOutcome, arg_str, arg_u64, arguments, compare_code_units, envelope, js_trim, registration_kind, set_check, truncate_utf16, utf16_len,
    workspace_of,
};

/// The data of a result stays well under the 32 KiB tool result limit.
pub const COMPAT_DATA_BUDGET_BYTES: usize = 24_000;
const MESSAGE_LIMIT: usize = 400;
const REPLACE_FILES_SHOWN: usize = 5;

pub const SNAPSHOT_SCHEMA: &str = "hoi4-compat-snapshot/1";
pub const SNAPSHOT_FOLDER: &str = "compat-snapshots";
pub const MAX_COPIED_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SNAPSHOT_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_SNAPSHOTS: usize = 3;
const MAX_SNAPSHOT_FILES: usize = 20_000;
const HUNK_CONTEXT: usize = 3;
const HUNK_GAP: usize = 6;
const HUNK_MAX_LINES: usize = 40;
const HUNK_MAX_CHARS: usize = 1_500;
const HUNK_LINE_CHARS: usize = 160;
const DIFF_CELL_LIMIT: usize = 4_000_000;
const TEXT_SNIFF_BYTES: usize = 8_192;

// ---------------------------------------------------------------------------------------------
// The engine's check report

/// One `hoi4-engine check` of a mod, as the JSON report the tools read.
pub fn run_check(mod_root: &Path, game: Option<&str>, dependencies: &[String], include_dlc: bool) -> Result<Value, ToolError> {
    // The command line falls back to HOI4_GAME_DIR and ignores a game folder that does not exist.
    let game = game.map(PathBuf::from).or_else(|| std::env::var_os("HOI4_GAME_DIR").map(PathBuf::from)).filter(|path| path.is_dir());
    if !mod_root.is_dir() {
        return Err(ToolError::new("ENGINE_INVALID_REQUEST", format!("mod folder {} does not exist", mod_root.display())));
    }
    let dependencies: Vec<PathBuf> = dependencies.iter().map(PathBuf::from).collect();
    if let Some(missing) = dependencies.iter().find(|path| !path.is_dir()) {
        return Err(ToolError::new("ENGINE_INVALID_REQUEST", format!("dependency folder {} does not exist", missing.display())));
    }
    let options = WorkspaceOptions { game, include_dlc, dependencies, target: Some(mod_root.to_path_buf()) };
    let vocabulary = options.game.as_deref().map(Vocabulary::from_game).unwrap_or_default();
    let analysis = Analysis::run(Workspace::load(&options), vocabulary);
    let report = hoi4_engine::report::build(&analysis, None, Severity::Error, &|_| None);
    serde_json::to_value(&report).map_err(|error| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine report cannot be read: {error}")))
}

fn layers(report: &Value) -> &[Value] {
    report["inputs"]["layers"].as_array().map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

// ---------------------------------------------------------------------------------------------
// Mode mod

/// Collapse white space, trim and cut to `limit` UTF-16 units with an ellipsis.
pub fn clip(input: &str, limit: usize) -> String {
    let mut single = String::new();
    let mut in_space = false;
    for character in input.chars() {
        if crate::util::is_js_space(character) {
            if !in_space {
                single.push(' ');
            }
            in_space = true;
        } else {
            single.push(character);
            in_space = false;
        }
    }
    let single = js_trim(&single);
    if utf16_len(single) <= limit { single.to_owned() } else { format!("{}…", truncate_utf16(single, limit - 1)) }
}

/// Keep the first `limit` items and count the rest.
pub fn bounded(items: Vec<Value>, limit: usize) -> Value {
    json!({ "count": items.len(), "omitted": items.len().saturating_sub(limit), "items": items.into_iter().take(limit).collect::<Vec<_>>() })
}

/// Build a result with the largest list limit (at most `limit`) whose JSON stays within the budget.
pub fn fit_to_budget(build: impl Fn(usize) -> Value, limit: usize, budget: usize) -> Value {
    let mut current = limit;
    let mut data = build(current);
    while current > 0 && serde_json::to_string(&data).map_or(0, |text| text.len()) > budget {
        current = if current > 4 { current / 2 } else { current - 1 };
        data = build(current);
    }
    data
}

fn severity_rank(finding: &Value) -> u8 {
    match text(finding, "severity") {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

fn sort_findings(items: &mut [Value]) {
    items.sort_by(|left, right| {
        severity_rank(left)
            .cmp(&severity_rank(right))
            .then_with(|| compare_code_units(text(left, "code"), text(right, "code")))
            .then_with(|| compare_code_units(text(left, "path"), text(right, "path")))
            .then_with(|| compare_code_units(left["subject"].as_str().unwrap_or(""), right["subject"].as_str().unwrap_or("")))
            .then_with(|| compare_code_units(text(left, "message"), text(right, "message")))
    });
}

fn to_finding(finding: &Value) -> Value {
    json!({
        "code": finding["code"],
        "severity": finding["severity"],
        "subject": finding["subject"].as_str(),
        "layer": finding["layer"],
        "path": finding["path"],
        "message": clip(text(finding, "message"), MESSAGE_LIMIT),
    })
}

fn mod_ref(workspace: &ToolWorkspace) -> Value {
    json!({ "id": workspace.id, "name": workspace.name })
}

/// The engine's layer names for the pair: the checked mod is the last layer, the other mod just before it.
pub fn pair_layer_names(report: &Value) -> Result<(String, String), ToolError> {
    let all = layers(report);
    let second = all.last();
    let first = if all.len() >= 2 { all.get(all.len() - 2) } else { None };
    match (first, second) {
        (Some(first), Some(second)) if text(second, "kind") == "mod" && text(first, "kind") == "dependency" => {
            Ok((text(first, "name").to_owned(), text(second, "name").to_owned()))
        }
        _ => Err(ToolError::new("COMPAT_ENGINE_LAYERS", "The engine report does not list the two mods as the last two layers")),
    }
}

struct LoadOrderInput<'a> {
    report: &'a Value,
    first: Value,
    second: Value,
    /// Files the first mod ships directly in each folder the second mod replaces.
    replace_path_files: &'a [(String, Vec<String>)],
}

struct LoadOrder {
    first: Value,
    second: Value,
    errors: u64,
    warnings: u64,
    same_file_count: usize,
    replace_drop_count: usize,
    json: Value,
}

fn summarise_load_order(input: &LoadOrderInput<'_>, limit: usize) -> Result<LoadOrder, ToolError> {
    let (first_name, _) = pair_layer_names(input.report)?;
    let first_marker = format!(" {first_name}:");
    let findings: &[Value] = input.report["findings"].as_array().map_or(&[], Vec::as_slice);
    let involves_first = |finding: &Value| text(finding, "message").contains(&first_marker);
    let prefix = format!("{first_name}:");
    let mut same_file: Vec<(String, Value)> = input.report["overrides"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["replaced"].as_array().is_some_and(|list| list.iter().any(|replaced| replaced.as_str().is_some_and(|name| name.starts_with(&prefix))))
        })
        .map(|entry| (text(entry, "path").to_owned(), json!({ "path": entry["path"], "winner": input.second["name"] })))
        .collect();
    same_file.sort_by(|left, right| compare_code_units(&left.0, &right.0));
    let same_file: Vec<Value> = same_file.into_iter().map(|(_, value)| value).collect();

    let duplicate_marker = format!("dependency {first_name} in ");
    let mut duplicates: Vec<Value> = findings
        .iter()
        .filter(|finding| text(finding, "code") == "LINT_DUPLICATE_ACROSS_LAYERS" && text(finding, "message").contains(&duplicate_marker))
        .map(to_finding)
        .collect();
    sort_findings(&mut duplicates);
    let dropped_codes: HashSet<&str> =
        ["OVERRIDE_DROPS_DEFINITION", "OVERRIDE_DROPS_ON_ACTION_HOOK", "OVERRIDE_BREAKS_REFERENCE", "OVERRIDE_CASE_ONLY_SHADOW"].into();
    let mut dropped: Vec<Value> = findings
        .iter()
        .filter(|finding| {
            dropped_codes.contains(text(finding, "code"))
                && text(finding, "severity") != "info"
                && if text(finding, "code") == "OVERRIDE_BREAKS_REFERENCE" { text(finding, "message").contains(&first_marker) } else { involves_first(finding) }
        })
        .map(to_finding)
        .collect();
    sort_findings(&mut dropped);
    let mut replace_drops: Vec<(String, usize, Vec<String>)> = input
        .replace_path_files
        .iter()
        .filter(|(_, files)| !files.is_empty())
        .map(|(folder, files)| (folder.clone(), files.len(), files.iter().take(REPLACE_FILES_SHOWN).cloned().collect()))
        .collect();
    replace_drops.sort_by(|left, right| compare_code_units(&left.0, &right.0));
    let dropped_files: usize = replace_drops.iter().map(|drop| drop.1).sum();
    let count = |items: &[Value], severity: &str| items.iter().filter(|item| text(item, "severity") == severity).count();
    let errors = (count(&duplicates, "error") + count(&dropped, "error")) as u64;
    let warnings = (count(&duplicates, "warning") + count(&dropped, "warning") + dropped_files) as u64;
    let same_file_count = same_file.len();
    let replace_drop_count = replace_drops.len();
    let replace_values: Vec<Value> =
        replace_drops.into_iter().map(|(folder, file_count, files)| json!({ "folder": folder, "fileCount": file_count, "files": files })).collect();
    let json = json!({
        "first": input.first,
        "second": input.second,
        "errors": errors,
        "warnings": warnings,
        "sameFile": bounded(same_file, limit),
        "duplicateDefinitions": bounded(duplicates, limit),
        "dropped": bounded(dropped, limit),
        "replacePathDrops": bounded(replace_values, limit),
    });
    Ok(LoadOrder { first: input.first.clone(), second: input.second.clone(), errors, warnings, same_file_count, replace_drop_count, json })
}

fn compare_load_orders(a: &LoadOrder, b: &LoadOrder) -> (&'static str, Value, String) {
    let clashes = [a, b].iter().any(|order| order.same_file_count as u64 + order.errors + order.warnings + order.replace_drop_count as u64 > 0);
    let verdict = if clashes { "conflicts" } else { "no_conflicts" };
    let difference = if a.errors as i64 - b.errors as i64 != 0 { a.errors as i64 - b.errors as i64 } else { a.warnings as i64 - b.warnings as i64 };
    let (winner, loser) = if difference == 0 {
        (None, a)
    } else if difference < 0 {
        (Some(a), b)
    } else {
        (Some(b), a)
    };
    let less_loss = match winner {
        Some(winner) if clashes => {
            json!({ "loadsLast": winner.second, "errors": winner.errors, "warnings": winner.warnings, "otherOrderErrors": loser.errors, "otherOrderWarnings": loser.warnings })
        }
        _ => Value::Null,
    };
    let describe = |order: &LoadOrder| {
        format!(
            "{} after {}: {} errors, {} warnings, {} files at the same path",
            text(&order.second, "name"),
            text(&order.first, "name"),
            order.errors,
            order.warnings,
            order.same_file_count
        )
    };
    let summary = if verdict == "no_conflicts" {
        format!("No conflicts between {} and {} in either load order.", text(&a.first, "name"), text(&a.second, "name"))
    } else {
        let tail = match winner {
            Some(winner) if clashes => format!(
                "Loading {} last loses less ({} errors and {} warnings, against {} and {}).",
                text(&winner.second, "name"),
                winner.errors,
                winner.warnings,
                loser.errors,
                loser.warnings
            ),
            _ => "Both load orders lose the same number of errors and warnings.".to_owned(),
        };
        format!("Conflicts. {}. {}. {tail}", describe(a), describe(b))
    };
    (verdict, less_loss, clip(&summary, 600))
}

/// A descriptor's replace_path as a folder below the mod root, or `None` when it is not one.
fn replace_folder(raw: &str) -> Option<String> {
    let slashed = raw.replace('\\', "/");
    let folder = slashed.trim_matches('/');
    if folder.is_empty() || folder.contains('\0') || folder.contains(':') {
        return None;
    }
    if folder.split('/').any(|segment| segment.is_empty() || segment == "." || segment == "..") {
        return None;
    }
    Some(folder.to_owned())
}

/// Files a mod ships directly in the folders another mod replaces; only plain files count.
pub fn shipped_in_folders(root: &Path, folders: &[String]) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in folders {
        let Some(folder) = replace_folder(raw) else { continue };
        if !seen.insert(folder.to_lowercase()) {
            continue;
        }
        let directory = folder.split('/').fold(root.to_path_buf(), |path, part| path.join(part));
        let Ok(real) = canonical(&directory) else { continue };
        if !is_within(root, &real) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&real) else { continue };
        let mut files: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        files.sort_by(|a, b| compare_code_units(a, b));
        if !files.is_empty() {
            found.push((folder, files));
        }
    }
    found
}

fn replace_paths_of_last(report: &Value) -> Vec<String> {
    layers(report)
        .last()
        .and_then(|layer| layer["replace_paths"].as_array())
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Both mods may name a shared dependency; each is loaded once, before the pair.
fn dependencies_for(checked: &ToolWorkspace, loaded_before: &ToolWorkspace) -> Vec<String> {
    let mut list: Vec<String> =
        checked.dependency_roots.iter().filter(|root| **root != loaded_before.mod_root && **root != checked.mod_root).cloned().collect();
    list.push(loaded_before.mod_root.clone());
    let mut seen = HashSet::new();
    list.retain(|root| seen.insert(root.clone()));
    list
}

fn other_workspace(args: &Map<String, Value>, workspace: &ToolWorkspace) -> Result<ToolWorkspace, ToolError> {
    let Some(raw) = args.get("otherWorkspace") else {
        return Err(ToolError::new("COMPAT_OTHER_NOT_RESOLVED", "The server did not resolve the other mod"));
    };
    let other: ToolWorkspace = serde_json::from_value(raw.clone())
        .map_err(|error| ToolError::new("COMPAT_OTHER_NOT_RESOLVED", format!("The other workspace is malformed: {error}")))?;
    if registration_kind(&other) != "mod" {
        return Err(ToolError::new("COMPAT_OTHER_NOT_A_MOD", "The other workspace is not a mod"));
    }
    if other.id == workspace.id {
        return Err(ToolError::new("COMPAT_OTHER_IS_SELF", "The other mod is the mod being checked"));
    }
    Ok(other)
}

fn check_mod(workspace: &ToolWorkspace, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let started = Instant::now();
    let other = other_workspace(args, workspace)?;
    let limit = arg_u64(args, "limit", 10) as usize;
    let include_dlc = !workspace.dlc_layers.is_empty();
    let game = workspace.game_root.as_deref();
    let run = |checked: &ToolWorkspace, before: &ToolWorkspace| run_check(Path::new(&checked.mod_root), game, &dependencies_for(checked, before), include_dlc);
    // The pair is read in both orders; the engine runs are independent.
    let (other_first, workspace_first) = std::thread::scope(|scope| {
        let left = scope.spawn(|| run(workspace, &other));
        let right = scope.spawn(|| run(&other, workspace));
        (left.join().expect("a check thread"), right.join().expect("a check thread"))
    });
    let (other_first, workspace_first) = (other_first?, workspace_first?);
    let replace_by_workspace = shipped_in_folders(Path::new(&other.mod_root), &replace_paths_of_last(&other_first));
    let replace_by_other = shipped_in_folders(Path::new(&workspace.mod_root), &replace_paths_of_last(&workspace_first));
    // A failure inside the budget loop would be repeated for every limit, so check it once first.
    summarise_load_order(
        &LoadOrderInput { report: &other_first, first: mod_ref(&other), second: mod_ref(workspace), replace_path_files: &replace_by_workspace },
        limit,
    )?;
    let build = |limit: usize| -> Value {
        let first = summarise_load_order(
            &LoadOrderInput { report: &other_first, first: mod_ref(&other), second: mod_ref(workspace), replace_path_files: &replace_by_workspace },
            limit,
        )
        .expect("checked");
        let second = summarise_load_order(
            &LoadOrderInput { report: &workspace_first, first: mod_ref(workspace), second: mod_ref(&other), replace_path_files: &replace_by_other },
            limit,
        )
        .expect("checked");
        let (verdict, less_loss, summary) = compare_load_orders(&first, &second);
        json!({
            "mode": "mod",
            "workspace": mod_ref(workspace),
            "other": mod_ref(&other),
            "verdict": verdict,
            "lessLoss": less_loss,
            "summary": summary,
            "loadOrders": [first.json, second.json],
            "notes": [
                "Only findings that involve both mods are listed. Findings about one mod and the game are left out.",
                "A file at the same path replaces the whole file of the mod that loads first. What it drops is listed under dropped.",
                "Errors and warnings count every duplicate definition, every dropped or broken definition and every file a replace_path unloads, not only the ones listed.",
            ],
            "durationMs": started.elapsed().as_millis() as u64,
        })
    };
    Ok(fit_to_budget(build, limit, COMPAT_DATA_BUDGET_BYTES))
}

// ---------------------------------------------------------------------------------------------
// Mode patch: snapshots

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotFile {
    layer: String,
    path: String,
    sha256: String,
    size: u64,
    /// The file looks like text (no NUL byte in its start).
    text: bool,
    /// A copy of the file is stored for diffing.
    copied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    build: String,
    sequence: u64,
    /// Files beyond the per-snapshot file limit, not recorded.
    unrecorded: u64,
    files: Vec<SnapshotFile>,
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    fn valid(&self) -> bool {
        self.schema == SNAPSHOT_SCHEMA
            && (1..=64).contains(&utf16_len(&self.build))
            && self.sequence >= 1
            && self.files.len() <= MAX_SNAPSHOT_FILES
            && self.files.iter().all(|file| utf16_len(&file.layer) <= 512 && utf16_len(&file.path) <= 1024 && is_hex(&file.sha256, 64))
    }
}

struct StoredSnapshot {
    manifest: Manifest,
    directory: PathBuf,
    bytes: u64,
}

fn sha256_text(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn directory_key(build: &str) -> String {
    sha256_text(build)[..16].to_owned()
}

/// A vanilla file the mod overrides.
#[derive(Clone, Debug)]
pub struct VanillaFile {
    pub layer: String,
    /// Relative to the layer root, forward slashes.
    pub path: String,
    pub absolute: PathBuf,
}

fn safe_relative(raw: &str) -> Option<String> {
    replace_folder(raw)
}

/// The game and DLC files the mod replaces: the `replaced` side of the check's override entries,
/// and the files the game and DLCs ship directly in the mod's replace_path folders.
pub fn overridden_vanilla_files(report: &Value) -> Vec<VanillaFile> {
    let all = layers(report);
    let vanilla: Vec<&Value> = all.iter().filter(|layer| matches!(text(layer, "kind"), "game" | "dlc")).collect();
    let mut found: Vec<VanillaFile> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    let mut add = |layer: &Value, relative: String| {
        let key = format!("{}\0{relative}", text(layer, "name"));
        if keys.insert(key) {
            let absolute = relative.split('/').fold(PathBuf::from(text(layer, "path")), |path, part| path.join(part));
            found.push(VanillaFile { layer: text(layer, "name").to_owned(), path: relative, absolute });
        }
    };
    for entry in report["overrides"].as_array().into_iter().flatten() {
        for replaced in entry["replaced"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let Some(layer) = vanilla.iter().find(|layer| replaced.starts_with(&format!("{}:", text(layer, "name")))) else { continue };
            if let Some(relative) = safe_relative(&replaced[text(layer, "name").len() + 1..]) {
                add(layer, relative);
            }
        }
    }
    let module = all.iter().rev().find(|layer| text(layer, "kind") == "mod");
    let mut seen: HashSet<String> = HashSet::new();
    for raw in module.and_then(|layer| layer["replace_paths"].as_array()).into_iter().flatten().filter_map(Value::as_str) {
        if !seen.insert(raw.to_owned()) {
            continue;
        }
        let Some(folder) = safe_relative(raw) else { continue };
        for layer in &vanilla {
            let layer_path = PathBuf::from(text(layer, "path"));
            let directory = folder.split('/').fold(layer_path.clone(), |path, part| path.join(part));
            let Ok(real) = canonical(&directory) else { continue };
            if !is_within(&layer_path, &real) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&real) else { continue };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                    add(layer, format!("{folder}/{}", entry.file_name().to_string_lossy()));
                }
            }
        }
    }
    found.sort_by(|left, right| compare_code_units(&left.layer, &right.layer).then_with(|| compare_code_units(&left.path, &right.path)));
    found
}

/// The path of an existing or future descendant with its existing part resolved, like `canonicalPath`.
fn canonical_lenient(path: &Path) -> PathBuf {
    let absolute = normalise(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = absolute.clone();
    loop {
        if let Ok(real) = canonical(&cursor) {
            return suffix.iter().rev().fold(real, |path, part| path.join(part));
        }
        let Some(parent) = cursor.parent().map(Path::to_path_buf) else { return absolute };
        let Some(name) = cursor.file_name().map(std::ffi::OsString::from) else { return absolute };
        suffix.push(name);
        cursor = parent;
    }
}

fn snapshots_root(cache_root: &Path) -> Result<PathBuf, ToolError> {
    let candidate = canonical_lenient(&cache_root.join(SNAPSHOT_FOLDER));
    if !is_within(cache_root, &candidate) {
        return Err(ToolError::new("PATH_GENERATED_ROOT_ESCAPE", "Generated storage path escapes its configured root"));
    }
    Ok(candidate)
}

fn directory_size(directory: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(directory.join("files")) else { return 0 };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
}

/// Every valid snapshot in the cache folder, newest first. A damaged one is ignored.
fn list_snapshots(cache_root: &Path) -> Result<Vec<StoredSnapshot>, ToolError> {
    let root = snapshots_root(cache_root)?;
    let Ok(entries) = std::fs::read_dir(&root) else { return Ok(Vec::new()) };
    let mut snapshots: Vec<StoredSnapshot> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_hex(&name, 16) {
            continue;
        }
        let directory = root.join(&name);
        let Ok(raw) = std::fs::read(directory.join("manifest.json")) else { continue };
        let Ok(manifest) = serde_json::from_slice::<Manifest>(&raw) else { continue };
        if !manifest.valid() || directory_key(&manifest.build) != name {
            continue;
        }
        let bytes = directory_size(&directory);
        snapshots.push(StoredSnapshot { manifest, directory, bytes });
    }
    snapshots.sort_by(|left, right| right.manifest.sequence.cmp(&left.manifest.sequence));
    Ok(snapshots)
}

struct Hashed {
    sha256: String,
    size: u64,
    text: bool,
    content: Option<Vec<u8>>,
}

fn hash_file(file: &Path, max_copied: u64) -> Option<Hashed> {
    let info = std::fs::metadata(file).ok()?;
    if !info.is_file() {
        return None;
    }
    if info.len() <= max_copied {
        let content = std::fs::read(file).ok()?;
        return Some(Hashed {
            sha256: Sha256::digest(&content).iter().map(|byte| format!("{byte:02x}")).collect(),
            size: content.len() as u64,
            text: !content[..content.len().min(TEXT_SNIFF_BYTES)].contains(&0),
            content: Some(content),
        });
    }
    let mut reader = std::fs::File::open(file).ok()?;
    let mut hash = Sha256::new();
    let mut head: Vec<u8> = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        if head.len() < TEXT_SNIFF_BYTES {
            let room = TEXT_SNIFF_BYTES - head.len();
            head.extend_from_slice(&buffer[..read.min(room)]);
        }
    }
    Some(Hashed { sha256: hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect(), size: info.len(), text: !head.contains(&0), content: None })
}

struct Recorded {
    manifest: Manifest,
    bytes: u64,
    pruned: Vec<String>,
}

fn remove_below(root: &Path, directory: &Path) {
    // Only folders inside the snapshot storage are ever removed.
    if directory != root && is_within(root, directory) {
        let _ = std::fs::remove_dir_all(directory);
    }
}

/// Store the snapshot of `build` and prune the oldest beyond three. A snapshot of the same build
/// is replaced; the new one is written beside the others and renamed into place.
fn record_snapshot(cache_root: &Path, build: &str, files: &[VanillaFile], max_copied: u64, max_bytes: u64) -> Result<Recorded, ToolError> {
    let root = snapshots_root(cache_root)?;
    std::fs::create_dir_all(&root).map_err(|error| ToolError::new("INTERNAL_ERROR", format!("cannot create the snapshot folder: {error}")))?;
    let existing = list_snapshots(cache_root)?;
    let sequence = existing.iter().map(|snapshot| snapshot.manifest.sequence).max().unwrap_or(0) + 1;
    let key = directory_key(build);
    let nonce = sha256_text(&format!("{}{:?}", std::process::id(), std::time::SystemTime::now()));
    let staging = root.join(format!(".writing-{key}-{}", &nonce[..12]));
    let io = |error: std::io::Error| ToolError::new("INTERNAL_ERROR", format!("cannot write the snapshot: {error}"));
    std::fs::create_dir_all(staging.join("files")).map_err(io)?;
    let result = (|| -> Result<Recorded, ToolError> {
        let mut recorded: Vec<SnapshotFile> = Vec::new();
        let mut stored: HashSet<String> = HashSet::new();
        let mut copied_bytes = 0u64;
        for file in files.iter().take(MAX_SNAPSHOT_FILES) {
            let Some(hashed) = hash_file(&file.absolute, max_copied) else { continue };
            let mut copied = false;
            if let (true, Some(content)) = (hashed.text, hashed.content.as_ref()) {
                if stored.contains(&hashed.sha256) {
                    copied = true;
                } else if copied_bytes + hashed.size <= max_bytes {
                    std::fs::write(staging.join("files").join(&hashed.sha256), content).map_err(io)?;
                    stored.insert(hashed.sha256.clone());
                    copied_bytes += hashed.size;
                    copied = true;
                }
            }
            recorded.push(SnapshotFile {
                layer: file.layer.clone(),
                path: file.path.clone(),
                sha256: hashed.sha256,
                size: hashed.size,
                text: hashed.text,
                copied,
            });
        }
        let manifest = Manifest {
            schema: SNAPSHOT_SCHEMA.to_owned(),
            build: build.to_owned(),
            sequence,
            unrecorded: files.len().saturating_sub(MAX_SNAPSHOT_FILES) as u64,
            files: recorded,
        };
        std::fs::write(staging.join("manifest.json"), format!("{}\n", serde_json::to_string(&manifest).expect("a manifest serialises"))).map_err(io)?;
        let final_directory = root.join(&key);
        remove_below(&root, &final_directory);
        std::fs::rename(&staging, &final_directory).map_err(io)?;
        let mut pruned = Vec::new();
        for old in list_snapshots(cache_root)?.into_iter().skip(MAX_SNAPSHOTS) {
            remove_below(&root, &old.directory);
            pruned.push(old.manifest.build.clone());
        }
        Ok(Recorded { manifest, bytes: copied_bytes, pruned })
    })();
    if result.is_err() {
        remove_below(&root, &staging);
    }
    result
}

// ---------------------------------------------------------------------------------------------
// Diff

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Same,
    Removed,
    Added,
}

impl Kind {
    fn mark(self) -> char {
        match self {
            Kind::Same => ' ',
            Kind::Removed => '-',
            Kind::Added => '+',
        }
    }
}

struct Operation {
    kind: Kind,
    line: String,
}

fn split_lines(input: &str) -> Vec<String> {
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut lines: Vec<String> = body.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Line operations from the older text to the newer; a common prefix and suffix are trimmed first.
fn diff_lines(older: &[String], newer: &[String]) -> Vec<Operation> {
    let mut start = 0;
    while start < older.len() && start < newer.len() && older[start] == newer[start] {
        start += 1;
    }
    let (mut end_old, mut end_new) = (older.len(), newer.len());
    while end_old > start && end_new > start && older[end_old - 1] == newer[end_new - 1] {
        end_old -= 1;
        end_new -= 1;
    }
    let mut operations: Vec<Operation> = older[..start].iter().map(|line| Operation { kind: Kind::Same, line: line.clone() }).collect();
    let (a, b) = (&older[start..end_old], &newer[start..end_new]);
    if a.len() * b.len() > DIFF_CELL_LIMIT {
        operations.extend(a.iter().map(|line| Operation { kind: Kind::Removed, line: line.clone() }));
        operations.extend(b.iter().map(|line| Operation { kind: Kind::Added, line: line.clone() }));
    } else {
        let width = b.len() + 1;
        let mut table = vec![0u32; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                table[i * width + j] = if a[i] == b[j] { table[(i + 1) * width + j + 1] + 1 } else { table[(i + 1) * width + j].max(table[i * width + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                operations.push(Operation { kind: Kind::Same, line: a[i].clone() });
                i += 1;
                j += 1;
            } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
                operations.push(Operation { kind: Kind::Removed, line: a[i].clone() });
                i += 1;
            } else {
                operations.push(Operation { kind: Kind::Added, line: b[j].clone() });
                j += 1;
            }
        }
        operations.extend(a[i..].iter().map(|line| Operation { kind: Kind::Removed, line: line.clone() }));
        operations.extend(b[j..].iter().map(|line| Operation { kind: Kind::Added, line: line.clone() }));
    }
    operations.extend(older[end_old..].iter().map(|line| Operation { kind: Kind::Same, line: line.clone() }));
    operations
}

struct TextChange {
    old_lines: usize,
    new_lines: usize,
    lines_added: usize,
    lines_removed: usize,
    first_hunk: Option<String>,
}

/// Line counts and the first hunk of a unified diff between two texts.
fn describe_text_change(older: &str, newer: &str) -> TextChange {
    let old_lines = split_lines(older);
    let new_lines = split_lines(newer);
    let operations = diff_lines(&old_lines, &new_lines);
    let lines_added = operations.iter().filter(|op| op.kind == Kind::Added).count();
    let lines_removed = operations.iter().filter(|op| op.kind == Kind::Removed).count();
    let Some(first) = operations.iter().position(|op| op.kind != Kind::Same) else {
        return TextChange { old_lines: old_lines.len(), new_lines: new_lines.len(), lines_added, lines_removed, first_hunk: None };
    };
    let begin = first.saturating_sub(HUNK_CONTEXT);
    let mut last_change = first;
    let mut gap = 0;
    for index in first..operations.len() {
        if operations[index].kind == Kind::Same {
            gap += 1;
            if gap > HUNK_GAP {
                break;
            }
        } else {
            gap = 0;
            last_change = index;
        }
        if index - begin >= HUNK_MAX_LINES {
            last_change = last_change.min(index);
            break;
        }
    }
    let end = operations.len().min(last_change + HUNK_CONTEXT + 1).min(begin + HUNK_MAX_LINES);
    let window = &operations[begin..end];
    let before = &operations[..begin];
    let old_start = before.iter().filter(|op| op.kind != Kind::Added).count() + 1;
    let new_start = before.iter().filter(|op| op.kind != Kind::Removed).count() + 1;
    let old_count = window.iter().filter(|op| op.kind != Kind::Added).count();
    let new_count = window.iter().filter(|op| op.kind != Kind::Removed).count();
    let clip_line = |line: &str| if utf16_len(line) > HUNK_LINE_CHARS { format!("{}…", truncate_utf16(line, HUNK_LINE_CHARS - 1)) } else { line.to_owned() };
    let body: Vec<String> = window.iter().map(|op| format!("{}{}", op.kind.mark(), clip_line(&op.line))).collect();
    let mut hunk = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{}", body.join("\n"));
    if utf16_len(&hunk) > HUNK_MAX_CHARS {
        hunk = format!("{}…", truncate_utf16(&hunk, HUNK_MAX_CHARS - 1));
    }
    TextChange { old_lines: old_lines.len(), new_lines: new_lines.len(), lines_added, lines_removed, first_hunk: Some(hunk) }
}

// ---------------------------------------------------------------------------------------------
// Comparison

struct Comparison {
    from: String,
    to: String,
    changed: usize,
    added: usize,
    removed: usize,
    unchanged: usize,
    no_longer_overridden: usize,
    /// Changed, removed and added files, in that order, then by layer and path.
    files: Vec<Map<String, Value>>,
}

fn copy_text(snapshot: &StoredSnapshot, file: &SnapshotFile) -> Option<String> {
    if !file.copied {
        return None;
    }
    std::fs::read(snapshot.directory.join("files").join(&file.sha256)).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn row(file: &SnapshotFile, change: &str, extra: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("path".into(), json!(file.path));
    map.insert("layer".into(), json!(file.layer));
    map.insert("change".into(), json!(change));
    map.insert("binary".into(), json!(!file.text));
    for key in ["oldLines", "newLines", "linesAdded", "linesRemoved", "firstHunk"] {
        map.insert(key.into(), Value::Null);
    }
    for (key, value) in extra {
        map.insert(key.into(), value);
    }
    map
}

/// What changed in the vanilla files between two snapshots. `mod_ships` tells whether the mod
/// still ships a file at a path the older snapshot recorded: only then did vanilla remove it.
fn compare_snapshots(older: &StoredSnapshot, newer: &StoredSnapshot, mod_ships: &dyn Fn(&str) -> bool) -> Comparison {
    let key = |file: &SnapshotFile| format!("{}\0{}", file.layer, file.path);
    let before: std::collections::HashMap<String, &SnapshotFile> = older.manifest.files.iter().map(|file| (key(file), file)).collect();
    let after: std::collections::HashMap<String, &SnapshotFile> = newer.manifest.files.iter().map(|file| (key(file), file)).collect();
    let mut result = Comparison {
        from: older.manifest.build.clone(),
        to: newer.manifest.build.clone(),
        changed: 0,
        added: 0,
        removed: 0,
        unchanged: 0,
        no_longer_overridden: 0,
        files: Vec::new(),
    };
    let mut names: Vec<&String> = before.keys().chain(after.keys()).collect::<BTreeSet<_>>().into_iter().collect();
    names.sort_by(|a, b| compare_code_units(a, b));
    let limit = 400;
    for name in names {
        match (before.get(name), after.get(name)) {
            (Some(old_file), Some(new_file)) => {
                if old_file.sha256 == new_file.sha256 {
                    result.unchanged += 1;
                    continue;
                }
                result.changed += 1;
                if result.files.len() >= limit {
                    continue;
                }
                let (old_text, new_text) = (copy_text(older, old_file), copy_text(newer, new_file));
                let mut extra: Vec<(&str, Value)> = vec![("binary", json!(!(old_file.text && new_file.text)))];
                if let (Some(old_text), Some(new_text)) = (old_text, new_text) {
                    let change = describe_text_change(&old_text, &new_text);
                    extra.extend([
                        ("oldLines", json!(change.old_lines)),
                        ("newLines", json!(change.new_lines)),
                        ("linesAdded", json!(change.lines_added)),
                        ("linesRemoved", json!(change.lines_removed)),
                        ("firstHunk", json!(change.first_hunk)),
                    ]);
                }
                result.files.push(row(new_file, "changed", extra));
            }
            (None, Some(new_file)) => {
                result.added += 1;
                if result.files.len() < limit {
                    let extra = copy_text(newer, new_file).map(|text| vec![("newLines", json!(split_lines(&text).len()))]).unwrap_or_default();
                    result.files.push(row(new_file, "added", extra));
                }
            }
            (Some(old_file), None) => {
                if mod_ships(&old_file.path) {
                    result.removed += 1;
                    if result.files.len() < limit {
                        let extra = copy_text(older, old_file).map(|text| vec![("oldLines", json!(split_lines(&text).len()))]).unwrap_or_default();
                        result.files.push(row(old_file, "removed", extra));
                    }
                } else {
                    result.no_longer_overridden += 1;
                }
            }
            (None, None) => {}
        }
    }
    let order = |file: &Map<String, Value>| match file["change"].as_str() {
        Some("changed") => 0,
        Some("removed") => 1,
        _ => 2,
    };
    result.files.sort_by(|left, right| {
        order(left)
            .cmp(&order(right))
            .then_with(|| compare_code_units(left["layer"].as_str().unwrap_or(""), right["layer"].as_str().unwrap_or("")))
            .then_with(|| compare_code_units(left["path"].as_str().unwrap_or(""), right["path"].as_str().unwrap_or("")))
    });
    result
}

fn snapshot_info(manifest: &Manifest, bytes: u64) -> Value {
    let copied = manifest.files.iter().filter(|file| file.copied).count();
    json!({ "build": manifest.build, "files": manifest.files.len(), "copiedFiles": copied, "uncopiedFiles": manifest.files.len() - copied, "bytes": bytes })
}

fn missing_snapshot(build: &str, stored: &[StoredSnapshot]) -> ToolError {
    let builds: Vec<&String> = stored.iter().map(|snapshot| &snapshot.manifest.build).collect();
    let joined = builds.iter().map(|build| build.as_str()).collect::<Vec<_>>().join(", ");
    ToolError::new(
        "COMPAT_SNAPSHOT_NOT_FOUND",
        format!("No snapshot is stored for game build {build}{}", if builds.is_empty() { String::new() } else { format!("; stored builds: {joined}") }),
    )
    .with("build", build)
    .with("stored", json!(builds))
}

fn check_patch(workspace: &ToolWorkspace, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let started = Instant::now();
    if registration_kind(workspace) != "mod" {
        return Err(ToolError::new("COMPAT_NEEDS_MOD", "compat_check needs a mod workspace"));
    }
    let limit = arg_u64(args, "limit", 10) as usize;
    let cache_root = PathBuf::from(&workspace.cache_root);
    let mod_root = PathBuf::from(&workspace.mod_root);
    let mod_ships = |relative: &str| -> bool {
        let Some(safe) = safe_relative(relative) else { return false };
        let target = safe.split('/').fold(mod_root.clone(), |path, part| path.join(part));
        match canonical(&target) {
            Ok(real) => is_within(&mod_root, &real) && std::fs::metadata(&real).is_ok_and(|metadata| metadata.is_file()),
            Err(_) => false,
        }
    };
    let (from_arg, to_arg) = (arg_str(args, "from"), arg_str(args, "to"));
    let mut installed_build: Option<String> = None;
    let mut recorded: Option<Recorded> = None;
    let mut stored = list_snapshots(&cache_root)?;
    if from_arg.is_none() || to_arg.is_none() {
        let Some(game_root) = workspace.game_root.as_deref() else {
            return Err(ToolError::new("COMPAT_NO_GAME_ROOT", "The workspace has no game root to compare"));
        };
        let report = run_check(&mod_root, Some(game_root), &workspace.dependency_roots, !workspace.dlc_layers.is_empty())?;
        let build = report["inputs"]["game_version"].as_str().unwrap_or("");
        if build.is_empty() {
            return Err(ToolError::new("COMPAT_GAME_BUILD_UNKNOWN", "The engine could not read the installed game build, so no snapshot can be named"));
        }
        installed_build = Some(build.to_owned());
        recorded = Some(record_snapshot(&cache_root, build, &overridden_vanilla_files(&report), MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES)?);
        stored = list_snapshots(&cache_root)?;
    }
    let target = to_arg.map(str::to_owned).or_else(|| installed_build.clone());
    let Some(to) = stored.iter().find(|snapshot| Some(&snapshot.manifest.build) == target.as_ref()) else {
        return Err(missing_snapshot(target.as_deref().unwrap_or(""), &stored));
    };
    let from_snapshot = match from_arg {
        None => stored.iter().find(|snapshot| snapshot.manifest.build != to.manifest.build),
        Some(from) => stored.iter().find(|snapshot| snapshot.manifest.build == from),
    };
    if let (Some(from), None) = (from_arg, from_snapshot) {
        return Err(missing_snapshot(from, &stored));
    }
    if from_snapshot.is_some_and(|from| from.manifest.build == to.manifest.build) {
        return Err(ToolError::new("COMPAT_SNAPSHOT_SAME_BUILD", "from and to name the same game build"));
    }
    let comparison = from_snapshot.map(|from| compare_snapshots(from, to, &mod_ships));
    let workspace_ref = mod_ref(workspace);
    let build = |limit: usize| -> Value {
        let listed: Vec<&Map<String, Value>> = comparison.as_ref().map(|comparison| comparison.files.iter().take(limit).collect()).unwrap_or_default();
        let total = comparison.as_ref().map_or(0, |comparison| comparison.changed + comparison.added + comparison.removed);
        let summary = match &comparison {
            None => format!(
                "Recorded the baseline for game build {}: {} vanilla files the mod overrides. Run again after the next game update to see which overrides the patch made stale.",
                to.manifest.build,
                to.manifest.files.len()
            ),
            Some(comparison) => format!(
                "Between game builds {} and {}: {} overridden files changed, {} were added and {} removed in vanilla, {} are unchanged. A changed file may mean the mod's override is stale.",
                comparison.from, comparison.to, comparison.changed, comparison.added, comparison.removed, comparison.unchanged
            ),
        };
        json!({
            "mode": "patch",
            "workspace": workspace_ref,
            "installedBuild": installed_build,
            "recorded": recorded.as_ref().map(|recorded| snapshot_info(&recorded.manifest, recorded.bytes)),
            "pruned": recorded.as_ref().map(|recorded| recorded.pruned.clone()).unwrap_or_default(),
            "stored": stored.iter().take(8).map(|snapshot| snapshot_info(&snapshot.manifest, snapshot.bytes)).collect::<Vec<_>>(),
            "comparison": comparison.as_ref().map(|comparison| json!({
                "from": comparison.from,
                "to": comparison.to,
                "changed": comparison.changed,
                "added": comparison.added,
                "removed": comparison.removed,
                "unchanged": comparison.unchanged,
                "noLongerOverridden": comparison.no_longer_overridden,
                "omitted": total.saturating_sub(listed.len()),
                "files": listed,
            })),
            "summary": summary,
            "durationMs": started.elapsed().as_millis() as u64,
        })
    };
    Ok(fit_to_budget(build, limit, COMPAT_DATA_BUDGET_BYTES))
}

pub fn compat_check(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let data = match arg_str(args, "mode") {
        Some("patch") => check_patch(workspace, args)?,
        _ => check_mod(workspace, args)?,
    };
    let mut result = envelope(&workspace.id, data.clone());
    let is_mod = data["mode"] == "mod";
    result.insert("code".into(), json!(if is_mod { "COMPAT_MOD_CHECKED" } else { "COMPAT_PATCH_CHECKED" }));
    if is_mod {
        set_check(&mut result, "mod-compatibility", data["verdict"] == "no_conflicts", data["summary"].as_str().unwrap_or(""));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        split_lines(text)
    }

    #[test]
    fn clip_collapses_space_and_marks_the_cut() {
        assert_eq!(clip("  a \n b  ", 10), "a b");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn the_budget_shrinks_the_lists_and_never_the_counts() {
        let build = |limit: usize| bounded((0..100).map(|n| json!({ "n": n, "pad": "x".repeat(50) })).collect(), limit);
        let fitted = fit_to_budget(build, 50, 1_000);
        assert_eq!(fitted["count"], 100);
        assert!(fitted["items"].as_array().unwrap().len() < 50);
        assert!(serde_json::to_string(&fitted).unwrap().len() <= 1_000);
    }

    #[test]
    fn replace_folders_stay_below_the_mod_root() {
        assert_eq!(replace_folder("\\events\\"), Some("events".to_owned()));
        assert_eq!(replace_folder("../x"), None);
        assert_eq!(replace_folder("a:b"), None);
        assert_eq!(replace_folder(""), None);
    }

    #[test]
    fn the_diff_marks_added_and_removed_lines_and_describes_the_first_hunk() {
        let change = describe_text_change("a\nb\nc\nd\n", "a\nb\nX\nc\nd\n");
        assert_eq!((change.lines_added, change.lines_removed, change.old_lines, change.new_lines), (1, 0, 4, 5));
        assert_eq!(change.first_hunk.as_deref(), Some("@@ -1,4 +1,5 @@\n a\n b\n+X\n c\n d"));
        assert!(describe_text_change("same\n", "same\n").first_hunk.is_none());
        assert_eq!(lines("a\r\nb\r\n").len(), 2);
    }

    #[test]
    fn a_snapshot_is_recorded_pruned_and_compared() {
        let cache = tempfile::tempdir().unwrap();
        let game = tempfile::tempdir().unwrap();
        std::fs::write(game.path().join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(game.path().join("bin.dat"), [0u8, 1, 2]).unwrap();
        let files = |names: &[&str]| -> Vec<VanillaFile> {
            names.iter().map(|name| VanillaFile { layer: "game".into(), path: (*name).to_owned(), absolute: game.path().join(name) }).collect()
        };
        let first = record_snapshot(cache.path(), "1.0", &files(&["a.txt", "bin.dat"]), MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES).unwrap();
        assert_eq!(first.manifest.files.len(), 2);
        assert!(first.manifest.files[0].copied && !first.manifest.files[1].copied);
        std::fs::write(game.path().join("a.txt"), "one\nTWO\n").unwrap();
        record_snapshot(cache.path(), "1.1", &files(&["a.txt", "bin.dat"]), MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES).unwrap();
        let stored = list_snapshots(cache.path()).unwrap();
        assert_eq!(stored.iter().map(|s| s.manifest.build.as_str()).collect::<Vec<_>>(), vec!["1.1", "1.0"]);
        let comparison = compare_snapshots(&stored[1], &stored[0], &|_| true);
        assert_eq!((comparison.changed, comparison.unchanged), (1, 1));
        assert!(comparison.files[0]["firstHunk"].as_str().unwrap().contains("-two"));
        for build in ["1.2", "1.3"] {
            record_snapshot(cache.path(), build, &files(&["a.txt"]), MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES).unwrap();
        }
        let last = record_snapshot(cache.path(), "1.4", &files(&["a.txt"]), MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES).unwrap();
        assert_eq!(last.pruned.len(), 1);
        assert_eq!(list_snapshots(cache.path()).unwrap().len(), MAX_SNAPSHOTS);
    }
}
