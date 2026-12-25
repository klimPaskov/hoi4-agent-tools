//! `tool.localisation_write`: add keys to the mod's localisation, or fix its files.
//!
//! The edit plan is ported from `src/hoi4_agent_tools/localisation/write-plan.ts` (`planAdd`,
//! `planFix`, `planMissingLanguages`) and the answer from `write-operations.ts` (`summarizePlan`,
//! `previewLocalisationWrite`, `prepareLocalisationWrite`, `completeLocalisationWrite`), commit
//! `b55a8aad`. The file format lives in [`super::loc_format`].
//!
//! Differences from the TypeScript: the stale-source dependencies (`consulted`) are not passed on,
//! because the rewrite engine checks the hash of each file it changes; and the keys that the script
//! uses and no language defines come from the engine's localisation audit called in process, where
//! the TypeScript spawned the engine binary.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::RootKind;
use serde_json::{Map, Value, json};

use super::commit::{Change, Prepared, Spec, finish};
use super::env::{source_roots, utf16_prefix};
use super::loc_format::{
    LineKind, LocDocument, QuoteRepair, ScannedDocument, append_entries, classify_line, decode_loc_bytes, detect_style, document_changed, document_diff,
    encode_loc_document, ends_with_lone_backslash, escape_loc_text, format_entry_line, new_file_style, new_loc_document, repair_value, scan_document,
};
use super::{flag, parse_request, text};
use crate::source::{WriteResult, fail};

const SPEC: Spec = Spec {
    operation_kind: "localisation-changes",
    check_slug: "localisation",
    noun: "localisation files",
    preview_code: "LOCALISATION_PREVIEW",
    applied_code: "LOCALISATION_CHANGES_APPLIED",
    unchanged_code: "LOCALISATION_CHANGES_UNCHANGED",
    blocked_code: "LOCALISATION_CHANGES_BLOCKED",
    inline_paths: 64,
    nothing_code: Some("LOCALISATION_NOTHING_TO_CHANGE"),
};

const LANGUAGES: [&str; 10] = ["english", "french", "german", "spanish", "polish", "russian", "braz_por", "japanese", "simp_chinese", "korean"];
const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 16;
const LAYER_FILE_LIMIT: u64 = 16 * 1024 * 1024;
const SOURCE_MAX_BYTES: u64 = 33_554_432;
const SHOWN_FILES: usize = 10;
const SHOWN_CHANGES: usize = 6;
const SHOWN_LISTED: usize = 15;
const DIFF_BUDGET_TOTAL: usize = 10_000;
const DATA_BUDGET_UNITS: usize = 22_000;

// ---------------------------------------------------------------------------------------------
// The plan

#[derive(Clone)]
pub(super) struct PlannedChange {
    kind: &'static str,
    key: Option<String>,
    line: Option<usize>,
}

pub(super) struct PlannedFile {
    pub(super) path: String,
    pub(super) create: bool,
    pub(super) document: LocDocument,
    pub(super) before: Option<Vec<u8>>,
    pub(super) after: Vec<u8>,
    pub(super) changes: Vec<PlannedChange>,
}

pub(super) struct Skipped {
    pub(super) key: String,
    pub(super) reason: String,
}

pub(super) struct Unfixable {
    kind: &'static str,
    path: Option<String>,
    key: Option<String>,
    reason: String,
}

#[derive(Default)]
pub(super) struct Counts {
    keys_added: usize,
    keys_replaced: usize,
    keys_overridden: usize,
    boms_added: usize,
    quotes_fixed: usize,
    keys_copied: usize,
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) files: Vec<PlannedFile>,
    pub(super) skipped: Vec<Skipped>,
    pub(super) unfixable: Vec<Unfixable>,
    pub(super) notes: Vec<String>,
    pub(super) counts: Counts,
}

fn invalid_path<T>(field: &str, value: &str, message: &str) -> WriteResult<T> {
    fail("LOCALISATION_PATH_INVALID", format!("{field}: {message}"), json!({ "field": field, "path": utf16_prefix(value, 200) }))
}

