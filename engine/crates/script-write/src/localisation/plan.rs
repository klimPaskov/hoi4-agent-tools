//! Ported from `src/hoi4_agent_tools/localisation/write-plan.ts` (`planAdd`, `planFix`,
//! `normalizeLocalisationPath`) and `write-operations.ts` (`summarizePlan`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::diff::document_diff;
use super::format::{self, LineKind, LocDocument, LocEncoding, ScannedDocument};
use crate::source::{WriteError, WriteResult, fail};

const LANGUAGES: [&str; 10] = ["english", "french", "german", "spanish", "polish", "russian", "braz_por", "japanese", "simp_chinese", "korean"];
const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 16;
/// `SOURCE_MAX_BYTES`: a mod file above this is not read.
const SOURCE_MAX_BYTES: u64 = 33_554_432;
const LAYER_FILE_LIMIT: u64 = 16 * 1024 * 1024;

const SHOWN_FILES: usize = 10;
const SHOWN_CHANGES: usize = 6;
const SHOWN_LISTED: usize = 15;
const DIFF_BUDGET_TOTAL: usize = 10_000;
/// The whole result must stay under the 32 KiB wire budget with its envelope.
const DATA_BUDGET: usize = 22_000;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Add,
    Fix,
}

#[derive(Deserialize)]
struct Entry {
    key: String,
    text: String,
}

/// Keys the script uses that no language defines. A test passes one; otherwise the audit of
/// `hoi4_engine::localisation` answers.
#[derive(Deserialize, Clone)]
pub struct UndefinedKeys {
    available: bool,
    #[serde(default)]
    keys: Vec<UndefinedKey>,
    #[serde(default)]
    total: usize,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize, Clone)]
struct UndefinedKey {
    key: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    mod_root: PathBuf,
    game_root: Option<PathBuf>,
    #[serde(default)]
    dependencies: Vec<PathBuf>,
    /// The folders of the game, its DLC and the dependencies, in load order.
    #[serde(default)]
    layers: Vec<PathBuf>,
    #[serde(default)]
    include_dlc: bool,
    mode: Mode,
    #[serde(default)]
    applied: bool,
    language: String,
    file: Option<String>,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    entries: Vec<Entry>,
    #[serde(default)]
    fixes: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
    undefined_keys: Option<UndefinedKeys>,
}

#[derive(Serialize, Clone)]
struct Change {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
}

fn change(kind: &'static str, key: &str, line: usize) -> Change {
    Change { kind, key: Some(key.to_owned()), line: Some(line) }
}

#[derive(Serialize)]
struct Skipped {
    key: String,
    reason: String,
}

#[derive(Serialize)]
struct Unfixable {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    reason: String,
}

#[derive(Serialize, Default, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct Counts {
    keys_added: usize,
    keys_replaced: usize,
    keys_overridden: usize,
    boms_added: usize,
    quotes_fixed: usize,
    keys_copied: usize,
}

#[derive(Default)]
struct Plan {
    skipped: Vec<Skipped>,
    unfixable: Vec<Unfixable>,
    notes: Vec<String>,
    counts: Counts,
}

// ---------------------------------------------------------------------------------------------
// Paths

fn invalid_path(field: &str, value: &str, message: &str) -> WriteError {
    let path = truncate(value, 200);
    WriteError::new("LOCALISATION_PATH_INVALID", format!("{field}: {message}"), json!({ "field": field, "path": path }))
}

