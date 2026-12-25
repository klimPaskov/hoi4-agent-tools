//! `hoi4.error_log`: the game's own `logs/error.log` as located, grouped findings.
//!
//! Ported from `src/hoi4_agent_tools/reference/error-log.ts` and the `hoi4.error_log` branch of
//! `reference/operations.ts` in packet at5-health. The log is found from the user-data folder
//! (configured, the parent of the mod folder, or the platform default); no client-supplied path is
//! ever read.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use hoi4_engine::symbol_index::reader::{self, is_js_space};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::jsre;
use crate::known_mistakes::known_mistake_for_log_message;
use crate::paths::{basename, below, dirname, is_absolute, iso, mtime_ms, parse_iso, resolve, slashes};
use crate::util::{service_result, slice_units};
use crate::view::{ToolError, ToolResult, View};

/// The newest part of a very large log is read; the game writes it anew on every launch.
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MESSAGE_CHARACTERS: usize = 600;
const SOURCE_EXTENSIONS: &str = "txt|gui|gfx|yml|csv|asset|lua|mod|shader|fxh|json|map|bmp|dds|tga|png";
const CONTENT_FOLDERS: &str = "common|events|history|interface|gfx|localisation|localisation_synced|map|music|sound|portraits|tutorial";
const HISTORY_FILE: &str = "error-log-history.json";
const MAX_HISTORY_ENTRIES: usize = 5_000;
const MOD_CHANGE_FILE_LIMIT: usize = 100_000;

fn header_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^\[(\d{2}:\d{2}:\d{2})\]\[([^\]:]+?)(?:\.cpp)?(?::\d+)?\]:\s?(.*)$", false))
}

fn quoted_file_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(&format!(r#"(?:in |)file:?\s*"([^"]+\.(?:{SOURCE_EXTENSIONS}))""#), true))
}

fn bare_path_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(&format!(r#"((?:[A-Za-z]:)?[\w .\-/\\]*?(?:{CONTENT_FOLDERS})[/\\][^\s"',;:]+?\.(?:{SOURCE_EXTENSIONS}))\b"#), false))
}

fn line_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"(?:near\s+)?line\s*:?\s*(\d{1,7})", true))
}

fn file_line_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(&format!(r"\.(?:{SOURCE_EXTENSIONS}):(\d{{1,7}})\b"), true))
}

fn category_rules() -> &'static [(&'static str, Regex)] {
    static RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    RULES.get_or_init(|| {
        let rule = |category, pattern: &str| (category, jsre::must(pattern, true));
        vec![
            rule("syntax", r"unexpected (?:token|end)|missing (?:closing |opening )?(?:brace|bracket)|parse error|malformed|unbalanced"),
            rule("duplicate", r"duplicate|already (?:exists|defined|registered)|defined (?:twice|multiple times)"),
            rule("localisation", r"locali[sz]"),
            rule("effect", r"\beffect\b"),
            rule("trigger", r"\btrigger\b|\bcondition\b"),
            rule("scope", r"\bscope\b"),
            rule("graphics", r"texture|sprite|\.dds|\.tga|\.png|gfx|\bfont\b|\bmesh\b|\bentity\b|animation"),
            rule("interface", r"\bgui\b|window|\bwidget\b|scripted ?gui"),
            rule("map", r"province|strategic ?region|\bstate\b|adjacenc|supply|railway|\bmap\b"),
            rule("missing_reference", r"not found|unknown|doesn'?t exist|does not exist|invalid|missing|could not find|failed to (?:find|load)"),
        ]
    })
}

fn module_categories() -> &'static [(Regex, &'static str)] {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    RULES.get_or_init(|| {
        let rule = |pattern: &str, category| (jsre::must(pattern, true), category);
        vec![
            rule(r"locali[sz]", "localisation"),
            rule(r"^(?:effect|effectbase|effects)", "effect"),
            rule(r"^(?:trigger|triggerbase|triggers)", "trigger"),
            rule(r"gfx|texture|sprite|font|graphic", "graphics"),
            rule(r"gui|window|widget", "interface"),
            rule(r"province|map|state|region|supply|railway|adjacenc", "map"),
            rule(r"persistent|parse|pdx_?data|script", "syntax"),
        ]
    })
}