/// A mod-relative path under `localisation/`, normalised to forward slashes.
fn normalize_path(value: &str, field: &str) -> WriteResult<String> {
    if value.contains('\0') {
        return invalid_path(field, value, "contains a NUL byte");
    }
    let drive = value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && value.as_bytes().get(1) == Some(&b':');
    if drive || value.starts_with('/') || value.starts_with('\\') {
        return invalid_path(field, value, "must be relative to the mod, not an absolute path");
    }
    let replaced = value.replace('\\', "/");
    let parts: Vec<&str> = replaced.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    if parts.contains(&"..") {
        return invalid_path(field, value, "parent segments (..) are not allowed");
    }
    if parts.first() != Some(&"localisation") {
        return invalid_path(field, value, "must be inside the mod's localisation/ folder");
    }
    for part in &parts {
        let usable = part.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ' ' | '-')) && !part.ends_with(['.', ' ']);
        if !usable {
            return invalid_path(field, value, &format!("\"{}\" is not a usable file or folder name", utf16_prefix(part, 80)));
        }
    }
    Ok(parts.join("/"))
}

fn language_suffix(language: &str) -> String {
    format!("_l_{language}.yml")
}

fn language_of_file(relative: &str) -> Option<String> {
    let lower = relative.to_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find("_l_") {
        let at = from + found;
        if let Some(stem) = lower[at + 3..].strip_suffix(".yml")
            && !stem.is_empty()
            && stem.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')
        {
            return LANGUAGES.contains(&stem).then(|| stem.to_owned());
        }
        from = at + 1;
    }
    None
}

fn in_replace_folder(relative: &str) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    parts.len() > 2 && parts[1..parts.len() - 1].contains(&"replace")
}

struct ModFile {
    path: String,
    bytes: Option<Vec<u8>>,
    too_large: bool,
    document: Option<LocDocument>,
    scan: Option<ScannedDocument>,
    language: Option<String>,
    replace: bool,
}

fn walk_yml(directory: &Path, relative: &str, depth: usize, out: &mut Vec<String>) -> WriteResult<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let Ok(listing) = fs::read_dir(directory) else { return Ok(()) };
    let mut entries: Vec<(String, fs::FileType)> =
        listing.filter_map(Result::ok).filter_map(|entry| Some((entry.file_name().to_string_lossy().into_owned(), entry.file_type().ok()?))).collect();
    entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    for (name, file_type) in entries {
        // A link could lead out of the folder; the localisation tree is plain files and folders.
        if file_type.is_symlink() {
            continue;
        }
        let next = format!("{relative}/{name}");
        if file_type.is_dir() {
            walk_yml(&directory.join(&name), &next, depth + 1, out)?;
        } else if file_type.is_file() && name.to_lowercase().ends_with(".yml") {
            out.push(next);
            if out.len() > MAX_FILES {
                return fail("LOCALISATION_TOO_MANY_FILES", format!("The localisation folder holds more than {MAX_FILES} files"), json!({}));
            }
        }
    }
    Ok(())
}

fn localisation_folder(root: &Path) -> Option<PathBuf> {
    let folder = root.join("localisation");
    let status = fs::symlink_metadata(&folder).ok()?;
    if status.file_type().is_symlink() || !status.is_dir() {
        return None;
    }
    let real = fs::canonicalize(&folder).ok()?;
    let root_real = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    real.starts_with(&root_real).then_some(folder)
}

fn read_mod_files(workspace: &ToolWorkspace) -> WriteResult<BTreeMap<String, ModFile>> {
    let mut files = BTreeMap::new();
    let root = Path::new(&workspace.mod_root);
    let Some(folder) = localisation_folder(root) else { return Ok(files) };
    let mut paths = Vec::new();
    walk_yml(&folder, "localisation", 0, &mut paths)?;
    for relative in paths {
        let absolute = relative.split('/').fold(root.to_path_buf(), |path, part| path.join(part));
        let language = language_of_file(&relative);
        let replace = in_replace_folder(&relative);
        let size = fs::symlink_metadata(&absolute).map(|status| status.len()).unwrap_or(0);
        if size > SOURCE_MAX_BYTES {
            files.insert(relative.clone(), ModFile { path: relative, bytes: None, too_large: true, document: None, scan: None, language, replace });
            continue;
        }
        let bytes = match fs::read(&absolute) {
            Ok(bytes) => bytes,
            Err(error) => return fail("SCAN_READ_FAILED", format!("{relative} could not be read: {}", error.kind()), json!({ "path": relative })),
        };
        let document = decode_loc_bytes(&bytes);
        let scan = document.as_ref().map(scan_document);
        files.insert(relative.clone(), ModFile { path: relative, bytes: Some(bytes), too_large: false, document, scan, language, replace });
    }
    Ok(files)
}