/// A mod-relative path under `localisation/`, normalised to forward slashes. Absolute paths,
/// drive letters, parent segments, NUL bytes and anything outside `localisation/` are refused.
pub fn normalize_path(value: &str, field: &str) -> WriteResult<String> {
    if value.contains('\0') {
        return Err(invalid_path(field, value, "contains a NUL byte"));
    }
    let bytes = value.as_bytes();
    let drive = bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if drive || value.starts_with('/') || value.starts_with('\\') {
        return Err(invalid_path(field, value, "must be relative to the mod, not an absolute path"));
    }
    let forward = value.replace('\\', "/");
    let parts: Vec<&str> = forward.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    if parts.contains(&"..") {
        return Err(invalid_path(field, value, "parent segments (..) are not allowed"));
    }
    if parts.first() != Some(&"localisation") {
        return Err(invalid_path(field, value, "must be inside the mod's localisation/ folder"));
    }
    for part in &parts {
        let usable = part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ' ' | '-')) && !part.ends_with(['.', ' ']);
        if !usable {
            let name: String = part.chars().take(80).collect();
            return Err(invalid_path(field, value, &format!("\"{name}\" is not a usable file or folder name")));
        }
    }
    Ok(parts.join("/"))
}

fn file_suffix(language: &str) -> String {
    format!("_l_{language}.yml")
}

fn language_of_file(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let stem = lower.strip_suffix(".yml")?;
    let language =
        stem.match_indices("_l_").map(|(at, _)| &stem[at + 3..]).find(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c == '_'))?;
    LANGUAGES.into_iter().find(|known| *known == language)
}

fn in_replace_folder(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() > 2 && parts[1..parts.len() - 1].contains(&"replace")
}

fn joined(root: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(root.to_path_buf(), |path, part| path.join(part))
}

// ---------------------------------------------------------------------------------------------
// Reading

fn read_failed(path: &Path, error: &std::io::Error) -> WriteError {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    WriteError::new("LOCALISATION_READ_FAILED", format!("Cannot read {name}: {error}"), json!({}))
}

fn walk(directory: &Path, relative: &str, depth: usize, out: &mut Vec<String>) -> WriteResult<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(read_failed(directory, &error)),
    };
    let mut entries = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|error| read_failed(directory, &error))?;
        let kind = entry.file_type().map_err(|error| read_failed(directory, &error))?;
        entries.push((entry.file_name().to_string_lossy().into_owned(), kind));
    }
    entries.sort_by(|a, b| compare_code_units(&a.0, &b.0));
    for (name, kind) in entries {
        // A link could lead out of the folder; the localisation tree is plain files and folders.
        if kind.is_symlink() {
            continue;
        }
        let next = format!("{relative}/{name}");
        if kind.is_dir() {
            walk(&directory.join(&name), &next, depth + 1, out)?;
        } else if kind.is_file() && name.to_ascii_lowercase().ends_with(".yml") {
            out.push(next);
            if out.len() > MAX_FILES {
                return fail("LOCALISATION_TOO_MANY_FILES", format!("The localisation folder holds more than {MAX_FILES} files"), json!({}));
            }
        }
    }
    Ok(())
}

/// The mod-relative paths of a root's localisation files; none when it has no real folder inside it.
fn localisation_files(root: &Path) -> WriteResult<Vec<String>> {
    let folder = root.join("localisation");
    let mut out = Vec::new();
    let status = match fs::symlink_metadata(&folder) {
        Ok(status) => status,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(read_failed(&folder, &error)),
    };
    if status.is_symlink() || !status.is_dir() {
        return Ok(out);
    }
    let inside = |path: &Path| fs::canonicalize(path).map_err(|error| read_failed(path, &error));
    if inside(&folder)?.starts_with(inside(root)?) {
        walk(&folder, "localisation", 0, &mut out)?;
    }
    Ok(out)
}

struct ModFile {
    path: String,
    bytes: Vec<u8>,
    sha256: Option<String>,
    too_large: bool,
    document: Option<LocDocument>,
    scan: Option<ScannedDocument>,
    language: Option<&'static str>,
    replace: bool,
}

/// The mod's localisation files, in walk order and by path.
struct Mod {
    files: Vec<ModFile>,
    by_path: HashMap<String, usize>,
}