/// What to do about each kind of entry; names the tool that narrows it down.
pub fn category_hint(category: &str) -> &'static str {
    match category {
        "syntax" => "Check braces, quotes and assignments near the named line; hoi4.script_validate with the file path pinpoints it.",
        "duplicate" => "Two active definitions share a name: rename one, or remove the copy that overrides the other.",
        "localisation" => "Add the key to a UTF-8 with BOM .yml under localisation/<language>/ (key: \"Text\", no :0), or correct the key name.",
        "effect" => {
            "Check that the effect exists and takes these arguments in this scope: hoi4.script_validate on the file, hoi4.reference_search for its documentation."
        }
        "trigger" => {
            "Check that the trigger exists and takes these arguments in this scope: hoi4.script_validate on the file, hoi4.reference_search for its documentation."
        }
        "scope" => "A command runs in the wrong scope: check the enclosing scope changes with hoi4.script_validate.",
        "graphics" => "Register the sprite in a .gfx file, and check the texture path, file name case and DDS format.",
        "interface" => "Check the .gui element and sprite names; hoi4.gui_inspect shows the window and its missing assets.",
        "map" => "Check the named province, state or region with hoi4.map_inspect; map errors can stop the game loading without debug mode.",
        "missing_reference" => "The named object is not defined in any active layer: hoi4.source_lookup confirms, then define it or fix the name.",
        _ => "Read the message and the named file; hoi4.source_lookup locates the definition.",
    }
}

/// Reduce a message to its shape: names, numbers, quoted values and paths become placeholders.
pub fn error_log_pattern(message: &str) -> String {
    static RES: OnceLock<[Regex; 5]> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            jsre::must(r#""[^"]*""#, false),
            jsre::must(&format!(r"[\w./\\:-]+\.(?:{SOURCE_EXTENSIONS})\b"), false),
            jsre::must(r"\b[a-z_][\w]*\.\d+\b", false),
            jsre::must(r"\b[a-z0-9]+(?:_[a-z0-9]+)+\b", false),
            jsre::must(r"-?\b\d+(?:\.\d+)?\b", false),
        ]
    });
    let lowered = message.to_lowercase();
    let step = res[0].replace_all(&lowered, "<v>");
    let step = res[1].replace_all(&step, "<file>");
    let step = res[2].replace_all(&step, "<id>");
    let step = res[3].replace_all(&step, "<name>");
    let step = res[4].replace_all(&step, "<n>");
    let collapsed = collapse_space(&step);
    slice_units(js_trim(&collapsed), 300)
}

/// `.replace(/\s+/gu, ' ')`.
pub fn collapse_space(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if is_js_space(c) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

/// `String.prototype.trim`.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

pub fn classify_log_message(module: &str, message: &str) -> &'static str {
    for (category, pattern) in category_rules() {
        if *category != "missing_reference" && pattern.is_match(message) {
            return category;
        }
    }
    for (pattern, category) in module_categories() {
        if pattern.is_match(module) {
            return category;
        }
    }
    if category_rules().last().is_some_and(|(_, pattern)| pattern.is_match(message)) { "missing_reference" } else { "other" }
}

/// The source layer of a path and the folder that has it.
#[derive(Debug, Clone)]
pub struct LayerFound {
    pub layer: &'static str,
    pub root: Option<String>,
    pub modified: Option<f64>,
}