/// Which of `wanted` the game, its DLC or a dependency define in `language`.
fn keys_from_other_layers(workspace: &ToolWorkspace, language: &str, wanted: &BTreeSet<String>) -> WriteResult<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let suffix = language_suffix(language);
    for root in source_roots(workspace)? {
        if !matches!(root.kind, RootKind::Game | RootKind::Dlc | RootKind::Dependency) {
            continue;
        }
        let Some(folder) = localisation_folder(&root.path) else { continue };
        let mut paths = Vec::new();
        walk_yml(&folder, "localisation", 0, &mut paths)?;
        for relative in paths {
            if !relative.to_lowercase().ends_with(&suffix) {
                continue;
            }
            let absolute = relative.split('/').fold(root.path.clone(), |path, part| path.join(part));
            if fs::symlink_metadata(&absolute).map(|status| status.len()).unwrap_or(0) > LAYER_FILE_LIMIT {
                continue;
            }
            let Ok(bytes) = fs::read(&absolute) else { continue };
            let content = String::from_utf8_lossy(&bytes);
            for line in content.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
                let trimmed = line.trim_start_matches([' ', '\t']);
                let key: String = trimmed.chars().take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')).collect();
                if !key.is_empty() && trimmed[key.len()..].starts_with(':') && wanted.contains(&key) {
                    found.insert(key);
                }
            }
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// Working copies

struct WorkFile {
    document: LocDocument,
    before: Option<Vec<u8>>,
    changes: Vec<PlannedChange>,
}

struct WorkSet<'a> {
    files: BTreeMap<String, WorkFile>,
    modfiles: &'a BTreeMap<String, ModFile>,
}

impl<'a> WorkSet<'a> {
    fn new(modfiles: &'a BTreeMap<String, ModFile>) -> Self {
        WorkSet { files: BTreeMap::new(), modfiles }
    }

    /// The working copy of a mod file; none when the file is unreadable or not there.
    fn existing(&mut self, relative: &str) -> Option<&mut WorkFile> {
        if !self.files.contains_key(relative) {
            let file = self.modfiles.get(relative)?;
            let work = WorkFile { document: file.document.clone()?, before: Some(file.bytes.clone()?), changes: Vec::new() };
            self.files.insert(relative.to_owned(), work);
        }
        self.files.get_mut(relative)
    }

    fn create(&mut self, relative: &str) -> &mut WorkFile {
        self.files.insert(
            relative.to_owned(),
            WorkFile { document: new_loc_document(), before: None, changes: vec![PlannedChange { kind: "create_file", key: None, line: None }] },
        );
        self.files.get_mut(relative).expect("inserted just now")
    }

    fn planned(self) -> Vec<PlannedFile> {
        self.files
            .into_iter()
            .filter(|(_, work)| document_changed(&work.document))
            .map(|(path, work)| PlannedFile {
                create: work.before.is_none(),
                after: encode_loc_document(&work.document),
                path,
                document: work.document,
                before: work.before,
                changes: work.changes,
            })
            .collect()
    }
}

fn mod_folder_name(workspace: &ToolWorkspace) -> String {
    let base = Path::new(&workspace.mod_root).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let mut replaced = String::new();
    let mut in_run = false;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            replaced.push(ch);
            in_run = false;
        } else if !in_run {
            replaced.push('_');
            in_run = true;
        }
    }
    let name = replaced.trim_start_matches(['.', '_', '-']);
    if name.is_empty() { "mod".to_owned() } else { name.to_owned() }
}

fn default_target_path(workspace: &ToolWorkspace, language: &str, replace: bool) -> String {
    let name = mod_folder_name(workspace);
    if replace {
        format!("localisation/{language}/replace/{name}_replace{}", language_suffix(language))
    } else {
        format!("localisation/{language}/{name}{}", language_suffix(language))
    }
}

struct Target {
    path: String,
    create: bool,
}