impl Mod {
    fn read(root: &Path) -> WriteResult<Self> {
        let mut files = Vec::new();
        for path in localisation_files(root)? {
            let absolute = joined(root, &path);
            let status = fs::symlink_metadata(&absolute).map_err(|error| read_failed(&absolute, &error))?;
            let too_large = status.len() > SOURCE_MAX_BYTES;
            let bytes = if too_large { Vec::new() } else { fs::read(&absolute).map_err(|error| read_failed(&absolute, &error))? };
            let document = if too_large { None } else { format::decode(&bytes) };
            files.push(ModFile {
                sha256: (!too_large).then(|| sha256_hex(&bytes)),
                scan: document.as_ref().map(format::scan_document),
                language: language_of_file(&path),
                replace: in_replace_folder(&path),
                too_large,
                document,
                bytes,
                path,
            });
        }
        let by_path = files.iter().enumerate().map(|(index, file)| (file.path.clone(), index)).collect();
        Ok(Self { files, by_path })
    }

    fn get(&self, path: &str) -> Option<&ModFile> {
        self.by_path.get(path).map(|&index| &self.files[index])
    }

    fn sorted(&self) -> Vec<&ModFile> {
        let mut files: Vec<&ModFile> = self.files.iter().collect();
        files.sort_by(|a, b| compare_code_units(&a.path, &b.path));
        files
    }
}