/// The first layer, in override order, that has the file, with its root folder.
pub fn source_layer_of(view: &View, relative_path: &str) -> LayerFound {
    let mut layers: Vec<(&'static str, &str)> = vec![("mod", &view.mod_root)];
    layers.extend(view.dependency_roots.iter().map(|r| ("dependency", r.as_str())));
    if let Some(game) = &view.game_root {
        layers.push(("game", game));
    }
    for (layer, root) in layers {
        let candidate = resolve(root, relative_path);
        if !below(root, &candidate) {
            continue;
        }
        let path = Path::new(&candidate);
        if fs::metadata(path).map(|m| m.is_file()).unwrap_or(false) {
            return LayerFound { layer, root: Some(root.to_string()), modified: mtime_ms(path) };
        }
    }
    LayerFound { layer: "unknown", root: None, modified: None }
}

/// A source file a message names, relative to its source root, and its line.
#[derive(Debug, Clone)]
pub struct Located {
    pub relative_path: String,
    pub line: Option<u64>,
}

/// The last source file a message names, relative to its source root, and its line.
pub fn locate_log_source(message: &str, roots: &[String]) -> Option<Located> {
    let mut files: Vec<String> = quoted_file_pattern().captures_iter(message).map(|c| c[1].to_string()).collect();
    files.extend(bare_path_pattern().captures_iter(message).map(|c| js_trim(&c[1]).to_string()));
    let raw = files.last()?.clone();
    let mut normalized = slashes(&raw);
    if let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_string();
    }
    for root in roots {
        let root_slashes = slashes(root);
        let prefix = format!("{}/", root_slashes.strip_suffix('/').unwrap_or(&root_slashes));
        let lowered = normalized.to_lowercase();
        if lowered.starts_with(&prefix.to_lowercase()) && lowered.len() == normalized.len() && normalized.is_char_boundary(prefix.len()) {
            normalized = normalized[prefix.len()..].to_string();
            break;
        }
    }
    // Paths under any mod folder are made relative to that mod.
    static MOD_MATCH: OnceLock<Regex> = OnceLock::new();
    let mod_match = MOD_MATCH.get_or_init(|| jsre::must(r"/mod/[^/]+/(.+)$", false));
    if is_absolute(&raw) {
        if let Some(caps) = mod_match.captures(&normalized) {
            normalized = caps[1].to_string();
        }
    }
    // A bare path can pick up the words before it ("... in events/a.txt"): start at its folder.
    if !is_absolute(&normalized) {
        static FOLDER: OnceLock<Regex> = OnceLock::new();
        let folder = FOLDER.get_or_init(|| jsre::must(&format!(r"(?:^|[\s/])((?:{CONTENT_FOLDERS})/)"), false));
        if let Some(caps) = folder.captures(&normalized) {
            let whole = caps.get(0).map_or(0, |m| m.start());
            if whole > 0 {
                let kept = caps.get(1).map_or("", |m| m.as_str());
                let start = caps.get(0).map_or(0, |m| m.end()) - kept.len();
                normalized = normalized[start..].to_string();
            }
        }
    }
    let lines: Vec<u64> = line_pattern().captures_iter(message).filter_map(|c| c[1].parse().ok()).collect();
    // `common/x.txt:12: message` gives the line right after the file name.
    let tail_start = message.rfind(&raw).unwrap_or(0);
    let file_line = file_line_pattern().captures(&message[tail_start..]).and_then(|c| c[1].parse::<u64>().ok());
    let line = lines.last().copied().or(file_line);
    Some(Located { relative_path: normalized, line })
}