/// The file to append to: the mod's file with the most keys for the language, else a new one.
fn pick_target(workspace: &ToolWorkspace, modfiles: &BTreeMap<String, ModFile>, language: &str, replace: bool) -> WriteResult<Target> {
    let mut best: Option<(&str, usize)> = None;
    for file in modfiles.values() {
        if file.language.as_deref() != Some(language) || file.replace != replace {
            continue;
        }
        let Some(scan) = &file.scan else { continue };
        if !scan.headers.iter().any(|(_, name)| name == language) {
            continue;
        }
        let count = scan.entries.iter().filter(|entry| entry.language.as_deref() == Some(language)).count();
        if best.is_none_or(|(_, top)| count > top) {
            best = Some((file.path.as_str(), count));
        }
    }
    if let Some((path, _)) = best {
        return Ok(Target { path: path.to_owned(), create: false });
    }
    let fallback = default_target_path(workspace, language, replace);
    if modfiles.contains_key(&fallback) {
        return fail(
            "LOCALISATION_TARGET_UNSUITABLE",
            format!("{fallback} exists but cannot take new keys (not valid UTF-8 or no l_{language}: header); run mode \"fix\" first or pass file"),
            json!({ "path": fallback }),
        );
    }
    Ok(Target { path: fallback, create: true })
}

// ---------------------------------------------------------------------------------------------
// Mode add

struct Definition {
    path: String,
    line_index: usize,
    value: String,
    prefix: String,
    tail: String,
}

struct Fresh {
    key: String,
    raw: String,
    overrides: bool,
}

pub(super) fn plan_add(workspace: &ToolWorkspace, arguments: &Map<String, Value>) -> WriteResult<Plan> {
    let language = text(arguments, "language").unwrap_or("english").to_owned();
    let replace = flag(arguments, "replace");
    let entries: Vec<(String, String)> = arguments
        .get("entries")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|entry| Some((entry.get("key")?.as_str()?.to_owned(), entry.get("text")?.as_str()?.to_owned()))).collect())
        .unwrap_or_default();
    let mut explicit: Option<String> = None;
    if let Some(file) = text(arguments, "file") {
        let normalized = normalize_path(file, "file")?;
        if !normalized.ends_with(&language_suffix(&language)) || normalized.split('/').count() < 2 {
            return invalid_path("file", file, &format!("must be a localisation/ path ending in {}", language_suffix(&language)));
        }
        explicit = Some(normalized);
    }
    let modfiles = read_mod_files(workspace)?;
    let mut plan = Plan::default();
    let mut work = WorkSet::new(&modfiles);

    let mut definitions: HashMap<String, Vec<Definition>> = HashMap::new();
    for file in modfiles.values() {
        if file.language.as_deref() != Some(language.as_str()) {
            continue;
        }
        let Some(scan) = &file.scan else { continue };
        for scanned in &scan.entries {
            if scanned.language.as_deref() != Some(language.as_str()) {
                continue;
            }
            definitions.entry(scanned.entry.key.clone()).or_default().push(Definition {
                path: file.path.clone(),
                line_index: scanned.line_index,
                value: scanned.entry.value.clone(),
                prefix: scanned.entry.prefix.clone(),
                tail: scanned.entry.tail.clone(),
            });
        }
    }
    let undefined_in_mod: BTreeSet<String> = entries.iter().filter(|(key, _)| !definitions.contains_key(key)).map(|(key, _)| key.clone()).collect();
    let elsewhere = keys_from_other_layers(workspace, &language, &undefined_in_mod)?;

    let mut fresh: Vec<Fresh> = Vec::new();
    for (key, entry_text) in &entries {
        let raw = escape_loc_text(entry_text);
        if ends_with_lone_backslash(&raw) {
            plan.skipped.push(Skipped { key: key.clone(), reason: "the text ends with a backslash that would escape the closing quote".to_owned() });
            continue;
        }
        let Some(existing) = definitions.get(key) else {
            fresh.push(Fresh { key: key.clone(), raw, overrides: elsewhere.contains(key) });
            continue;
        };
        let differing: Vec<&Definition> = existing.iter().filter(|definition| definition.value != raw).collect();
        if differing.is_empty() {
            plan.skipped.push(Skipped { key: key.clone(), reason: "unchanged: the mod already defines it with this text".to_owned() });
            continue;
        }
        if !replace {
            let first = differing[0];
            plan.skipped.push(Skipped {
                key: key.clone(),
                reason: format!("defined in {}:{} with different text; set replace to true to rewrite it", first.path, first.line_index + 1),
            });
            continue;
        }
        for definition in differing {
            let Some(target) = work.existing(&definition.path) else { continue };
            target.document.lines[definition.line_index].content = format!("{}\"{raw}\"{}", definition.prefix, definition.tail);
            target.changes.push(PlannedChange { kind: "replace_key", key: Some(key.clone()), line: Some(definition.line_index + 1) });
            plan.counts.keys_replaced += 1;
        }
    }

    // Group the new keys by target file, keeping the request's order.
    let mut groups: BTreeMap<String, (bool, Vec<&Fresh>)> = BTreeMap::new();
    for item in &fresh {
        let target = target_of(workspace, &modfiles, &language, explicit.as_deref(), item.overrides)?;
        groups.entry(target.path).or_insert((target.create, Vec::new())).1.push(item);
    }
    let mut override_paths: BTreeSet<String> = BTreeSet::new();
    for (target_path, (create, items)) in &groups {
        let file = if *create {
            work.create(target_path)
        } else {
            match work.existing(target_path) {
                Some(file) => file,
                None => continue,
            }
        };
        let style = if *create { new_file_style() } else { detect_style(&file.document) };
        let lines: Vec<String> = items.iter().map(|item| format_entry_line(&style, &item.key, &item.raw)).collect();
        let numbers = append_entries(&mut file.document, &language, &lines);
        for (index, item) in items.iter().enumerate() {
            file.changes.push(PlannedChange {
                kind: if item.overrides { "override_key" } else { "add_key" },
                key: Some(item.key.clone()),
                line: Some(numbers[index]),
            });
            if item.overrides {
                plan.counts.keys_overridden += 1;
                override_paths.insert(target_path.clone());
            } else {
                plan.counts.keys_added += 1;
            }
        }
        if !*create && file.document.target == super::loc_format::LocEncoding::Utf8 {
            plan.notes.push(format!("{target_path} has no byte order mark, so the game ignores it; run mode \"fix\"."));
        }
    }
    if plan.counts.keys_overridden > 0 {
        let names: Vec<&str> = fresh.iter().filter(|item| item.overrides).map(|item| item.key.as_str()).collect();
        let in_replace = override_paths.iter().all(|path| in_replace_folder(path));
        let listed: Vec<&str> = names.iter().take(5).copied().collect();
        let more = if names.len() > 5 { ", ..." } else { "" };
        let tail = if in_replace {
            " from a replace folder, which the game loads with priority".to_owned()
        } else {
            format!(
                ", but {} is not in a replace folder, so the game may keep its own text and list the key twice in text.log",
                override_paths.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        };
        plan.notes.push(format!(
            "{} key(s) are defined by the game or a dependency ({}{more}): the new entries override them{tail}.",
            names.len(),
            listed.join(", ")
        ));
    }
    plan.files = work.planned();
    Ok(plan)
}