/// Which of `wanted` the game, its DLC or a dependency define in `language`.
fn keys_from_other_layers(layers: &[PathBuf], language: &str, wanted: &HashSet<&str>) -> WriteResult<HashSet<String>> {
    let mut found = HashSet::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let suffix = file_suffix(language);
    for root in layers {
        for path in localisation_files(root)? {
            if !path.to_ascii_lowercase().ends_with(&suffix) {
                continue;
            }
            let absolute = joined(root, &path);
            let status = fs::symlink_metadata(&absolute).map_err(|error| read_failed(&absolute, &error))?;
            if status.len() > LAYER_FILE_LIMIT {
                continue;
            }
            let bytes = fs::read(&absolute).map_err(|error| read_failed(&absolute, &error))?;
            for line in String::from_utf8_lossy(&bytes).split(['\n', '\r', '\u{2028}', '\u{2029}']) {
                if let Some((key, _)) = line.trim_start_matches([' ', '\t']).split_once(':')
                    && wanted.contains(key)
                {
                    found.insert(key.to_owned());
                }
            }
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// Working copies

struct Work {
    document: LocDocument,
    before: Option<Vec<u8>>,
    changes: Vec<Change>,
}

/// The files being changed, by path.
#[derive(Default)]
struct WorkSet(BTreeMap<String, Work>);

impl WorkSet {
    fn existing(&mut self, files: &Mod, path: &str) -> Option<&mut Work> {
        if !self.0.contains_key(path) {
            let file = files.get(path)?;
            let work = Work { document: file.document.clone()?, before: Some(file.bytes.clone()), changes: Vec::new() };
            self.0.insert(path.to_owned(), work);
        }
        self.0.get_mut(path)
    }

    fn target(&mut self, files: &Mod, target: &Target) -> WriteResult<&mut Work> {
        if target.create {
            let created = Change { kind: "create_file", key: None, line: None };
            let work = Work { document: format::new_document(), before: None, changes: vec![created] };
            self.0.insert(target.path.clone(), work);
        }
        match self.existing(files, &target.path) {
            Some(work) => Ok(work),
            None => fail("LOCALISATION_TARGET_UNSUITABLE", format!("{} cannot take new keys", target.path), json!({ "path": target.path })),
        }
    }
}

struct Target {
    path: String,
    create: bool,
}

fn mod_folder_name(root: &Path) -> String {
    let name = root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let mut clean = String::new();
    let mut replaced = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
            clean.push(c);
            replaced = false;
        } else if !replaced {
            clean.push('_');
            replaced = true;
        }
    }
    let clean = clean.trim_start_matches(['.', '_', '-']);
    if clean.is_empty() { "mod".to_owned() } else { clean.to_owned() }
}

fn default_target(root: &Path, language: &str, replace: bool) -> String {
    let name = mod_folder_name(root);
    let suffix = file_suffix(language);
    if replace { format!("localisation/{language}/replace/{name}_replace{suffix}") } else { format!("localisation/{language}/{name}{suffix}") }
}

/// The file to append to: the mod's file with the most keys for the language, else a new one.
fn pick_target(root: &Path, files: &Mod, language: &str, replace: bool) -> WriteResult<Target> {
    let mut best: Option<(&str, usize)> = None;
    for file in files.sorted() {
        if file.language != Some(language) || file.replace != replace {
            continue;
        }
        let Some(scan) = &file.scan else { continue };
        if !scan.headers.iter().any(|(_, found)| found == language) {
            continue;
        }
        let count = scan.entries.iter().filter(|entry| entry.language.as_deref() == Some(language)).count();
        if best.is_none_or(|(_, most)| count > most) {
            best = Some((&file.path, count));
        }
    }
    if let Some((path, _)) = best {
        return Ok(Target { path: path.to_owned(), create: false });
    }
    let path = default_target(root, language, replace);
    if files.get(&path).is_some() {
        return fail(
            "LOCALISATION_TARGET_UNSUITABLE",
            format!("{path} exists but cannot take new keys (not valid UTF-8 or no l_{language}: header); run mode \"fix\" first or pass file"),
            json!({ "path": path }),
        );
    }
    Ok(Target { path, create: true })
}

/// The file a call names for its new keys.
fn explicit_target(files: &Mod, path: &str, language: &str) -> WriteResult<Target> {
    let Some(file) = files.get(path) else { return Ok(Target { path: path.to_owned(), create: true }) };
    let Some(scan) = &file.scan else {
        return fail(
            "LOCALISATION_FILE_ENCODING",
            format!("{path} is not valid UTF-8 or UTF-16; run mode \"fix\" or recreate it before adding keys"),
            json!({ "path": path }),
        );
    };
    if !scan.headers.is_empty() && !scan.headers.iter().any(|(_, found)| found == language) {
        return fail("LOCALISATION_FILE_HEADER", format!("{path} has no l_{language}: header"), json!({ "path": path }));
    }
    Ok(Target { path: path.to_owned(), create: false })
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

struct Fresh<'a> {
    key: &'a str,
    raw: String,
    replaces_other_layer: bool,
}

fn plan_add(request: &Request, work: &mut WorkSet, plan: &mut Plan) -> WriteResult<Mod> {
    let language = request.language.as_str();
    let explicit = match &request.file {
        None => None,
        Some(file) => {
            let path = normalize_path(file, "file")?;
            let suffix = file_suffix(language);
            if !path.ends_with(&suffix) || !path.contains('/') {
                return Err(invalid_path("file", file, &format!("must be a localisation/ path ending in {suffix}")));
            }
            Some(path)
        }
    };
    let files = Mod::read(&request.mod_root)?;

    let mut definitions: HashMap<&str, Vec<Definition>> = HashMap::new();
    for file in &files.files {
        let Some(scan) = file.scan.as_ref().filter(|_| file.language == Some(language)) else { continue };
        for scanned in scan.entries.iter().filter(|entry| entry.language.as_deref() == Some(language)) {
            definitions.entry(&scanned.entry.key).or_default().push(Definition {
                path: file.path.clone(),
                line_index: scanned.line_index,
                value: scanned.entry.value.clone(),
                prefix: scanned.entry.prefix.clone(),
                tail: scanned.entry.tail.clone(),
            });
        }
    }

    let undefined: HashSet<&str> = request.entries.iter().map(|entry| entry.key.as_str()).filter(|key| !definitions.contains_key(key)).collect();
    let elsewhere = keys_from_other_layers(&request.layers, language, &undefined)?;

    let mut fresh: Vec<Fresh> = Vec::new();
    for entry in &request.entries {
        let raw = format::escape_text(&entry.text);
        let skip = |reason: String| Skipped { key: entry.key.clone(), reason };
        if format::ends_with_lone_backslash(&raw) {
            plan.skipped.push(skip("the text ends with a backslash that would escape the closing quote".to_owned()));
            continue;
        }
        let Some(existing) = definitions.get(entry.key.as_str()) else {
            fresh.push(Fresh { key: &entry.key, raw, replaces_other_layer: elsewhere.contains(&entry.key) });
            continue;
        };
        let differing: Vec<&Definition> = existing.iter().filter(|definition| definition.value != raw).collect();
        let Some(first) = differing.first() else {
            plan.skipped.push(skip("unchanged: the mod already defines it with this text".to_owned()));
            continue;
        };
        if !request.replace {
            plan.skipped.push(skip(format!("defined in {}:{} with different text; set replace to true to rewrite it", first.path, first.line_index + 1)));
            continue;
        }
        for definition in differing {
            let Some(target) = work.existing(&files, &definition.path) else { continue };
            let Some(line) = target.document.lines.get_mut(definition.line_index) else { continue };
            line.content = format!("{}\"{raw}\"{}", definition.prefix, definition.tail);
            target.changes.push(change("replace_key", &entry.key, definition.line_index + 1));
            plan.counts.keys_replaced += 1;
        }
    }

    // Group the new keys by target file, keeping the request's order.
    let mut groups: Vec<(Target, Vec<&Fresh>)> = Vec::new();
    for item in &fresh {
        let target = match &explicit {
            Some(path) => explicit_target(&files, path, language)?,
            None => pick_target(&request.mod_root, &files, language, item.replaces_other_layer)?,
        };
        match groups.iter_mut().find(|(known, _)| known.path == target.path) {
            Some((_, items)) => items.push(item),
            None => groups.push((target, vec![item])),
        }
    }
    groups.sort_by(|a, b| compare_code_units(&a.0.path, &b.0.path));
    let mut override_paths: Vec<String> = Vec::new();
    for (target, items) in &groups {
        let file = work.target(&files, target)?;
        let style = if target.create { format::new_file_style() } else { format::detect_style(&file.document) };
        let added: Vec<String> = items.iter().map(|item| format::format_entry_line(&style, item.key, &item.raw)).collect();
        let lines = format::append_entries(&mut file.document, language, &added);
        for (item, line) in items.iter().zip(lines) {
            let kind = if item.replaces_other_layer { "override_key" } else { "add_key" };
            file.changes.push(change(kind, item.key, line));
            if item.replaces_other_layer {
                plan.counts.keys_overridden += 1;
                if !override_paths.contains(&target.path) {
                    override_paths.push(target.path.clone());
                }
            } else {
                plan.counts.keys_added += 1;
            }
        }
        if !target.create && file.document.target == LocEncoding::Utf8 {
            plan.notes.push(format!("{} has no byte order mark, so the game ignores it; run mode \"fix\".", target.path));
        }
    }
    if plan.counts.keys_overridden > 0 {
        let names: Vec<&str> = fresh.iter().filter(|item| item.replaces_other_layer).map(|item| item.key).collect();
        let shown = names.iter().take(5).copied().collect::<Vec<_>>().join(", ");
        let more = if names.len() > 5 { ", ..." } else { "" };
        let how = if override_paths.iter().all(|path| in_replace_folder(path)) {
            " from a replace folder, which the game loads with priority".to_owned()
        } else {
            format!(", but {} is not in a replace folder, so the game may keep its own text and list the key twice in text.log", override_paths.join(", "))
        };
        plan.notes.push(format!("{} key(s) are defined by the game or a dependency ({shown}{more}): the new entries override them{how}.", names.len()));
    }
    drop(definitions);
    Ok(files)
}

// ---------------------------------------------------------------------------------------------
// Mode fix

fn plan_fix(request: &Request, work: &mut WorkSet, plan: &mut Plan) -> WriteResult<Mod> {
    let fixes = |name: &str| request.fixes.iter().any(|fix| fix == name);
    let files = Mod::read(&request.mod_root)?;

    // `paths` limit which files change. A path is a file or a folder under localisation/.
    let filters = request.paths.iter().map(|path| normalize_path(path, "paths")).collect::<WriteResult<Vec<_>>>()?;
    let matches = |path: &str, filter: &str| path.strip_prefix(filter).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    let allowed = |path: &str| filters.is_empty() || filters.iter().any(|filter| matches(path, filter));
    for filter in &filters {
        if !files.files.iter().any(|file| matches(&file.path, filter)) {
            let reason = "no localisation file matches this path".to_owned();
            plan.unfixable.push(Unfixable { kind: "path", path: Some(filter.clone()), key: None, reason });
        }
    }

    for file in files.sorted() {
        if !allowed(&file.path) || (!fixes("bom") && !fixes("quotes")) {
            continue;
        }
        let Some(target) = work.existing(&files, &file.path) else {
            let reason =
                if file.too_large { "the file is larger than the supported size" } else { "the file is not valid UTF-8 or UTF-16, so its encoding is unclear" };
            plan.unfixable.push(Unfixable { kind: "encoding", path: Some(file.path.clone()), key: None, reason: reason.to_owned() });
            continue;
        };
        let document = &mut target.document;
        if fixes("bom") && !document.lines.is_empty() && document.encoding != LocEncoding::Utf8Bom {
            document.target = LocEncoding::Utf8Bom;
            let kind = if document.encoding == LocEncoding::Utf8 { "add_bom" } else { "reencode_utf16" };
            target.changes.push(Change { kind, key: None, line: None });
            plan.counts.boms_added += 1;
        }
        if fixes("quotes") && file.language.is_some() {
            for index in 0..document.lines.len() {
                let LineKind::Broken(broken) = format::classify_line(&document.lines[index].content) else { continue };
                match format::repair_value(&broken, document.lines.get(index + 1).map(|line| line.content.as_str())) {
                    Ok(content) => {
                        document.lines[index].content = content;
                        target.changes.push(change("fix_quote", &broken.key, index + 1));
                        plan.counts.quotes_fixed += 1;
                    }
                    Err(reason) => plan.unfixable.push(Unfixable {
                        kind: "quote",
                        path: Some(file.path.clone()),
                        key: Some(broken.key.clone()),
                        reason: format!("line {}: {reason}", index + 1),
                    }),
                }
            }
        }
    }

    if fixes("missing_languages") {
        plan_missing_languages(request, &files, work, plan, &allowed)?;
    }
    Ok(files)
}

fn plan_missing_languages(request: &Request, files: &Mod, work: &mut WorkSet, plan: &mut Plan, allowed: &dyn Fn(&str) -> bool) -> WriteResult<()> {
    // The mod's English keys in file order; the first definition of a key wins.
    let mut english: Vec<(&str, &str, bool)> = Vec::new();
    let mut defined: HashMap<&str, HashSet<&str>> = HashMap::new();
    for file in files.sorted() {
        let (Some(language), Some(scan)) = (file.language, &file.scan) else { continue };
        for scanned in scan.entries.iter().filter(|entry| entry.language.as_deref() == Some(language)) {
            let new = defined.entry(language).or_default().insert(&scanned.entry.key);
            if language == "english" && new {
                english.push((&scanned.entry.key, &scanned.entry.value, file.replace));
            }
        }
    }
    let none = HashSet::new();
    for language in LANGUAGES.into_iter().filter(|language| *language != "english") {
        let have = defined.get(language).unwrap_or(&none);
        // A language the mod supports holds at least a quarter of its English keys
        // (the rule hoi4.localisation_inspect uses).
        if english.is_empty() || have.len() * 4 < english.len() {
            continue;
        }
        let missing: Vec<_> = english.iter().filter(|(key, ..)| !have.contains(key)).collect();
        if missing.is_empty() {
            continue;
        }
        // The game's own translation of a key the mod overrides in English must not be hidden.
        let elsewhere = keys_from_other_layers(&request.layers, language, &missing.iter().map(|(key, ..)| *key).collect())?;
        for replace in [false, true] {
            let items: Vec<_> = missing.iter().filter(|(key, _, in_replace)| *in_replace == replace && !elsewhere.contains(*key)).collect();
            if items.is_empty() {
                continue;
            }
            let target = pick_target(&request.mod_root, files, language, replace)?;
            if !allowed(&target.path) {
                continue;
            }
            let file = work.target(files, &target)?;
            let style = if target.create { format::new_file_style() } else { format::detect_style(&file.document) };
            let added: Vec<String> = items.iter().map(|(key, value, _)| format::format_entry_line(&style, key, value)).collect();
            let lines = format::append_entries(&mut file.document, language, &added);
            for ((key, ..), line) in items.iter().zip(lines) {
                file.changes.push(change("copy_missing_key", key, line));
            }
            plan.counts.keys_copied += items.len();
        }
    }

    let report = request.undefined_keys.clone().unwrap_or_else(|| audit_undefined_keys(request));
    if !report.available {
        plan.notes.push(format!("Keys that script uses and no language defines were not checked: the engine is unavailable ({}).", report.reason));
        return Ok(());
    }
    let listed = report.keys.len();
    for item in report.keys {
        let reason = "script uses this key and no language defines it; the fixer never invents text, so use mode \"add\" with the text".to_owned();
        plan.unfixable.push(Unfixable { kind: "undefined_key", path: item.path, key: Some(item.key), reason });
    }
    if report.total > listed {
        plan.notes.push(format!("{} keys are used by script and defined nowhere; the first {listed} are listed.", report.total));
    }
    Ok(())
}

fn audit_undefined_keys(request: &Request) -> UndefinedKeys {
    let unavailable = |reason: String| UndefinedKeys { available: false, keys: Vec::new(), total: 0, reason };
    let body = json!({
        "game": request.game_root,
        "mod": request.mod_root,
        "dependencies": request.dependencies,
        "includeDlc": request.include_dlc,
        "mode": "audit",
        "limit": 50,
    });
    let audit_request = match serde_json::from_value(body) {
        Ok(audit_request) => audit_request,
        Err(_) => return unavailable("engine_error".to_owned()),
    };
    let response = match hoi4_engine::localisation::respond(&audit_request) {
        Ok(response) => response,
        Err((code, _)) => return unavailable(code.to_owned()),
    };
    let Some(audit) = response.audit else { return unavailable("engine_error".to_owned()) };
    let keys: Vec<UndefinedKey> = audit
        .problems
        .into_iter()
        .filter(|problem| problem.code == "LOC_KEY_UNDEFINED")
        .filter_map(|problem| {
            let path = problem.path;
            let relative = !path.is_empty() && !path.starts_with(['/', '\\']) && path.as_bytes().get(1) != Some(&b':') && path.len() <= 1024;
            Some(UndefinedKey { key: problem.key?, path: relative.then(|| path.replace('\\', "/")) })
        })
        .collect();
    let total = keys.len().max(audit.counts.get("LOC_KEY_UNDEFINED").copied().unwrap_or(0));
    UndefinedKeys { available: true, keys, total, reason: String::new() }
}

// ---------------------------------------------------------------------------------------------
// The answer

struct Planned {
    path: String,
    action: &'static str,
    work: Work,
}

/// The first `units` UTF-16 units, as JavaScript's `slice`, never half a surrogate pair.
fn truncate(text: &str, units: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= units
        })
        .collect()
}