fn key_of(module: &str, message: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(module.as_bytes());
    hasher.update([0u8]);
    hasher.update(message.as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryEntry {
    category: String,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relative_path: Option<String>,
}

/// An object kept in the order of its keys.
#[derive(Debug, Clone, Default)]
struct Ordered(Vec<(String, HistoryEntry)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut entries: Vec<(String, HistoryEntry)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, HistoryEntry>()? {
                    if let Some(slot) = entries.iter_mut().find(|(k, _)| *k == key) {
                        slot.1 = value;
                    } else {
                        entries.push((key, value));
                    }
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchRecord {
    modified_at: String,
    #[serde(default)]
    entries: Ordered,
}

#[derive(Debug, Default, Deserialize)]
struct LaunchHistory {
    #[serde(default)]
    previous: Option<LaunchRecord>,
    #[serde(default)]
    current: Option<LaunchRecord>,
}

fn record_json(record: &LaunchRecord) -> String {
    let mut entries = String::from("{");
    for (i, (key, entry)) in record.entries.0.iter().enumerate() {
        if i > 0 {
            entries.push(',');
        }
        entries.push_str(&serde_json::to_string(key).unwrap_or_default());
        entries.push(':');
        entries.push_str(&serde_json::to_string(entry).unwrap_or_default());
    }
    entries.push('}');
    format!("{{\"modifiedAt\":{},\"entries\":{entries}}}", serde_json::to_string(&record.modified_at).unwrap_or_default())
}

struct LogEntry {
    module: String,
    message: String,
    category: &'static str,
    relative_path: Option<String>,
}

/// Remember the entries of each log this server reads, keyed by the log's write time, so the next
/// launch's log can say which errors are new and which a fix removed.
fn compare_with_previous_launch(view: &View, modified_at: &str, entries: &[LogEntry]) -> (Option<LaunchRecord>, LaunchRecord) {
    let file = Path::new(&view.cache_root).join(HISTORY_FILE);
    let history: LaunchHistory = fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    let mut current = LaunchRecord { modified_at: modified_at.to_string(), entries: Ordered::default() };
    for entry in entries.iter().take(MAX_HISTORY_ENTRIES) {
        let key = key_of(&entry.module, &entry.message);
        let value =
            HistoryEntry { category: entry.category.to_string(), message: slice_units(&entry.message, 300), relative_path: entry.relative_path.clone() };
        if let Some(slot) = current.entries.0.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            current.entries.0.push((key, value));
        }
    }
    if history.current.as_ref().is_some_and(|c| c.modified_at == modified_at) {
        return (history.previous, current);
    }
    let previous = history.current;
    let mut text = String::from("{");
    if let Some(previous) = &previous {
        text.push_str(&format!("\"previous\":{},", record_json(previous)));
    }
    text.push_str(&format!("\"current\":{}}}", record_json(&current)));
    // The comparison is a convenience; an unwritable cache leaves the read itself intact.
    if fs::create_dir_all(&view.cache_root).is_ok() {
        let temporary = format!("{}.{}.tmp", file.display(), std::process::id());
        if fs::write(&temporary, text).is_ok() && fs::rename(&temporary, &file).is_err() {
            let _ = fs::remove_file(&temporary);
        }
    }
    (previous, current)
}

const MOD_SOURCE_EXTENSIONS: [&str; 7] = ["txt", "yml", "gui", "gfx", "lua", "asset", "csv"];

/// The mod's script, localisation and interface files changed after the log was written.
pub struct Stale {
    pub files: usize,
    pub newest_at: String,
    pub examples: Vec<String>,
}

pub fn mod_changed_after(mod_root: &str, log_modified: f64) -> Option<Stale> {
    let mut changed: Vec<(String, f64)> = Vec::new();
    let mut checked = 0usize;
    let root = slashes(mod_root);
    let root_prefix = format!("{}/", root.trim_end_matches('/'));
    let mut stack = vec![std::path::PathBuf::from(mod_root)];
    'walk: while let Some(folder) = stack.pop() {
        let Ok(read) = fs::read_dir(&folder) else { continue };
        let mut children: Vec<_> = read.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().to_string();
            if kind.is_dir() {
                if name != ".git" {
                    stack.push(entry.path());
                }
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let lower = name.to_lowercase();
            let Some(extension) = lower.rsplit_once('.').map(|(_, e)| e) else { continue };
            if !MOD_SOURCE_EXTENSIONS.contains(&extension) {
                continue;
            }
            checked += 1;
            if checked > MOD_CHANGE_FILE_LIMIT {
                break 'walk;
            }
            if let Some(modified) = mtime_ms(&entry.path()) {
                if modified > log_modified {
                    let full = slashes(&entry.path().to_string_lossy());
                    let relative = full.strip_prefix(&root_prefix).unwrap_or(&full).to_string();
                    changed.push((relative, modified));
                }
            }
        }
    }
    if changed.is_empty() {
        return None;
    }
    changed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    Some(Stale { files: changed.len(), newest_at: iso(changed[0].1), examples: changed.iter().take(5).map(|(file, _)| format!("mod:{file}")).collect() })
}

/// The user-data folder that holds `logs/`, in order of preference.
fn user_data_candidates(view: &View, configured: Option<&str>) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut push = |value: String| {
        if !candidates.contains(&value) {
            candidates.push(value);
        }
    };
    if let Some(configured) = configured {
        push(resolve(".", configured));
    }
    let mod_parent = dirname(&view.mod_root);
    if basename(&mod_parent).to_lowercase() == "mod" {
        push(dirname(&mod_parent));
    }
    let home = if cfg!(windows) { std::env::var("USERPROFILE").ok() } else { std::env::var("HOME").ok() }.unwrap_or_default();
    let home = slashes(&home);
    let user_folder = "Paradox Interactive/Hearts of Iron IV";
    if cfg!(windows) {
        if let Ok(one_drive) = std::env::var("OneDrive") {
            push(format!("{}/Documents/{user_folder}", slashes(&one_drive)));
        }
        push(format!("{home}/Documents/{user_folder}"));
    } else if cfg!(target_os = "macos") {
        push(format!("{home}/Documents/{user_folder}"));
    } else {
        push(format!("{home}/.local/share/{user_folder}"));
    }
    candidates
}

fn read_tail(file: &Path, size: u64) -> std::io::Result<(String, bool)> {
    let start = size.saturating_sub(MAX_LOG_BYTES);
    let mut handle = fs::File::open(file)?;
    handle.seek(SeekFrom::Start(start))?;
    let mut buffer = Vec::with_capacity((size - start) as usize);
    handle.take(size - start).read_to_end(&mut buffer)?;
    let mut text = String::from_utf8_lossy(&buffer).into_owned();
    // Drop the partial first line of a truncated read.
    if start > 0 {
        let skip = text.find('\n').map_or(0, |i| i + 1);
        text = text[skip..].to_string();
    }
    Ok((text, start > 0))
}

/// The mods of the launch that wrote the logs, read from `system.log` beside `error.log`.
fn launch_of(view: &View, logs: &Path) -> Option<Value> {
    let file = logs.join("system.log");
    let metadata = fs::metadata(&file).ok().filter(|m| m.is_file())?;
    let (text, _) = read_tail(&file, metadata.len()).ok()?;
    static ACTIVE: OnceLock<Regex> = OnceLock::new();
    let active = ACTIVE.get_or_init(|| jsre::must(r"\]:\s*Active Mod:\s*(.+?)\s*$", false));
    let mut mods: Vec<String> = Vec::new();
    for line in text.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        if let Some(caps) = active.captures(line) {
            mods.push(slice_units(&caps[1], 256));
        }
    }
    mods.truncate(64);
    let name = descriptor_name(&view.mod_root).map(|n| js_trim(&n).to_lowercase());
    let mut launch = json!({ "activeMods": mods });
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        launch["modLoaded"] = json!(mods.iter().any(|m| js_trim(m).to_lowercase() == name));
    }
    Some(launch)
}