fn target_of(workspace: &ToolWorkspace, modfiles: &BTreeMap<String, ModFile>, language: &str, explicit: Option<&str>, overrides: bool) -> WriteResult<Target> {
    let Some(explicit) = explicit else { return pick_target(workspace, modfiles, language, overrides) };
    let Some(file) = modfiles.get(explicit) else { return Ok(Target { path: explicit.to_owned(), create: true }) };
    let Some(scan) = &file.scan else {
        return fail(
            "LOCALISATION_FILE_ENCODING",
            format!("{explicit} is not valid UTF-8 or UTF-16; run mode \"fix\" or recreate it before adding keys"),
            json!({ "path": explicit }),
        );
    };
    if !scan.headers.is_empty() && !scan.headers.iter().any(|(_, name)| name == language) {
        return fail("LOCALISATION_FILE_HEADER", format!("{explicit} has no l_{language}: header"), json!({ "path": explicit }));
    }
    Ok(Target { path: explicit.to_owned(), create: false })
}

// ---------------------------------------------------------------------------------------------
// Mode fix

fn plan_fix(workspace: &ToolWorkspace, arguments: &Map<String, Value>) -> WriteResult<Plan> {
    let fixes: BTreeSet<String> = match arguments.get("fixes").and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        None => ["bom", "quotes", "missing_languages"].iter().map(|name| (*name).to_owned()).collect(),
    };
    let modfiles = read_mod_files(workspace)?;
    let mut plan = Plan::default();
    let mut work = WorkSet::new(&modfiles);

    let mut filters: Vec<String> = Vec::new();
    if let Some(paths) = arguments.get("paths").and_then(Value::as_array) {
        for value in paths.iter().filter_map(Value::as_str) {
            filters.push(normalize_path(value, "paths")?);
        }
    }
    let allowed = |relative: &str| filters.is_empty() || filters.iter().any(|filter| relative == filter || relative.starts_with(&format!("{filter}/")));
    for filter in &filters {
        if !modfiles.keys().any(|candidate| candidate == filter || candidate.starts_with(&format!("{filter}/"))) {
            plan.unfixable.push(Unfixable { kind: "path", path: Some(filter.clone()), key: None, reason: "no localisation file matches this path".to_owned() });
        }
    }

    for file in modfiles.values() {
        if !allowed(&file.path) || (!fixes.contains("bom") && !fixes.contains("quotes")) {
            continue;
        }
        if file.document.is_none() {
            plan.unfixable.push(Unfixable {
                kind: "encoding",
                path: Some(file.path.clone()),
                key: None,
                reason: if file.too_large {
                    "the file is larger than the supported size"
                } else {
                    "the file is not valid UTF-8 or UTF-16, so its encoding is unclear"
                }
                .to_owned(),
            });
            continue;
        }
        let Some(target) = work.existing(&file.path) else { continue };
        if fixes.contains("bom") && !target.document.lines.is_empty() && target.document.encoding != Some(super::loc_format::LocEncoding::Utf8Bom) {
            let was_utf8 = target.document.encoding == Some(super::loc_format::LocEncoding::Utf8);
            target.document.target = super::loc_format::LocEncoding::Utf8Bom;
            target.changes.push(PlannedChange { kind: if was_utf8 { "add_bom" } else { "reencode_utf16" }, key: None, line: None });
            plan.counts.boms_added += 1;
        }
        if fixes.contains("quotes") && file.language.is_some() {
            for index in 0..target.document.lines.len() {
                let LineKind::Broken(broken) = classify_line(&target.document.lines[index].content) else { continue };
                let next = target.document.lines.get(index + 1).map(|line| line.content.clone());
                match repair_value(&broken, next.as_deref()) {
                    QuoteRepair::Fixed(content) => {
                        target.document.lines[index].content = content;
                        target.changes.push(PlannedChange { kind: "fix_quote", key: Some(broken.key.clone()), line: Some(index + 1) });
                        plan.counts.quotes_fixed += 1;
                    }
                    QuoteRepair::Unclear(reason) => plan.unfixable.push(Unfixable {
                        kind: "quote",
                        path: Some(file.path.clone()),
                        key: Some(broken.key.clone()),
                        reason: format!("line {}: {reason}", index + 1),
                    }),
                }
            }
        }
    }

    if fixes.contains("missing_languages") {
        plan_missing_languages(workspace, &modfiles, &mut work, &mut plan, &allowed)?;
    }
    plan.files = work.planned();
    Ok(plan)
}