fn listed(path: &Option<String>, key: &Option<String>, kind: &str, reason: &str) -> Value {
    let mut item = Map::new();
    item.insert("kind".into(), json!(kind));
    if let Some(path) = path {
        item.insert("path".into(), json!(truncate(path, 1024)));
    }
    if let Some(key) = key {
        item.insert("key".into(), json!(key));
    }
    item.insert("reason".into(), json!(truncate(reason, 300)));
    Value::Object(item)
}

/// The tool's data, bounded so the whole result stays under the wire budget.
fn summary(request: &Request, plan: &Plan, files: &[Planned]) -> Value {
    let shown = &files[..files.len().min(SHOWN_FILES)];
    let build = |diff_budget: usize| {
        let counts = plan.counts;
        json!({
            "mode": if request.mode == Mode::Add { "add" } else { "fix" },
            "applied": request.applied,
            "files": shown.iter().map(|file| {
                let (diff, truncated) = document_diff(&file.work.document, &file.path, diff_budget);
                let changes = &file.work.changes[..file.work.changes.len().min(SHOWN_CHANGES)];
                json!({
                    "path": file.path,
                    "action": file.action,
                    "diff": diff,
                    "diffTruncated": truncated,
                    "changes": changes,
                    "changesOmitted": file.work.changes.len() - changes.len(),
                })
            }).collect::<Vec<_>>(),
            "skipped": plan.skipped.iter().take(SHOWN_LISTED).map(|item| json!({ "key": item.key, "reason": truncate(&item.reason, 300) })).collect::<Vec<_>>(),
            "unfixable": plan.unfixable.iter().take(SHOWN_LISTED).map(|item| listed(&item.path, &item.key, item.kind, &item.reason)).collect::<Vec<_>>(),
            "notes": plan.notes.iter().take(10).map(|note| truncate(note, 400)).collect::<Vec<_>>(),
            "counts": {
                "filesChanged": files.len(),
                "filesCreated": files.iter().filter(|file| file.action == "create").count(),
                "filesOmitted": files.len() - shown.len(),
                "keysAdded": counts.keys_added,
                "keysReplaced": counts.keys_replaced,
                "keysOverridden": counts.keys_overridden,
                "keysSkipped": plan.skipped.len(),
                "skippedOmitted": plan.skipped.len().saturating_sub(SHOWN_LISTED),
                "bomsAdded": counts.boms_added,
                "quotesFixed": counts.quotes_fixed,
                "keysCopied": counts.keys_copied,
                "unfixable": plan.unfixable.len(),
                "unfixableOmitted": plan.unfixable.len().saturating_sub(SHOWN_LISTED),
            },
        })
    };
    let mut budget = DIFF_BUDGET_TOTAL / shown.len().max(1);
    let mut data = build(budget);
    for _ in 0..5 {
        if data.to_string().encode_utf16().count() <= DATA_BUDGET {
            break;
        }
        budget /= 2;
        data = build(budget);
    }
    data
}