/// `readModDescriptor(root)?.name`.
pub fn descriptor_name(mod_root: &str) -> Option<String> {
    let file = Path::new(mod_root).join("descriptor.mod");
    let metadata = fs::symlink_metadata(&file).ok()?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let bytes = fs::read(&file).ok()?;
    let source = crate::ast::SourceText::from_bytes(&bytes);
    let document = source.parse();
    let mut name = None;
    for entry in document.root.assignments() {
        if entry.key.value.to_lowercase() == "name" {
            if let reader::Value::Scalar(value) = &entry.value {
                name = Some(slice_units(&value.value, 256));
            }
        }
    }
    name
}

/// The arguments of `hoi4.error_log` after the schema's defaults.
#[derive(Debug, Clone)]
pub struct ErrorLogArgs {
    pub scope: String,
    pub category: Option<String>,
    pub query: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

impl ErrorLogArgs {
    pub fn from_value(arguments: &Value) -> Self {
        ErrorLogArgs {
            scope: arguments.get("scope").and_then(Value::as_str).unwrap_or("all").to_string(),
            category: arguments.get("category").and_then(Value::as_str).map(str::to_string),
            query: arguments.get("query").and_then(Value::as_str).map(str::to_string),
            limit: arguments.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize,
            offset: arguments.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize,
        }
    }
}

struct Group {
    entry: Value,
    order: usize,
    category: &'static str,
    module: String,
    message: String,
    count: u64,
    layer: Option<&'static str>,
    relative_path: Option<String>,
    changed_since_log: bool,
    located: bool,
}

/// The log's data object (`readErrorLog`).
pub fn read_error_log(view: &View, input: &ErrorLogArgs, configured_user_root: Option<&str>) -> ToolResult<Value> {
    let mut found: Option<(std::path::PathBuf, u64, f64)> = None;
    for root in user_data_candidates(view, configured_user_root) {
        let file = Path::new(&root).join("logs").join("error.log");
        if let Ok(metadata) = fs::metadata(&file) {
            if metadata.is_file() {
                found = Some((file.clone(), metadata.len(), mtime_ms(&file).unwrap_or(0.0)));
                break;
            }
        }
    }
    let Some((file, size, modified)) = found else {
        return Err(ToolError::new(
            "ERROR_LOG_NOT_FOUND",
            "No logs/error.log was found in the game user-data folder; launch the game once, or set gameUserRoot in the server configuration",
        ));
    };
    let (text, truncated) = read_tail(&file, size).map_err(|e| ToolError::new("ERROR_LOG_UNREADABLE", e.to_string()))?;
    let mut roots = vec![view.mod_root.clone()];
    roots.extend(view.dependency_roots.iter().cloned());
    if let Some(game) = &view.game_root {
        roots.push(game.clone());
    }
    roots.retain(|r| !r.is_empty());
    // Join continuation lines to the entry they belong to.
    struct Raw {
        time: Option<String>,
        module: String,
        message: String,
        log_line: usize,
    }
    let mut raw: Vec<Raw> = Vec::new();
    for (index, line) in split_lines(&text).into_iter().enumerate() {
        if let Some(header) = header_pattern().captures(line) {
            raw.push(Raw { time: Some(header[1].to_string()), module: header[2].to_string(), message: header[3].to_string(), log_line: index + 1 });
        } else if !js_trim(line).is_empty() && !raw.is_empty() {
            if let Some(last) = raw.last_mut() {
                last.message.push(' ');
                last.message.push_str(js_trim(line));
            }
        } else if !js_trim(line).is_empty() {
            raw.push(Raw { time: None, module: String::new(), message: js_trim(line).to_string(), log_line: index + 1 });
        }
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut index_of: HashMap<(String, String), usize> = HashMap::new();
    for (order, item) in raw.iter().enumerate() {
        let message = slice_units(&item.message, MAX_MESSAGE_CHARACTERS);
        let key = (item.module.clone(), message.clone());
        if let Some(&existing) = index_of.get(&key) {
            groups[existing].count += 1;
            continue;
        }
        let located = locate_log_source(&message, &roots);
        let mut source = None;
        let mut layer = None;
        let mut relative = None;
        let mut changed = false;
        if let Some(located) = &located {
            let found_layer = source_layer_of(view, &located.relative_path);
            changed = found_layer.modified.is_some_and(|m| m > modified);
            let mut object = json!({ "relativePath": slice_units(&located.relative_path, 1024) });
            if let Some(line) = located.line {
                object["line"] = json!(line);
            }
            object["layer"] = json!(found_layer.layer);
            object["changedSinceLog"] = json!(changed);
            layer = Some(found_layer.layer);
            relative = Some(slice_units(&located.relative_path, 1024));
            source = Some(object);
        }
        let category = classify_log_message(&item.module, &message);
        let mut entry = json!({
            "category": category,
            "module": slice_units(&item.module, 128),
            "message": message,
            "count": 1,
            "firstLogLine": item.log_line,
        });
        if let Some(time) = &item.time {
            entry["time"] = json!(time);
        }
        if let Some(source) = &source {
            entry["source"] = source.clone();
        }
        index_of.insert(key, groups.len());
        groups.push(Group {
            entry,
            order,
            category,
            module: item.module.clone(),
            message,
            count: 1,
            layer,
            relative_path: relative,
            changed_since_log: changed,
            located: source.is_some(),
        });
    }
    let rank = |layer: Option<&str>| match layer.unwrap_or("unknown") {
        "mod" => 0,
        "dependency" => 1,
        "unknown" => 2,
        _ => 3,
    };
    let mut all: Vec<&Group> = groups.iter().collect();
    all.sort_by(|a, b| rank(a.layer).cmp(&rank(b.layer)).then(a.order.cmp(&b.order)));
    let query = input.query.as_ref().map(|q| q.to_lowercase());
    let selected: Vec<&Group> = all
        .iter()
        .copied()
        .filter(|entry| {
            (input.scope == "all" || (input.scope == "mod" && entry.layer == Some("mod")) || (input.scope == "unlocated" && !entry.located))
                && input.category.as_deref().is_none_or(|c| c == entry.category)
                && query
                    .as_ref()
                    .is_none_or(|q| entry.message.to_lowercase().contains(q) || entry.relative_path.as_ref().is_some_and(|p| p.to_lowercase().contains(q)))
        })
        .collect();
    let modified_at = iso(modified);
    let history_entries: Vec<LogEntry> = all
        .iter()
        .map(|g| LogEntry { module: g.module.clone(), message: g.message.clone(), category: g.category, relative_path: g.relative_path.clone() })
        .collect();
    let (previous, current) = compare_with_previous_launch(view, &modified_at, &history_entries);
    let previous_keys: Option<Vec<&str>> = previous.as_ref().map(|p| p.entries.0.iter().map(|(k, _)| k.as_str()).collect());
    let previous_set: Option<HashSet<&str>> = previous_keys.as_ref().map(|k| k.iter().copied().collect());
    let current_keys: Vec<&str> = current.entries.0.iter().map(|(k, _)| k.as_str()).collect();
    let current_set: HashSet<&str> = current_keys.iter().copied().collect();

    struct PatternTotals {
        category: &'static str,
        distinct: u64,
        entries: u64,
        example: String,
    }
    let mut pattern_order: Vec<String> = Vec::new();
    let mut patterns: HashMap<String, PatternTotals> = HashMap::new();
    for entry in &selected {
        let pattern = error_log_pattern(&entry.message);
        let totals = patterns.entry(pattern.clone()).or_insert_with(|| {
            pattern_order.push(pattern.clone());
            PatternTotals { category: entry.category, distinct: 0, entries: 0, example: entry.message.clone() }
        });
        totals.distinct += 1;
        totals.entries += entry.count;
    }
    let mut category_order: Vec<&'static str> = Vec::new();
    let mut category_totals: HashMap<&'static str, (u64, u64)> = HashMap::new();
    for entry in &selected {
        let totals = category_totals.entry(entry.category).or_insert_with(|| {
            category_order.push(entry.category);
            (0, 0)
        });
        totals.0 += entry.count;
        totals.1 += 1;
    }
    let page: Vec<&Group> = selected.iter().copied().skip(input.offset).take(input.limit).collect();
    let launch = launch_of(view, file.parent().unwrap_or(Path::new(".")));

    let mut categories: Vec<Value> = category_order
        .iter()
        .map(|category| {
            let (entries, distinct) = category_totals[category];
            json!({ "category": category, "entries": entries, "distinct": distinct, "hint": category_hint(category) })
        })
        .collect();
    categories.sort_by(|a, b| b["entries"].as_u64().cmp(&a["entries"].as_u64()));
    let mut pattern_rows: Vec<(&String, &PatternTotals)> = pattern_order.iter().map(|p| (p, &patterns[p])).filter(|(_, t)| t.distinct > 1).collect();
    pattern_rows.sort_by(|a, b| b.1.distinct.cmp(&a.1.distinct).then(b.1.entries.cmp(&a.1.entries)));
    let pattern_values: Vec<Value> = pattern_rows
        .into_iter()
        .take(8)
        .map(|(pattern, totals)| json!({ "pattern": pattern, "category": totals.category, "distinct": totals.distinct, "entries": totals.entries, "example": totals.example }))
        .collect();
    let entries: Vec<Value> = page
        .iter()
        .map(|group| {
            let mut entry = group.entry.clone();
            entry["count"] = json!(group.count);
            if let Some(rule) = known_mistake_for_log_message(&group.message) {
                entry["knownMistake"] = json!({ "id": rule.id, "fix": rule.fix });
            }
            if let Some(previous) = &previous_set {
                entry["new"] = json!(!previous.contains(key_of(&group.module, &group.message).as_str()));
            }
            entry
        })
        .collect();

    let mut data = json!({
        "log": {
            "path": "user:logs/error.log",
            "modifiedAt": modified_at,
            "bytes": size,
            "truncated": truncated,
            "entries": raw.len(),
        },
        "scope": input.scope,
        "totalEntries": selected.iter().map(|e| e.count).sum::<u64>(),
        "distinctEntries": selected.len(),
        "modEntries": all.iter().filter(|e| e.layer == Some("mod")).count(),
        "changedSinceLog": all.iter().filter(|e| e.changed_since_log).count(),
        "categories": categories,
        "patterns": pattern_values,
        "entries": entries,
        "offset": input.offset,
    });
    if let Some(launch) = launch {
        data["launch"] = launch;
    }
    if let (Some(previous), Some(previous_keys), Some(previous_set)) = (&previous, &previous_keys, &previous_set) {
        let resolved: Vec<&(String, HistoryEntry)> = previous.entries.0.iter().filter(|(k, _)| !current_set.contains(k.as_str())).collect();
        data["sinceLastLaunch"] = json!({
            "previousLogAt": previous.modified_at,
            "newEntries": current_keys.iter().filter(|k| !previous_set.contains(**k)).count(),
            "persistingEntries": current_keys.iter().filter(|k| previous_set.contains(**k)).count(),
            "resolvedEntries": previous_keys.iter().filter(|k| !current_set.contains(**k)).count(),
            "resolvedExamples": resolved.iter().take(5).map(|(_, e)| serde_json::to_value(e).unwrap_or(Value::Null)).collect::<Vec<_>>(),
        });
    }
    if input.offset + page.len() < selected.len() {
        data["nextOffset"] = json!(input.offset + page.len());
    }
    Ok(data)
}

/// `text.split(/\r?\n/u)`.
fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()
}

/// The whole `hoi4.error_log` answer: the data plus the validation the service adds.
pub fn error_log_tool(view: &View, arguments: &Value, configured_user_root: Option<&str>) -> ToolResult<Value> {
    let input = ErrorLogArgs::from_value(arguments);
    let data = read_error_log(view, &input, configured_user_root)?;
    let mut result = service_result(&view.id, data.clone());
    result["code"] = json!("ERROR_LOG_READ");
    let log_modified = data["log"]["modifiedAt"].as_str().and_then(parse_iso).unwrap_or(0.0);
    let mod_entries = data["modEntries"].as_u64().unwrap_or(0);
    // A log from a launch without the mod says nothing about the mod.
    let other_launch = data["launch"]["modLoaded"] == json!(false);
    // A log older than the mod's files describes an older mod.
    let stale = mod_changed_after(&view.mod_root, log_modified);
    let mut checks: Vec<Value> = Vec::new();
    if other_launch {
        let active: Vec<&str> = data["launch"]["activeMods"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let ran_with = if active.is_empty() { "no mods".to_string() } else { active.join(", ") };
        checks.push(json!({
            "id": "error-log-launch",
            "passed": false,
            "message": format!("The last game launch did not load this mod (it ran with {ran_with}), so its log does not show this mod's errors"),
        }));
    }
    if let Some(stale) = &stale {
        checks.push(json!({
            "id": "error-log-age",
            "passed": false,
            "message": format!(
                "The log was written at {}, before {} of the mod's files changed (the newest at {}, {}), so it does not show errors in the current source; relaunch the game to check them",
                data["log"]["modifiedAt"].as_str().unwrap_or(""), stale.files, stale.newest_at, stale.examples.first().map_or("", String::as_str)
            ),
        }));
    }
    checks.push(json!({
        "id": "error-log-mod-entries",
        "passed": mod_entries == 0,
        "message": if mod_entries == 0 { "The last game launch logged no errors located in this mod".to_string() } else { format!("The last game launch logged {mod_entries} distinct errors located in this mod") },
    }));
    result["validation"] = json!({ "passed": mod_entries == 0 && !other_launch && stale.is_none(), "checks": checks });
    Ok(result)
}