fn plan_missing_languages(
    workspace: &ToolWorkspace,
    modfiles: &BTreeMap<String, ModFile>,
    work: &mut WorkSet<'_>,
    plan: &mut Plan,
    allowed: &dyn Fn(&str) -> bool,
) -> WriteResult<()> {
    // The mod's English keys in file order; the first definition of a key wins.
    let mut english: Vec<(String, String, bool)> = Vec::new();
    let mut english_seen: BTreeSet<String> = BTreeSet::new();
    let mut defined: HashMap<String, BTreeSet<String>> = HashMap::new();
    for file in modfiles.values() {
        let (Some(language), Some(scan)) = (&file.language, &file.scan) else { continue };
        for scanned in &scan.entries {
            if scanned.language.as_deref() != Some(language.as_str()) {
                continue;
            }
            defined.entry(language.clone()).or_default().insert(scanned.entry.key.clone());
            if language == "english" && english_seen.insert(scanned.entry.key.clone()) {
                english.push((scanned.entry.key.clone(), scanned.entry.value.clone(), file.replace));
            }
        }
    }
    if !english.is_empty() {
        for language in LANGUAGES {
            if language == "english" {
                continue;
            }
            let empty = BTreeSet::new();
            let have = defined.get(language).unwrap_or(&empty);
            // A language the mod supports holds at least a quarter of its English keys.
            if have.len() * 4 < english.len() {
                continue;
            }
            let missing: Vec<&(String, String, bool)> = english.iter().filter(|(key, _, _)| !have.contains(key)).collect();
            if missing.is_empty() {
                continue;
            }
            let wanted: BTreeSet<String> = missing.iter().map(|(key, _, _)| key.clone()).collect();
            let elsewhere = keys_from_other_layers(workspace, language, &wanted)?;
            for replace in [false, true] {
                let items: Vec<&&(String, String, bool)> =
                    missing.iter().filter(|(key, _, in_replace)| *in_replace == replace && !elsewhere.contains(key)).collect();
                if items.is_empty() {
                    continue;
                }
                let target = pick_target(workspace, modfiles, language, replace)?;
                if !allowed(&target.path) {
                    continue;
                }
                let file = if target.create {
                    work.create(&target.path)
                } else {
                    match work.existing(&target.path) {
                        Some(file) => file,
                        None => continue,
                    }
                };
                let style = if target.create { new_file_style() } else { detect_style(&file.document) };
                let lines: Vec<String> = items.iter().map(|(key, value, _)| format_entry_line(&style, key, value)).collect();
                let numbers = append_entries(&mut file.document, language, &lines);
                for (index, item) in items.iter().enumerate() {
                    file.changes.push(PlannedChange { kind: "copy_missing_key", key: Some(item.0.clone()), line: Some(numbers[index]) });
                }
                plan.counts.keys_copied += items.len();
            }
        }
    }

    match undefined_keys(workspace) {
        Ok((keys, total)) => {
            for (key, path) in &keys {
                plan.unfixable.push(Unfixable {
                    kind: "undefined_key",
                    path: path.clone(),
                    key: Some(key.clone()),
                    reason: "script uses this key and no language defines it; the fixer never invents text, so use mode \"add\" with the text".to_owned(),
                });
            }
            if total > keys.len() {
                plan.notes.push(format!("{total} keys are used by script and defined nowhere; the first {} are listed.", keys.len()));
            }
        }
        Err(reason) => plan.notes.push(format!("Keys that script uses and no language defines were not checked: the engine is unavailable ({reason}).")),
    }
    Ok(())
}