/// The plan's JSON and, concatenated in its file order, each file's bytes after and before.
pub fn answer(request: &Request) -> WriteResult<(Value, Vec<u8>)> {
    if !LANGUAGES.contains(&request.language.as_str()) {
        return fail("invalid_request", "Unknown localisation language", json!({}));
    }
    let mut work = WorkSet::default();
    let mut plan = Plan::default();
    let files = match request.mode {
        Mode::Add => plan_add(request, &mut work, &mut plan)?,
        Mode::Fix => plan_fix(request, &mut work, &mut plan)?,
    };
    let planned: Vec<Planned> = {
        let mut planned: Vec<Planned> = work
            .0
            .into_iter()
            .filter(|(_, work)| format::document_changed(&work.document))
            .map(|(path, work)| Planned { action: if work.before.is_none() { "create" } else { "update" }, path, work })
            .collect();
        planned.sort_by(|a, b| compare_code_units(&a.path, &b.path));
        planned
    };
    let data = summary(request, &plan, &planned);
    let mut payload = Vec::new();
    let described: Vec<Value> = planned
        .iter()
        .map(|file| {
            let after = format::encode(&file.work.document);
            let after_size = after.len();
            payload.extend(after);
            let before_size = file.work.before.as_ref().map(|before| {
                payload.extend_from_slice(before);
                before.len()
            });
            json!({ "path": file.path, "action": file.action, "changes": file.work.changes, "afterBytes": after_size, "beforeBytes": before_size })
        })
        .collect();
    let consulted: Vec<Value> =
        files.files.iter().filter_map(|file| file.sha256.as_ref().map(|sha256| json!({ "path": file.path, "sha256": sha256 }))).collect();
    let answer = json!({
        "files": described,
        "skipped": plan.skipped,
        "unfixable": plan.unfixable,
        "notes": plan.notes,
        "consulted": consulted,
        "counts": plan.counts,
        "data": data,
    });
    Ok((answer, payload))
}