/// Each key with the text to take over, and how many the audit found.
type UndefinedKeys = (Vec<(String, Option<String>)>, usize);

/// The keys that script uses and no language defines, from the engine's localisation audit.
fn undefined_keys(workspace: &ToolWorkspace) -> Result<UndefinedKeys, String> {
    let mut request = Map::new();
    if let Some(game) = &workspace.game_root {
        request.insert("game".into(), json!(game));
    }
    request.insert("mod".into(), json!(workspace.mod_root));
    request.insert("dependencies".into(), json!(workspace.dependency_roots));
    request.insert("includeDlc".into(), json!(!workspace.dlc_layers.is_empty()));
    request.insert("mode".into(), json!("audit"));
    request.insert("limit".into(), json!(50));
    let (answer, code) = hoi4_engine::localisation::respond_json(&Value::Object(request).to_string());
    let parsed: Value = serde_json::from_str(&answer).map_err(|_| "engine_error".to_owned())?;
    if code != 0 {
        return Err(parsed.pointer("/error/code").and_then(Value::as_str).unwrap_or("engine_error").to_owned());
    }
    let audit = parsed.get("audit");
    let problems = audit.and_then(|audit| audit.get("problems")).and_then(Value::as_array).cloned().unwrap_or_default();
    let keys: Vec<(String, Option<String>)> = problems
        .iter()
        .filter(|problem| problem.get("code").and_then(Value::as_str) == Some("LOC_KEY_UNDEFINED"))
        .filter_map(|problem| {
            let key = problem.get("key").and_then(Value::as_str)?.to_owned();
            let path = problem.get("path").and_then(Value::as_str).unwrap_or_default();
            let drive = path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && path.as_bytes().get(1) == Some(&b':');
            let usable = !path.is_empty() && !path.starts_with('/') && !drive && path.encode_utf16().count() <= 1024;
            Some((key, usable.then(|| path.replace('\\', "/"))))
        })
        .collect();
    let counted = audit.and_then(|audit| audit.pointer("/counts/LOC_KEY_UNDEFINED")).and_then(Value::as_u64).unwrap_or(0) as usize;
    let total = keys.len().max(counted);
    Ok((keys, total))
}

// ---------------------------------------------------------------------------------------------
// The answer

fn summarize_file(file: &PlannedFile, diff_budget: usize) -> Value {
    let (diff, truncated) = document_diff(&file.document, &file.path, diff_budget);
    let changes: Vec<Value> = file
        .changes
        .iter()
        .take(SHOWN_CHANGES)
        .map(|change| {
            let mut entry = Map::new();
            entry.insert("kind".into(), json!(change.kind));
            if let Some(key) = &change.key {
                entry.insert("key".into(), json!(key));
            }
            if let Some(line) = change.line {
                entry.insert("line".into(), json!(line));
            }
            Value::Object(entry)
        })
        .collect();
    json!({
        "path": file.path,
        "action": if file.create { "create" } else { "update" },
        "diff": diff,
        "diffTruncated": truncated,
        "changes": changes,
        "changesOmitted": file.changes.len().saturating_sub(SHOWN_CHANGES),
    })
}

fn summarize_plan(mode: &str, plan: &Plan) -> Map<String, Value> {
    let shown = plan.files.len().min(SHOWN_FILES);
    let mut budget = DIFF_BUDGET_TOTAL / shown.max(1);
    let build = |diff_budget: usize| -> Map<String, Value> {
        let mut data = Map::new();
        data.insert("mode".into(), json!(mode));
        data.insert("files".into(), json!(plan.files.iter().take(SHOWN_FILES).map(|file| summarize_file(file, diff_budget)).collect::<Vec<_>>()));
        data.insert(
            "skipped".into(),
            json!(plan.skipped.iter().take(SHOWN_LISTED).map(|item| json!({ "key": item.key, "reason": utf16_prefix(&item.reason, 300) })).collect::<Vec<_>>()),
        );
        data.insert(
            "unfixable".into(),
            json!(
                plan.unfixable
                    .iter()
                    .take(SHOWN_LISTED)
                    .map(|item| {
                        let mut entry = Map::new();
                        entry.insert("kind".into(), json!(item.kind));
                        if let Some(path) = &item.path {
                            entry.insert("path".into(), json!(utf16_prefix(path, 1024)));
                        }
                        if let Some(key) = &item.key {
                            entry.insert("key".into(), json!(key));
                        }
                        entry.insert("reason".into(), json!(utf16_prefix(&item.reason, 300)));
                        Value::Object(entry)
                    })
                    .collect::<Vec<_>>()
            ),
        );
        data.insert("notes".into(), json!(plan.notes.iter().take(10).map(|note| utf16_prefix(note, 400)).collect::<Vec<_>>()));
        data.insert(
            "counts".into(),
            json!({
                "filesChanged": plan.files.len(),
                "filesCreated": plan.files.iter().filter(|file| file.create).count(),
                "filesOmitted": plan.files.len().saturating_sub(SHOWN_FILES),
                "keysAdded": plan.counts.keys_added,
                "keysReplaced": plan.counts.keys_replaced,
                "keysOverridden": plan.counts.keys_overridden,
                "keysSkipped": plan.skipped.len(),
                "skippedOmitted": plan.skipped.len().saturating_sub(SHOWN_LISTED),
                "bomsAdded": plan.counts.boms_added,
                "quotesFixed": plan.counts.quotes_fixed,
                "keysCopied": plan.counts.keys_copied,
                "unfixable": plan.unfixable.len(),
                "unfixableOmitted": plan.unfixable.len().saturating_sub(SHOWN_LISTED),
            }),
        );
        data
    };
    let mut data = build(budget);
    for _ in 0..5 {
        if Value::Object(data.clone()).to_string().encode_utf16().count() <= DATA_BUDGET_UNITS {
            break;
        }
        budget /= 2;
        data = build(budget);
    }
    data
}

pub fn run(request: &Value) -> WriteResult<Value> {
    let (workspace, arguments) = parse_request(request)?;
    let mode = text(&arguments, "mode").unwrap_or("add").to_owned();
    let apply = flag(&arguments, "apply");
    let plan = if mode == "add" { plan_add(&workspace, &arguments)? } else { plan_fix(&workspace, &arguments)? };
    let data = summarize_plan(&mode, &plan);
    let paths: Vec<String> = plan.files.iter().map(|file| file.path.clone()).collect();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for file in &plan.files {
        for change in &file.changes {
            *kinds.entry(change.kind).or_default() += 1;
        }
    }
    let summary = kinds.iter().map(|(kind, count)| format!("{}: {count}", kind.replace('_', " "))).collect::<Vec<_>>().join(", ");
    let changes: Vec<Change> = plan.files.into_iter().map(|file| Change { path: file.path, before: file.before, after: file.after, delete: false }).collect();
    let prepared = Prepared {
        unchanged: apply && changes.is_empty(),
        proposed: paths,
        summary,
        operation_data: json!({ "kinds": kinds }),
        operation_id: "localisation-changes".to_owned(),
        changes,
        data,
        diagnostics: Vec::new(),
    };
    finish(&workspace, &SPEC, apply, prepared)
}
