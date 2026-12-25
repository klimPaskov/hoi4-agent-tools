//! The server configuration and the workspaces it registers: configured workspaces, mods
//! discovered under the mod roots, the working-folder mod, and the checks that keep their roots
//! canonical, inside their configured roots and apart from each other.
//!
//! Ported from `src/hoi4_agent_tools/core/workspace.ts` (`WorkspaceResolver`, `canonicalPath`,
//! `isWithin`, the identity hashes, DLC discovery, descriptor `replace_path`),
//! `src/hoi4_agent_tools/core/configuration.ts` (`loadConfiguration`, the defaults of
//! `serverConfigurationSchema` and `workspaceRegistrationSchema`), `src/hoi4_agent_tools/runtime.ts`
//! (`configurationPath`, `automaticConfiguration`, `withWorkingFolderMod`) and the key creation of
//! `ServerState.create` in `src/hoi4_agent_tools/core/server-state.ts`, commit b55a8aad. Paths are
//! resolved with the engine's `paths.resolve`, as the TypeScript resolver did (ADR 0089).

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use hoi4_core::canonical::{compare_code_units, hash_canonical, sha256_hex};
use hoi4_core::tool::{DlcLayer, ToolWorkspace};
use serde_json::{Map, Value, json};

use crate::config::HttpConfig;
use crate::service::Surface;
use crate::shaping::ToolError;
use crate::zod::Issue;

pub const CURRENT_WORKSPACE_ID: &str = "current";
pub const WORKSPACE_MAX_REGISTRATIONS: usize = 1_000;
const MAX_DLC_LAYERS: usize = 256;
const MAX_DESCRIPTOR_BYTES: u64 = 64 * 1024;
const WORKSPACE_CONTEXT_FIX: &str =
    "Pass workspaceId with a mod folder name from modFolders, start the client in the mod folder, or set defaultWorkspace in the server configuration";
const WORKSPACE_CANDIDATE_LIMIT: usize = 32;
const JOURNAL_KEY_FILE: &str = "journal-hmac.key";
const JOURNAL_KEY_BYTES: usize = 32;

fn error(code: &str, message: impl Into<String>) -> ToolError {
    ToolError::new(code, message)
}

fn error_with(code: &str, message: impl Into<String>, details: Value) -> ToolError {
    ToolError::with_details(code, message, details.as_object().cloned().unwrap_or_default())
}

// ---------------------------------------------------------------------------------------------
// Paths

/// A path as Node's `path.normalize(realpath(...))` writes it: no `\\?\` prefix on Windows.
fn display_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// `path.resolve`: absolute and lexically normalized.
pub fn absolute(input: &Path) -> PathBuf {
    let joined = if input.is_absolute() { input.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(input) };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `canonicalPath`: the real path of `input`, or of its nearest existing ancestor followed by the
/// missing segments.
pub fn canonical_path(input: &Path) -> Result<PathBuf, ToolError> {
    let absolute = absolute(input);
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = absolute.clone();
    loop {
        if fs::symlink_metadata(&cursor).is_ok() {
            let real = fs::canonicalize(&cursor).map_err(|_| error("PATH_NOT_FOUND", "Path cannot be resolved"))?;
            let mut out = display_path(&real);
            for segment in suffix.iter().rev() {
                out.push(segment);
            }
            return Ok(out);
        }
        let Some(parent) = cursor.parent().map(Path::to_path_buf) else {
            return Err(error("PATH_NO_EXISTING_ANCESTOR", format!("Path has no existing ancestor: {}", input.display())));
        };
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_owned());
        }
        if parent == cursor {
            return Err(error("PATH_NO_EXISTING_ANCESTOR", format!("Path has no existing ancestor: {}", input.display())));
        }
        cursor = parent;
    }
}

fn comparable(path: &Path) -> Vec<String> {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .map(|component| {
            let text = component.as_os_str().to_string_lossy().into_owned();
            if cfg!(windows) { text.to_lowercase() } else { text }
        })
        .collect()
}

/// `isWithin`: `candidate` is `root` or below it.
pub fn is_within(root: &Path, candidate: &Path) -> bool {
    let root = comparable(root);
    let candidate = comparable(candidate);
    candidate.len() >= root.len() && candidate[..root.len()] == root[..]
}

fn overlap(left: &Path, right: &Path) -> bool {
    is_within(left, right) || is_within(right, left)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn identity_path(path: &Path) -> String {
    let text = path_text(path);
    if cfg!(windows) { text.to_lowercase() } else { text }
}

fn base_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Latin letters with a diacritic to their base letter, as NFKD followed by dropping the mark.
fn fold_latin(character: char) -> Option<&'static str> {
    Some(match character {
        'À'..='Å' | 'à'..='å' | 'Ā' | 'ā' | 'Ă' | 'ă' | 'Ą' | 'ą' => "a",
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Ĉ' | 'ĉ' | 'Ċ' | 'ċ' | 'Č' | 'č' => "c",
        'Ď' | 'ď' => "d",
        'È'..='Ë' | 'è'..='ë' | 'Ē' | 'ē' | 'Ĕ' | 'ĕ' | 'Ė' | 'ė' | 'Ę' | 'ę' | 'Ě' | 'ě' => "e",
        'Ĝ' | 'ĝ' | 'Ğ' | 'ğ' | 'Ġ' | 'ġ' | 'Ģ' | 'ģ' => "g",
        'Ĥ' | 'ĥ' => "h",
        'Ì'..='Ï' | 'ì'..='ï' | 'Ĩ' | 'ĩ' | 'Ī' | 'ī' | 'Ĭ' | 'ĭ' | 'Į' | 'į' | 'İ' => "i",
        'Ĵ' | 'ĵ' => "j",
        'Ķ' | 'ķ' => "k",
        'Ĺ' | 'ĺ' | 'Ļ' | 'ļ' | 'Ľ' | 'ľ' => "l",
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ņ' | 'ņ' | 'Ň' | 'ň' => "n",
        'Ò'..='Ö' | 'ò'..='ö' | 'Ō' | 'ō' | 'Ŏ' | 'ŏ' | 'Ő' | 'ő' => "o",
        'Ŕ' | 'ŕ' | 'Ŗ' | 'ŗ' | 'Ř' | 'ř' => "r",
        'Ś' | 'ś' | 'Ŝ' | 'ŝ' | 'Ş' | 'ş' | 'Š' | 'š' => "s",
        'Ţ' | 'ţ' | 'Ť' | 'ť' => "t",
        'Ù'..='Ü' | 'ù'..='ü' | 'Ũ' | 'ũ' | 'Ū' | 'ū' | 'Ŭ' | 'ŭ' | 'Ů' | 'ů' | 'Ű' | 'ű' | 'Ų' | 'ų' => "u",
        'Ŵ' | 'ŵ' => "w",
        'Ý' | 'ý' | 'ÿ' | 'Ŷ' | 'ŷ' | 'Ÿ' => "y",
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => "z",
        _ => return None,
    })
}

/// `value.normalize('NFKD').toLowerCase().replace(/[^a-z0-9]+/gu, '_').replace(/^_+|_+$/gu, '').slice(0, limit)`.
pub fn slug(value: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut gap = false;
    for character in value.chars() {
        let folded: String = match fold_latin(character) {
            Some(base) => base.to_owned(),
            None => character.to_lowercase().collect(),
        };
        for lower in folded.chars() {
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
                if gap && !out.is_empty() {
                    out.push('_');
                }
                gap = false;
                out.push(lower);
            } else {
                gap = true;
            }
        }
    }
    out.chars().take(limit).collect::<String>().trim_end_matches('_').to_owned().chars().take(limit).collect()
}

fn discovered_workspace_id(root: &Path) -> String {
    let slug = slug(&base_name(root), 40);
    let hash = sha256_hex(identity_path(root).as_bytes());
    format!("mod_{}_{}", if slug.is_empty() { "workspace" } else { &slug }, &hash[..12])
}

fn automatic_workspace_id(root: &Path) -> String {
    let slug = slug(&base_name(root), 48);
    format!("auto_{}", if slug.is_empty() { "mod" } else { &slug })
}

fn workspace_aliases(workspace: &ResolvedWorkspace) -> BTreeSet<String> {
    let folder = slug(&base_name(&workspace.mod_root), 48);
    let name = slug(&workspace.name, 48);
    [folder.clone(), name.clone(), format!("auto_{folder}"), format!("auto_{name}"), format!("mod_{folder}"), format!("mod_{name}")].into_iter().collect()
}

fn requested_alias(value: &str) -> &str {
    if let Some(rest) = value.strip_prefix("mod_")
        && rest.len() > 13
    {
        let (head, tail) = rest.split_at(rest.len() - 13);
        if tail.starts_with('_') && tail[1..].bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9')) && !head.is_empty() {
            return head;
        }
    }
    value
}

// ---------------------------------------------------------------------------------------------
// Configuration

#[derive(Debug, Clone)]
pub struct Dependency {
    pub root: String,
    pub replace_paths: Vec<String>,
}

/// One workspace registration with the schema's defaults applied.
#[derive(Debug, Clone)]
pub struct Registration {
    pub id: String,
    pub name: String,
    pub root: String,
    pub kind: String,
    pub game_root: Option<String>,
    pub include_game_dlc: bool,
    pub dependency_roots: Vec<String>,
    pub dependencies: Vec<Dependency>,
    pub replace_paths: Vec<String>,
    pub roots: Value,
    pub artifact_root: Option<String>,
    pub cache_root: Option<String>,
    pub fixture_root: Option<String>,
    pub wiki_root: Option<String>,
    pub script_docs_root: Option<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn default_relative_roots() -> Value {
    json!({
        "localisation": ["localisation", "localisation_synced"],
        "interface": ["interface"],
        "gfx": ["gfx"],
        "map": ["map"],
        "focus": ["common/national_focus"],
        "scriptedGui": ["common/scripted_guis"],
        "states": ["history/states"],
    })
}

impl Registration {
    pub fn new(id: &str, name: &str, root: &str) -> Self {
        Self::from_value(&json!({ "id": id, "name": name, "root": root }))
    }

    fn from_value(value: &Value) -> Self {
        let mut roots = default_relative_roots();
        if let Some(given) = value.get("roots").and_then(Value::as_object) {
            for (key, member) in given {
                roots[key] = member.clone();
            }
        }
        Self {
            id: text(value, "id").unwrap_or_default(),
            name: text(value, "name").unwrap_or_default(),
            root: text(value, "root").unwrap_or_default(),
            kind: text(value, "kind").unwrap_or_else(|| "mod".to_owned()),
            game_root: text(value, "gameRoot"),
            include_game_dlc: value.get("includeGameDlc").and_then(Value::as_bool).unwrap_or(true),
            dependency_roots: strings(value.get("dependencyRoots")),
            dependencies: value
                .get("dependencies")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| Dependency { root: text(item, "root").unwrap_or_default(), replace_paths: strings(item.get("replacePaths")) })
                        .collect()
                })
                .unwrap_or_default(),
            replace_paths: strings(value.get("replacePaths")),
            roots,
            artifact_root: text(value, "artifactRoot"),
            cache_root: text(value, "cacheRoot"),
            fixture_root: text(value, "fixtureRoot"),
            wiki_root: text(value, "wikiRoot"),
            script_docs_root: text(value, "scriptDocsRoot"),
        }
    }

    /// The registration as the TypeScript type holds it, for tool operations.
    pub fn to_value(&self) -> Value {
        let mut out = json!({
            "id": self.id,
            "name": self.name,
            "root": self.root,
            "kind": self.kind,
            "includeGameDlc": self.include_game_dlc,
            "dependencyRoots": self.dependency_roots,
            "dependencies": self.dependencies.iter().map(|dependency| json!({ "root": dependency.root, "replacePaths": dependency.replace_paths })).collect::<Vec<_>>(),
            "replacePaths": self.replace_paths,
            "roots": self.roots,
        });
        for (key, value) in [
            ("gameRoot", &self.game_root),
            ("artifactRoot", &self.artifact_root),
            ("cacheRoot", &self.cache_root),
            ("fixtureRoot", &self.fixture_root),
            ("wikiRoot", &self.wiki_root),
            ("scriptDocsRoot", &self.script_docs_root),
        ] {
            if let Some(value) = value {
                out[key] = json!(value);
            }
        }
        out
    }
}

/// The server configuration with the schema's defaults applied.
#[derive(Debug, Clone)]
pub struct Configuration {
    /// The file as read, with defaults, for the fields tool operations read (`scanMaxFiles` and
    /// the rest).
    pub raw: Value,
    pub server_state_root: Option<String>,
    pub mod_roots: Vec<String>,
    pub game_root: Option<String>,
    pub game_user_root: Option<String>,
    pub docs_root: Option<String>,
    pub workspace_storage_root: Option<String>,
    pub storage_roots: Vec<String>,
    pub workspaces: Vec<Registration>,
    pub default_workspace: Option<String>,
    pub profiles: Option<Vec<String>>,
    pub http: HttpConfig,
}

impl Configuration {
    /// A configuration with no workspace: version 1 and the defaults.
    pub fn empty() -> Self {
        Self::from_value(&json!({ "version": 1 })).expect("the empty configuration is valid")
    }

    pub fn from_value(value: &Value) -> Result<Self, ToolError> {
        let invalid = |issues: Value| error_with("CONFIG_INVALID", "Configuration failed schema validation", json!({ "issues": issues }));
        // The schema gives every default, as `serverConfigurationSchema.parse` does.
        let raw = Surface::embedded()
            .validator
            .safe_parse("schema:configuration", value)
            .map_err(|issues| invalid(issues.iter().map(Issue::to_value).collect::<Vec<_>>().into()))?;
        let http = HttpConfig::from_json(&raw["http"]).map_err(|failure| invalid(json!([{ "message": failure.message }])))?;
        let workspaces: Vec<Registration> =
            raw.get("workspaces").and_then(Value::as_array).map(|items| items.iter().map(Registration::from_value).collect()).unwrap_or_default();
        Ok(Self {
            server_state_root: text(&raw, "serverStateRoot"),
            mod_roots: strings(raw.get("modRoots")),
            game_root: text(&raw, "gameRoot"),
            game_user_root: text(&raw, "gameUserRoot"),
            docs_root: text(&raw, "docsRoot"),
            workspace_storage_root: text(&raw, "workspaceStorageRoot"),
            storage_roots: strings(raw.get("storageRoots")),
            workspaces,
            default_workspace: text(&raw, "defaultWorkspace"),
            profiles: raw.get("profiles").map(|profiles| strings(Some(profiles))),
            http,
            raw,
        })
    }

    /// `loadConfiguration`.
    pub fn load(file: &Path) -> Result<Self, ToolError> {
        let absolute = absolute(file);
        let read_failed =
            |cause: String| error_with("CONFIG_READ_FAILED", format!("Unable to read configuration: {}", absolute.display()), json!({ "cause": cause }));
        let bytes = fs::read(&absolute).map_err(|failure| read_failed(failure.to_string()))?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|failure| read_failed(failure.to_string()))?;
        let configuration = Self::from_value(&value)?;
        let mut ids = BTreeSet::new();
        for workspace in &configuration.workspaces {
            if !ids.insert(workspace.id.clone()) {
                return Err(error("CONFIG_DUPLICATE_WORKSPACE", format!("Duplicate workspace ID: {}", workspace.id)));
            }
        }
        configuration.http.check_grants(&ids).map_err(|failure| error(failure.code, failure.message))?;
        Ok(configuration)
    }

    /// The JSON form a tool operation reads, with the fields this server resolved.
    pub fn to_value(&self) -> Value {
        let mut out = self.raw.clone();
        out["workspaces"] = Value::Array(self.workspaces.iter().map(Registration::to_value).collect());
        for (key, value) in [("docsRoot", &self.docs_root), ("serverStateRoot", &self.server_state_root), ("gameRoot", &self.game_root)] {
            if let Some(value) = value {
                out[key] = json!(value);
            }
        }
        if let Some(profiles) = &self.profiles {
            out["profiles"] = json!(profiles);
        }
        out
    }
}

/// An environment lookup, so tests do not read the process environment.
pub type Environment<'a> = &'a dyn Fn(&str) -> Option<String>;

fn home(environment: Environment<'_>) -> PathBuf {
    environment(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

/// `defaultConfigurationPath`.
pub fn default_configuration_path(environment: Environment<'_>) -> PathBuf {
    let root = environment("APPDATA").or_else(|| environment("XDG_CONFIG_HOME")).map(PathBuf::from).unwrap_or_else(|| home(environment).join(".config"));
    root.join("hoi4-agent-tools").join("config.json")
}

/// `configurationPath`: `--config`, then `HOI4_AGENT_CONFIG`, then the default.
pub fn configuration_path(arguments: &[String], environment: Environment<'_>) -> Result<PathBuf, ToolError> {
    if let Some(index) = arguments.iter().position(|argument| argument == "--config") {
        return match arguments.get(index + 1) {
            Some(value) if !value.starts_with("--") => Ok(absolute(Path::new(value))),
            _ => Err(error("CONFIG_ARGUMENT_MISSING", "--config requires a file path")),
        };
    }
    if let Some(value) = environment("HOI4_AGENT_CONFIG") {
        return Ok(absolute(Path::new(&value)));
    }
    Ok(default_configuration_path(environment))
}

/// `defaultDocsRoot`.
pub fn default_docs_root(environment: Environment<'_>) -> PathBuf {
    data_root(environment).join("hoi4-agent-tools").join("docs")
}

fn data_root(environment: Environment<'_>) -> PathBuf {
    environment("XDG_DATA_HOME").or_else(|| environment("LOCALAPPDATA")).map(PathBuf::from).unwrap_or_else(|| home(environment).join(".local").join("share"))
}

fn automatic_storage_roots(environment: Environment<'_>) -> (PathBuf, PathBuf) {
    let state = environment("XDG_STATE_HOME")
        .or_else(|| environment("LOCALAPPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|| home(environment).join(".local").join("state"));
    (state.join("hoi4-agent-tools").join("state"), data_root(environment).join("hoi4-agent-tools").join("workspaces"))
}

fn is_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn is_directory(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn is_real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
}

const MOD_CONTENT: [(&str, &[&str]); 10] = [
    ("events", &[".txt"]),
    ("gfx", &[".dds", ".gfx", ".png", ".tga"]),
    ("history", &[".txt"]),
    ("interface", &[".gfx", ".gui", ".txt"]),
    ("localisation", &[".yml", ".yaml"]),
    ("localisation_synced", &[".yml", ".yaml"]),
    ("map", &[".bmp", ".csv", ".map", ".txt"]),
    ("music", &[".asset", ".ogg", ".txt", ".wav"]),
    ("portraits", &[".dds", ".jpg", ".jpeg", ".png", ".tga"]),
    ("sound", &[".asset", ".ogg", ".txt", ".wav"]),
];

const MOD_COMMON_DIRECTORIES: [&str; 27] = [
    "abilities",
    "ai_focuses",
    "ai_strategy",
    "ai_strategy_plans",
    "bop",
    "buildings",
    "characters",
    "continuous_focus",
    "decisions",
    "doctrines",
    "ideas",
    "mtth",
    "national_focus",
    "on_actions",
    "operations",
    "raids",
    "resistance_compliance_modifiers",
    "script_constants",
    "scripted_effects",
    "scripted_guis",
    "scripted_triggers",
    "special_projects",
    "technology_sharing",
    "technologies",
    "technology_tags",
    "units",
    "unit_tags",
];

fn has_entries(directory: &Path, extensions: &[&str]) -> bool {
    fs::read_dir(directory).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file()) && {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                extensions.iter().any(|extension| name.ends_with(extension))
            }
        })
    })
}

fn is_likely_game_root(candidate: &Path) -> bool {
    ["hoi4.exe", "run_hoi4", "steam_appid.txt"].iter().any(|marker| is_file(&candidate.join(marker)))
}

fn is_likely_mod_root(candidate: &Path) -> bool {
    if is_file(&candidate.join("descriptor.mod")) {
        return true;
    }
    if is_likely_game_root(candidate) {
        return false;
    }
    if MOD_COMMON_DIRECTORIES.iter().any(|directory| is_real_directory(&candidate.join("common").join(directory))) {
        return true;
    }
    if is_file(&candidate.join("common").join("combat_tactics.txt")) {
        return true;
    }
    MOD_CONTENT.iter().any(|(directory, extensions)| is_real_directory(&candidate.join(directory)) && has_entries(&candidate.join(directory), extensions))
}

fn find_current_mod_root(start: &Path) -> Option<PathBuf> {
    let mut cursor = absolute(start);
    loop {
        if is_likely_game_root(&cursor) {
            return None;
        }
        if is_likely_mod_root(&cursor) {
            return Some(cursor);
        }
        let parent = cursor.parent()?.to_path_buf();
        if parent == cursor {
            return None;
        }
        cursor = parent;
    }
}

fn automatic_game_root(environment: Environment<'_>) -> Option<PathBuf> {
    let home = home(environment);
    let mut candidates: Vec<PathBuf> = environment("HOI4_GAME_ROOT").map(PathBuf::from).into_iter().collect();
    let program_files = environment("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".to_owned());
    let steam = |base: PathBuf| base.join("steamapps").join("common").join("Hearts of Iron IV");
    candidates.push(steam(PathBuf::from(program_files).join("Steam")));
    candidates.push(steam(home.join(".local").join("share").join("Steam")));
    candidates.push(steam(home.join(".steam").join("steam")));
    candidates.push(steam(home.join("Library").join("Application Support").join("Steam")));
    candidates.into_iter().find(|candidate| is_directory(candidate)).map(|candidate| absolute(&candidate))
}

/// `automaticConfiguration` with `allowNoMod`: the mod around `start`, if any.
pub fn automatic_configuration(start: &Path, environment: Environment<'_>) -> Configuration {
    let (state, storage) = automatic_storage_roots(environment);
    let mut value = json!({
        "version": 1,
        "serverStateRoot": path_text(&state),
        "workspaceStorageRoot": path_text(&storage),
        "workspaces": [],
    });
    if let Some(game) = automatic_game_root(environment) {
        value["gameRoot"] = json!(path_text(&game));
    }
    if let Some(root) = find_current_mod_root(start) {
        value["workspaces"] = json!([{ "id": automatic_workspace_id(&root), "name": base_name(&root), "root": path_text(&root) }]);
    }
    Configuration::from_value(&value).expect("the automatic configuration is valid")
}

/// `withWorkingFolderMod`: the working folder as one more workspace when it is a mod no
/// configured workspace or mod root serves. Notes go to `report`, never to stdout.
pub fn with_working_folder_mod(
    mut configuration: Configuration,
    start: &Path,
    environment: Environment<'_>,
    report: &mut dyn FnMut(&str, &str),
) -> Configuration {
    let folder = absolute(start);
    if !is_file(&folder.join("descriptor.mod")) || is_likely_game_root(&folder) || !is_likely_mod_root(&folder) {
        return configuration;
    }
    let Ok(canonical) = canonical_path(&folder) else {
        report(
            "working_folder_mod_not_added",
            "The working folder is a mod but could not be added as an extra workspace (registration limit reached, no server state root, or unreadable folder); only the configured workspaces are served.",
        );
        return configuration;
    };
    let lexical_or_canonical = |value: &str| canonical_path(Path::new(value)).unwrap_or_else(|_| absolute(Path::new(value)));
    for workspace in &configuration.workspaces {
        let root = lexical_or_canonical(&workspace.root);
        if is_within(&canonical, &root) && !is_within(&root, &canonical) {
            report(
                "working_folder_mod_skipped",
                "The working folder is a mod that contains a configured workspace, so it is not served as an extra workspace.",
            );
        }
        if is_within(&root, &canonical) || is_within(&canonical, &root) {
            return configuration;
        }
    }
    for mod_root in &configuration.mod_roots {
        let root = lexical_or_canonical(mod_root);
        if is_within(&canonical, &root) {
            report(
                "working_folder_mod_skipped",
                "The working folder is a mod that is, or contains, a configured mod root, so it is not served as an extra workspace. Point modRoots at its parent folder, or pass workspaceId.",
            );
            return configuration;
        }
        if !is_within(&root, &canonical) {
            continue;
        }
        let child = canonical
            .strip_prefix(&root)
            .ok()
            .and_then(|rest| rest.components().next())
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        if !child.starts_with('.') && is_real_directory(&root.join(&child)) {
            return configuration;
        }
    }
    if configuration.workspaces.len() >= WORKSPACE_MAX_REGISTRATIONS {
        report(
            "working_folder_mod_not_added",
            "The working folder is a mod but could not be added as an extra workspace (registration limit reached, no server state root, or unreadable folder); only the configured workspaces are served.",
        );
        return configuration;
    }
    let base = automatic_workspace_id(&canonical);
    let mut id = base.clone();
    let mut suffix = 2;
    while configuration.workspaces.iter().any(|workspace| workspace.id == id) {
        id = format!("{base}_{suffix}");
        suffix += 1;
    }
    if configuration.server_state_root.is_none() && configuration.workspaces.is_empty() && configuration.mod_roots.is_empty() {
        configuration.server_state_root = Some(path_text(&automatic_storage_roots(environment).0));
    }
    configuration.workspaces.push(Registration::new(&id, &base_name(&canonical), &path_text(&canonical)));
    configuration
}

// ---------------------------------------------------------------------------------------------
// Server state

/// `ServerState.create`: the private state root and its journal key, created when missing.
/// Answers the canonical root and the key in hex.
fn create_server_state(requested: &Path) -> Result<(PathBuf, String), ToolError> {
    if !requested.is_absolute() {
        return Err(error("SERVER_STATE_ROOT_INVALID", "Server state root must be absolute"));
    }
    let root = absolute(requested);
    create_private_directory(&root).map_err(|_| error("SERVER_STATE_ROOT_INVALID", "Server state root must be a real directory"))?;
    let metadata = fs::symlink_metadata(&root).map_err(|_| error("SERVER_STATE_ROOT_INVALID", "Server state root must be a real directory"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(error("SERVER_STATE_ROOT_INVALID", "Server state root must be a real directory"));
    }
    let canonical = canonical_path(&root)?;
    let key_path = canonical.join(JOURNAL_KEY_FILE);
    let key = match fs::symlink_metadata(&key_path) {
        Ok(metadata) if metadata.is_file() && metadata.len() == JOURNAL_KEY_BYTES as u64 => {
            fs::read(&key_path).map_err(|_| error("SERVER_STATE_KEY_INVALID", "Server journal authentication key is invalid"))?
        }
        Ok(_) => return Err(error("SERVER_STATE_KEY_INVALID", "Server journal authentication key is invalid")),
        Err(_) => {
            let mut key = vec![0_u8; JOURNAL_KEY_BYTES];
            getrandom::fill(&mut key)
                .map_err(|_| error("SERVER_STATE_KEY_CREATE_FAILED", "Server journal authentication key could not be created atomically"))?;
            match create_private_file(&key_path, &key) {
                Ok(()) => key,
                // Another server created it first: use that one.
                Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => {
                    fs::read(&key_path).map_err(|_| error("SERVER_STATE_KEY_INVALID", "Server journal authentication key is invalid"))?
                }
                Err(_) => return Err(error("SERVER_STATE_KEY_CREATE_FAILED", "Server journal authentication key could not be created atomically")),
            }
        }
    };
    if key.len() != JOURNAL_KEY_BYTES {
        return Err(error("SERVER_STATE_KEY_INVALID", "Server journal authentication key is invalid"));
    }
    let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    hoi4_txn::ServerState::open(&canonical, &hex).map_err(|refusal| error(&refusal.code, refusal.message))?;
    Ok((canonical, hex))
}

#[cfg(unix)]
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_directory(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)
}

fn create_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

// ---------------------------------------------------------------------------------------------
// Workspaces

#[derive(Debug, Clone)]
pub struct Root {
    pub kind: String,
    pub path: PathBuf,
    pub writable: bool,
    pub load_order: i64,
    pub replace_paths: Vec<String>,
    pub identity_replace_paths: Vec<String>,
    pub label: Option<String>,
}

impl Root {
    fn to_value(&self) -> Value {
        let mut out = json!({
            "kind": self.kind,
            "path": path_text(&self.path),
            "writable": self.writable,
            "loadOrder": self.load_order,
            "replacePaths": self.replace_paths,
            "identityReplacePaths": self.identity_replace_paths,
        });
        if let Some(label) = &self.label {
            out["label"] = json!(label);
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedWorkspace {
    pub id: String,
    pub name: String,
    pub registration: Registration,
    pub roots: Vec<Root>,
    pub mod_root: PathBuf,
    pub game_root: Option<PathBuf>,
    pub dependency_roots: Vec<PathBuf>,
    pub dlc_layers: Vec<DlcLayer>,
    pub artifact_root: PathBuf,
    pub cache_root: PathBuf,
    pub fixture_root: Option<PathBuf>,
    pub wiki_root: Option<PathBuf>,
    pub script_docs_root: Option<PathBuf>,
    pub write_enabled: bool,
    pub workspace_identity: String,
    pub owner_identity: String,
}

impl ResolvedWorkspace {
    /// The workspace a tool operation receives.
    pub fn to_tool_workspace(&self) -> ToolWorkspace {
        let mut extra = Map::new();
        extra.insert("registration".to_owned(), self.registration.to_value());
        extra.insert("roots".to_owned(), Value::Array(self.roots.iter().map(Root::to_value).collect()));
        for (key, value) in [("fixtureRoot", &self.fixture_root), ("wikiRoot", &self.wiki_root), ("scriptDocsRoot", &self.script_docs_root)] {
            if let Some(value) = value {
                extra.insert(key.to_owned(), json!(path_text(value)));
            }
        }
        ToolWorkspace {
            id: self.id.clone(),
            name: self.name.clone(),
            mod_root: path_text(&self.mod_root),
            game_root: self.game_root.as_deref().map(path_text),
            dependency_roots: self.dependency_roots.iter().map(|root| path_text(root)).collect(),
            dlc_layers: self.dlc_layers.clone(),
            artifact_root: path_text(&self.artifact_root),
            cache_root: path_text(&self.cache_root),
            write_enabled: self.write_enabled,
            workspace_identity: self.workspace_identity.clone(),
            owner_identity: self.owner_identity.clone(),
            extra,
        }
    }
}

/// `descriptorReplacePaths`.
pub fn descriptor_replace_paths(root: &Path) -> Vec<String> {
    let descriptor = root.join("descriptor.mod");
    let Ok(metadata) = fs::symlink_metadata(&descriptor) else { return Vec::new() };
    if !metadata.is_file() || metadata.len() > MAX_DESCRIPTOR_BYTES {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(&descriptor) else { return Vec::new() };
    let document = hoi4_syntax::Document::parse(bytes);
    let mut paths: Vec<String> = Vec::new();
    for entry in document.root.entries() {
        if document.key(entry).to_lowercase() != "replace_path" {
            continue;
        }
        let Some(token) = entry.value.as_scalar() else { continue };
        let value = document.text(token).replace('\\', "/");
        let normalized = value.trim_end_matches('/');
        let length = normalized.encode_utf16().count();
        if length == 0
            || length > 1024
            || normalized.starts_with('/')
            || normalized.contains(':')
            || normalized.contains(['*', '?', '[', ']', '{', '}', '!', '\0'])
            || normalized.split('/').any(|segment| matches!(segment, ".." | "." | ""))
        {
            continue;
        }
        if !paths.iter().any(|known| known == normalized) {
            paths.push(normalized.to_owned());
        }
    }
    paths
}

fn discover_dlc_layers(game_root: &Path) -> Result<Vec<DlcLayer>, ToolError> {
    let mut layers = Vec::new();
    for container in ["dlc", "integrated_dlc"] {
        let Ok(entries) = fs::read_dir(game_root.join(container)) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir())
                || name.is_empty()
                || name.len() > 128
                || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
            {
                continue;
            }
            let folder = game_root.join(container).join(&name);
            let Ok(names) = fs::read_dir(&folder) else { continue };
            let id = names.flatten().find_map(|file| {
                let lower = file.file_name().to_string_lossy().to_lowercase();
                let digits = lower.strip_prefix("dlc")?.strip_suffix(".dlc")?;
                (!digits.is_empty() && digits.len() <= 6 && digits.bytes().all(|byte| byte.is_ascii_digit())).then(|| digits.parse::<u32>().ok()).flatten()
            });
            let Some(id) = id else { continue };
            let canonical = canonical_path(&folder)?;
            if !is_within(game_root, &canonical) || comparable(&canonical) == comparable(game_root) {
                continue;
            }
            layers.push(DlcLayer { id, folder: name, path: path_text(&canonical) });
        }
    }
    if layers.len() > MAX_DLC_LAYERS {
        return Err(error("WORKSPACE_DLC_LIMIT", format!("The game root lists more than {MAX_DLC_LAYERS} DLC folders")));
    }
    layers.sort_by(|left, right| left.id.cmp(&right.id).then_with(|| compare_code_units(&left.folder, &right.folder)));
    Ok(layers)
}

fn resolved_identity(id: &str, registration: &Registration, roots: &[Root]) -> String {
    let mut replace_paths = registration.replace_paths.clone();
    replace_paths.sort_by(|left, right| compare_code_units(left, right));
    hash_canonical(&json!({
        "id": id,
        "roots": roots.iter().map(|root| json!({
            "kind": root.kind,
            "rootHash": sha256_hex(identity_path(&root.path).as_bytes()),
            "loadOrder": root.load_order,
            "writable": root.writable,
            "replacePaths": root.identity_replace_paths,
        })).collect::<Vec<_>>(),
        "behavior": { "kind": registration.kind, "relativeRoots": registration.roots, "replacePaths": replace_paths },
    }))
}

fn owner_identity(workspace_identity: &str) -> String {
    hash_canonical(&json!({ "domain": "hoi4-agent-configured-workspace-owner-v1", "workspaceIdentity": workspace_identity }))
}

fn workspace_candidates(workspaces: &[&ResolvedWorkspace]) -> Value {
    let folders: Vec<String> = workspaces.iter().take(WORKSPACE_CANDIDATE_LIMIT).map(|workspace| base_name(&workspace.mod_root)).collect();
    let fix = match folders.first() {
        None => "Add a mod folder to modRoots in the server configuration".to_owned(),
        Some(example) => format!("Pass \"workspaceId\":{} (or another folder in modFolders)", serde_json::to_string(example).unwrap_or_default()),
    };
    json!({ "modFolders": folders, "workspaceCount": workspaces.len(), "fix": fix })
}

fn merge(mut left: Value, right: Value) -> Value {
    if let (Some(left), Value::Object(right)) = (left.as_object_mut(), right) {
        left.extend(right);
    }
    left
}

/// The engine's `paths.resolve` answer.
enum PathAnswer {
    Resolved { path: PathBuf, root: usize },
    Refusal { code: String, message: String },
    Missing,
}

fn engine_resolve_path(request: Value) -> Result<PathAnswer, ToolError> {
    let mut request = request;
    request["op"] = json!("paths.resolve");
    match hoi4_engine::workspace_paths::respond(&request) {
        Ok(answer) => {
            if let Some(refusal) = answer.get("refusal") {
                return Ok(PathAnswer::Refusal { code: text(refusal, "code").unwrap_or_default(), message: text(refusal, "message").unwrap_or_default() });
            }
            match answer.get("resolved") {
                Some(Value::Object(resolved)) => Ok(PathAnswer::Resolved {
                    path: PathBuf::from(resolved.get("path").and_then(Value::as_str).unwrap_or_default()),
                    root: resolved.get("root").and_then(Value::as_u64).unwrap_or(0) as usize,
                }),
                _ => Ok(PathAnswer::Missing),
            }
        }
        Err(failure) => Err(error(
            if failure.get("code").and_then(Value::as_str) == Some("io_error") { "PATH_IO_ERROR" } else { "ENGINE_UNAVAILABLE" },
            failure.get("message").and_then(Value::as_str).unwrap_or("paths.resolve failed").to_owned(),
        )),
    }
}

fn path_refusal(code: &str, message: &str, relative: &str) -> ToolError {
    if matches!(code, "PATH_TRAVERSAL" | "PATH_ALTERNATE_STREAM" | "PATH_WINDOWS_DEVICE") {
        error_with(code, message, json!({ "relativePath": relative }))
    } else {
        error(code, message)
    }
}

fn refuse_unsafe_relative_path(relative: &str) -> Result<(), ToolError> {
    if let PathAnswer::Refusal { code, message } = engine_resolve_path(json!({ "relativePath": relative, "access": "read", "roots": [] }))?
        && code != "PATH_GENERATED_STORAGE_RESERVED"
    {
        return Err(path_refusal(&code, &message, relative));
    }
    Ok(())
}

/// The workspaces of one server, loaded when a call first needs them: discovering the mods under
/// a mod root can take seconds, and the handshake must not wait for it (ADR 0092).
pub struct Workspaces {
    configuration: Configuration,
    load: Box<dyn Fn() -> Resolver + Send + Sync>,
    loaded: OnceLock<Resolver>,
}

impl Workspaces {
    pub fn new(configuration: Configuration, load: impl Fn() -> Resolver + Send + Sync + 'static) -> Self {
        Self { configuration, load: Box::new(load), loaded: OnceLock::new() }
    }

    /// The configuration as read, without loading a workspace.
    pub fn configuration(&self) -> &Configuration {
        &self.configuration
    }

    /// The loaded workspaces. The first caller loads them, the others wait.
    pub fn get(&self) -> &Resolver {
        self.loaded.get_or_init(|| (self.load)())
    }
}

impl From<Resolver> for Workspaces {
    fn from(resolver: Resolver) -> Self {
        let configuration = resolver.configuration().clone();
        let loaded = OnceLock::new();
        let _ = loaded.set(resolver);
        Self { configuration, load: Box::new(|| unreachable!("the workspaces are loaded")), loaded }
    }
}

/// The registered workspaces and the lookups of `WorkspaceResolver`.
pub struct Resolver {
    configuration: Configuration,
    by_id: HashMap<String, ResolvedWorkspace>,
    discovered: BTreeSet<String>,
    storage_roots: Vec<PathBuf>,
    mod_roots: Vec<PathBuf>,
    workspace_storage_root: Option<PathBuf>,
    server_state_root: Option<PathBuf>,
    /// The key of the rewrite journals, in hex; it goes only to operations that write.
    journal_key: Option<String>,
    default_workspace: Option<String>,
    startup_error: Mutex<Option<ToolError>>,
    ready: bool,
    current_directory: PathBuf,
}

impl Resolver {
    /// `WorkspaceResolver.create`: check the roots, open the server state and load every
    /// workspace.
    pub fn create(configuration: Configuration, current_directory: &Path) -> Result<Self, ToolError> {
        let mut resolver = Self::prepare(configuration, current_directory)?;
        resolver.populate()?;
        Ok(resolver)
    }

    /// A resolver that answers every workspace lookup with `failure`.
    pub fn failed(configuration: Configuration, failure: ToolError, current_directory: &Path) -> Self {
        let resolver = Self::bare(configuration, current_directory);
        *resolver.startup_error.lock().expect("startup error lock") = Some(failure);
        resolver
    }

    fn bare(configuration: Configuration, current_directory: &Path) -> Self {
        Self {
            configuration,
            by_id: HashMap::new(),
            discovered: BTreeSet::new(),
            storage_roots: Vec::new(),
            mod_roots: Vec::new(),
            workspace_storage_root: None,
            server_state_root: None,
            journal_key: None,
            default_workspace: None,
            startup_error: Mutex::new(None),
            ready: false,
            current_directory: absolute(current_directory),
        }
    }

    /// `WorkspaceResolver.prepare`.
    pub fn prepare(configuration: Configuration, current_directory: &Path) -> Result<Self, ToolError> {
        let mut resolver = Self::bare(configuration, current_directory);
        let configuration = resolver.configuration.clone();
        if let Some(root) = &configuration.server_state_root {
            resolver.server_state_root = Some(canonical_path(Path::new(root))?);
        }
        resolver.storage_roots = configuration.storage_roots.iter().map(|root| canonical_path(Path::new(root))).collect::<Result<_, _>>()?;
        for root in &configuration.mod_roots {
            if !is_real_directory(Path::new(root)) {
                return Err(error("WORKSPACE_MOD_ROOT_UNSAFE", "Configured mod roots must be existing real directories"));
            }
            resolver.mod_roots.push(canonical_path(Path::new(root))?);
        }
        for (index, candidate) in resolver.mod_roots.iter().enumerate() {
            if resolver.mod_roots[..index].iter().any(|root| overlap(root, candidate)) {
                return Err(error("WORKSPACE_MOD_ROOT_OVERLAP", "Configured mod roots must be distinct and non-overlapping"));
            }
        }
        if let Some(storage) = &configuration.workspace_storage_root {
            let storage = canonical_path(Path::new(storage))?;
            if resolver.mod_roots.iter().any(|root| overlap(root, &storage)) {
                return Err(error("WORKSPACE_STORAGE_ROOT_OVERLAP", "Workspace storage root must not overlap a configured mod root"));
            }
            resolver.storage_roots.push(storage.clone());
            resolver.workspace_storage_root = Some(storage);
        }
        if let Some(state) = resolver.server_state_root.clone() {
            let mut roots: Vec<PathBuf> = resolver.storage_roots.iter().chain(resolver.mod_roots.iter()).cloned().collect();
            if let Some(game) = &configuration.game_root {
                roots.push(canonical_path(Path::new(game))?);
            }
            if roots.iter().any(|root| overlap(&state, root)) {
                return Err(error("SERVER_STATE_ROOT_OVERLAP", "Server state root must not overlap a registration or generated-storage capability root"));
            }
            for configured in &configuration.workspaces {
                let registration = resolver.with_defaults(configured);
                let mut candidates: Vec<&String> = vec![&registration.root];
                candidates.extend(
                    [
                        &registration.game_root,
                        &registration.artifact_root,
                        &registration.cache_root,
                        &registration.fixture_root,
                        &registration.wiki_root,
                        &registration.script_docs_root,
                    ]
                    .into_iter()
                    .flatten(),
                );
                candidates.extend(registration.dependency_roots.iter());
                candidates.extend(registration.dependencies.iter().map(|dependency| &dependency.root));
                for candidate in candidates {
                    if overlap(&state, &canonical_path(Path::new(candidate))?) {
                        return Err(error_with(
                            "SERVER_STATE_ROOT_OVERLAP",
                            "Server state root must not overlap a workspace source or generated-storage root",
                            json!({ "workspaceId": registration.id }),
                        ));
                    }
                }
            }
            let (root, key) = create_server_state(Path::new(configuration.server_state_root.as_deref().unwrap_or_default()))?;
            resolver.server_state_root = Some(root);
            resolver.journal_key = Some(key);
        }
        Ok(resolver)
    }

    /// `WorkspaceResolver.populate`.
    pub fn populate(&mut self) -> Result<(), ToolError> {
        let outcome = self.populate_inner();
        match outcome {
            Ok(()) => {
                self.ready = true;
                Ok(())
            }
            Err(failure) => {
                *self.startup_error.lock().expect("startup error lock") = Some(failure.clone());
                Err(failure)
            }
        }
    }

    fn populate_inner(&mut self) -> Result<(), ToolError> {
        for configured in self.configuration.workspaces.clone() {
            if configured.id == CURRENT_WORKSPACE_ID {
                return Err(error("WORKSPACE_ID_RESERVED", format!("Workspace ID is reserved for the current working mod: {CURRENT_WORKSPACE_ID}")));
            }
            let registration = self.with_defaults(&configured);
            let workspace = self.resolve_registration(registration)?;
            if self.by_id.contains_key(&workspace.id) {
                return Err(error("WORKSPACE_DUPLICATE", format!("Duplicate workspace ID: {}", workspace.id)));
            }
            self.assert_isolation(&workspace)?;
            self.by_id.insert(workspace.id.clone(), workspace);
        }
        self.discover_mod_workspaces()?;
        if let Some(default) = self.configuration.default_workspace.clone() {
            self.ready = true;
            let id = self.resolve_workspace_id_inner(&default, None);
            self.ready = false;
            let id = id?;
            if self.by_id.get(&id).is_none_or(|workspace| workspace.registration.kind != "mod") {
                return Err(error_with(
                    "WORKSPACE_DEFAULT_UNKNOWN",
                    format!("The configured default workspace is not a registered mod workspace: {default}"),
                    json!({ "defaultWorkspace": default }),
                ));
            }
            self.default_workspace = Some(id);
        }
        Ok(())
    }

    pub fn configuration(&self) -> &Configuration {
        &self.configuration
    }

    /// The canonical server state root, when one is configured.
    pub fn server_state_root(&self) -> Option<&Path> {
        self.server_state_root.as_deref()
    }

    /// The key of the rewrite journals, when a server state root is configured.
    pub(crate) fn journal_key(&self) -> Option<&str> {
        self.journal_key.as_deref()
    }

    pub fn startup_error(&self) -> Option<ToolError> {
        self.startup_error.lock().expect("startup error lock").clone()
    }

    fn assert_usable(&self) -> Result<(), ToolError> {
        if let Some(failure) = self.startup_error() {
            return Err(failure);
        }
        if !self.ready {
            return Err(error("WORKSPACE_STARTUP_PENDING", "The workspaces are still loading; retry in a moment"));
        }
        Ok(())
    }

    fn with_defaults(&self, registration: &Registration) -> Registration {
        let mut out = registration.clone();
        if out.kind == "mod" && out.game_root.is_none() {
            out.game_root = self.configuration.game_root.clone();
        }
        if let Some(storage) = &self.workspace_storage_root {
            let base = storage.join(&out.id);
            if out.artifact_root.is_none() {
                out.artifact_root = Some(path_text(&base.join("artifacts")));
            }
            if out.cache_root.is_none() {
                out.cache_root = Some(path_text(&base.join("cache")));
            }
        }
        out
    }

    fn discover_mod_workspaces(&mut self) -> Result<(), ToolError> {
        let mut registrations = Vec::new();
        for mod_root in self.mod_roots.clone() {
            let entries = fs::read_dir(&mod_root).map_err(|_| error("WORKSPACE_MOD_ROOT_UNSAFE", "Configured mod roots must be existing real directories"))?;
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(kind) = entry.file_type() else { continue };
                if name.starts_with('.') || kind.is_symlink() || !kind.is_dir() {
                    continue;
                }
                let lexical = mod_root.join(&name);
                if !is_within(&mod_root, &lexical) || !is_real_directory(&lexical) {
                    continue;
                }
                let candidate = canonical_path(&lexical)?;
                if !is_within(&mod_root, &candidate) {
                    continue;
                }
                if self.by_id.values().any(|workspace| comparable(&workspace.mod_root) == comparable(&candidate)) {
                    continue;
                }
                if self.by_id.len() + registrations.len() >= WORKSPACE_MAX_REGISTRATIONS {
                    return Err(error("WORKSPACE_REGISTRATION_LIMIT", "Workspace registration limit has been reached"));
                }
                let id = discovered_workspace_id(&candidate);
                let shown: String = name.chars().take(200).collect();
                registrations.push(self.with_defaults(&Registration::new(&id, &shown, &path_text(&candidate))));
            }
        }
        registrations.sort_by(|left, right| compare_code_units(&left.id, &right.id));
        for registration in registrations {
            if self.by_id.contains_key(&registration.id) {
                return Err(error("WORKSPACE_DUPLICATE", format!("Duplicate workspace ID: {}", registration.id)));
            }
            let workspace = self.resolve_registration(registration)?;
            self.assert_isolation(&workspace)?;
            self.discovered.insert(workspace.id.clone());
            self.by_id.insert(workspace.id.clone(), workspace);
        }
        Ok(())
    }

    fn allowed_workspace_ids(&self, principal: &str) -> BTreeSet<String> {
        let http = &self.configuration.http;
        let mut allowed = BTreeSet::new();
        let mut discovered = false;
        for token in http.tokens.iter().filter(|token| token.principal == principal) {
            allowed.extend(token.workspace_ids.iter().cloned());
            discovered |= token.allow_discovered_mods;
        }
        for entry in http.principals.iter().filter(|entry| entry.principal == principal) {
            allowed.extend(entry.workspace_ids.iter().cloned());
            discovered |= entry.allow_discovered_mods;
        }
        if discovered {
            allowed.extend(self.discovered.iter().cloned());
        }
        allowed
    }

    fn list_inner(&self, principal: Option<&str>) -> Vec<&ResolvedWorkspace> {
        let allowed = principal.map(|principal| self.allowed_workspace_ids(principal));
        let mut workspaces: Vec<&ResolvedWorkspace> =
            self.by_id.values().filter(|workspace| allowed.as_ref().is_none_or(|allowed| allowed.contains(&workspace.id))).collect();
        workspaces.sort_by(|left, right| compare_code_units(&left.id, &right.id));
        workspaces
    }

    /// The workspaces a principal may use (all of them without one).
    pub fn list(&self, principal: Option<&str>) -> Result<Vec<&ResolvedWorkspace>, ToolError> {
        self.assert_usable()?;
        Ok(self.list_inner(principal))
    }

    /// The IDs of the mods discovered under the mod roots.
    pub fn discovered_ids(&self) -> Vec<String> {
        self.discovered.iter().cloned().collect()
    }

    fn fallback(&self, workspaces: &[&ResolvedWorkspace]) -> Option<String> {
        if let Some(default) = &self.default_workspace
            && workspaces.iter().any(|workspace| &workspace.id == default)
        {
            return Some(default.clone());
        }
        (workspaces.len() == 1).then(|| workspaces[0].id.clone())
    }

    /// `resolveCurrentWorkspaceId`: the mod around the working directory.
    pub fn resolve_current_workspace_id(&self, principal: Option<&str>) -> Result<String, ToolError> {
        self.assert_usable()?;
        self.resolve_current_inner(principal)
    }

    fn resolve_current_inner(&self, principal: Option<&str>) -> Result<String, ToolError> {
        let workspaces: Vec<&ResolvedWorkspace> = self.list_inner(principal).into_iter().filter(|workspace| workspace.registration.kind == "mod").collect();
        if workspaces.is_empty() {
            return Err(error_with(
                "WORKSPACE_CONTEXT_NOT_FOUND",
                "No writable mod workspace is configured for the MCP server",
                workspace_candidates(&workspaces),
            ));
        }
        let directory = self.current_directory.clone();
        let canonical = fs::canonicalize(&directory).map(|path| display_path(&path)).unwrap_or_else(|_| directory.clone());
        let containing: Vec<&&ResolvedWorkspace> =
            workspaces.iter().filter(|workspace| is_within(&workspace.mod_root, &directory) || is_within(&workspace.mod_root, &canonical)).collect();
        if containing.len() == 1 {
            return Ok(containing[0].id.clone());
        }
        let directory_text = path_text(&directory);
        if containing.len() > 1 {
            return Err(error_with(
                "WORKSPACE_CONTEXT_AMBIGUOUS",
                "The MCP working directory is inside more than one writable mod workspace",
                json!({ "currentDirectory": directory_text }),
            ));
        }
        if let Some(fallback) = self.fallback(&workspaces) {
            return Ok(fallback);
        }
        Err(error_with(
            "WORKSPACE_CONTEXT_REQUIRED",
            format!("The MCP working directory does not identify one writable mod workspace. {WORKSPACE_CONTEXT_FIX}"),
            merge(json!({ "currentDirectory": directory_text }), workspace_candidates(&workspaces)),
        ))
    }

    /// `resolveClientWorkspaceId`: the mod the client's roots name.
    pub fn resolve_client_workspace_id(&self, root_paths: &[PathBuf], principal: Option<&str>) -> Result<String, ToolError> {
        self.assert_usable()?;
        let roots: Vec<PathBuf> = root_paths.iter().map(|root| canonical_path(root)).collect::<Result<_, _>>()?;
        let workspaces: Vec<&ResolvedWorkspace> = self.list_inner(principal).into_iter().filter(|workspace| workspace.registration.kind == "mod").collect();
        let matches: Vec<&&ResolvedWorkspace> = workspaces.iter().filter(|workspace| roots.iter().any(|root| overlap(&workspace.mod_root, root))).collect();
        match matches.len() {
            1 => Ok(matches[0].id.clone()),
            0 => {
                if let Some(fallback) = self.fallback(&workspaces) {
                    return Ok(fallback);
                }
                let message = if workspaces.is_empty() {
                    "No writable mod workspace is configured for the MCP server".to_owned()
                } else {
                    format!("The active MCP client roots do not identify a registered HOI4 mod workspace. {WORKSPACE_CONTEXT_FIX}")
                };
                Err(error_with("WORKSPACE_CONTEXT_NOT_FOUND", message, workspace_candidates(&workspaces)))
            }
            _ => Err(error_with(
                "WORKSPACE_CONTEXT_AMBIGUOUS",
                "The active MCP client roots identify more than one HOI4 mod workspace",
                json!({ "workspaceIds": matches.iter().map(|workspace| workspace.id.clone()).collect::<Vec<_>>() }),
            )),
        }
    }

    /// `resolveWorkspaceId`: `current`, an ID or an alias.
    pub fn resolve_workspace_id(&self, workspace_id: &str, principal: Option<&str>) -> Result<String, ToolError> {
        self.assert_usable()?;
        self.resolve_workspace_id_inner(workspace_id, principal)
    }

    fn resolve_workspace_id_inner(&self, workspace_id: &str, principal: Option<&str>) -> Result<String, ToolError> {
        if workspace_id == CURRENT_WORKSPACE_ID {
            return self.resolve_current_inner(principal);
        }
        if self.by_id.contains_key(workspace_id) {
            return Ok(workspace_id.to_owned());
        }
        let alias = requested_alias(workspace_id);
        let alias_slug = slug(alias, 48);
        let matches: Vec<&ResolvedWorkspace> = self
            .list_inner(principal)
            .into_iter()
            .filter(|workspace| {
                if workspace.registration.kind != "mod" {
                    return false;
                }
                let aliases = workspace_aliases(workspace);
                aliases.contains(alias) || (!alias_slug.is_empty() && aliases.contains(&alias_slug))
            })
            .collect();
        match matches.len() {
            1 => Ok(matches[0].id.clone()),
            0 => Ok(workspace_id.to_owned()),
            _ => Err(error_with(
                "WORKSPACE_CONTEXT_AMBIGUOUS",
                format!("More than one mod workspace matches: {workspace_id}"),
                json!({ "workspaceId": workspace_id, "workspaceIds": matches.iter().map(|workspace| workspace.id.clone()).collect::<Vec<_>>() }),
            )),
        }
    }

    /// `get`.
    pub fn get(&self, workspace_id: &str, principal: Option<&str>) -> Result<&ResolvedWorkspace, ToolError> {
        let id = self.resolve_workspace_id(workspace_id, principal)?;
        let inaccessible = || error("WORKSPACE_INACCESSIBLE", "Workspace is unavailable to the authenticated principal");
        if let Some(principal) = principal
            && !self.allowed_workspace_ids(principal).contains(&id)
        {
            return Err(inaccessible());
        }
        match self.by_id.get(&id) {
            Some(workspace) => Ok(workspace),
            None if principal.is_some() => Err(inaccessible()),
            None => Err(error("WORKSPACE_NOT_REGISTERED", format!("Workspace is not registered: {id}"))),
        }
    }

    /// `resolvePath`: a workspace-relative path in the workspace's roots.
    pub fn resolve_path(
        &self,
        workspace_id: &str,
        relative: &str,
        access: &str,
        root_kinds: Option<&[&str]>,
        principal: Option<&str>,
    ) -> Result<(PathBuf, &Root), ToolError> {
        let workspace = match self.get(workspace_id, principal) {
            Ok(workspace) => workspace,
            Err(failure) => {
                refuse_unsafe_relative_path(relative)?;
                return Err(failure);
            }
        };
        let mut request = json!({
            "relativePath": relative,
            "access": access,
            "roots": workspace.roots.iter().map(|root| json!({ "path": path_text(&root.path), "kind": root.kind, "loadOrder": root.load_order, "writable": root.writable })).collect::<Vec<_>>(),
            "reserved": [path_text(&workspace.artifact_root), path_text(&workspace.cache_root)],
        });
        if let Some(kinds) = root_kinds {
            request["rootKinds"] = json!(kinds);
        }
        match engine_resolve_path(request)? {
            PathAnswer::Refusal { code, message } => Err(path_refusal(&code, &message, relative)),
            PathAnswer::Resolved { path, root } => workspace
                .roots
                .get(root)
                .map(|found| (path, found))
                .ok_or_else(|| error("ENGINE_UNAVAILABLE", "hoi4-engine paths.resolve named an unknown root")),
            PathAnswer::Missing => {
                let mut details = json!({ "workspaceId": workspace_id, "relativePath": relative });
                if let Some(kinds) = root_kinds {
                    details["rootKinds"] = json!(kinds);
                }
                Err(error_with(
                    if access == "write" { "PATH_WRITE_OUTSIDE_ROOTS" } else { "PATH_NOT_FOUND_IN_ROOTS" },
                    format!("Path cannot be resolved for {access} access"),
                    details,
                ))
            }
        }
    }

    /// `resolveUniqueModSourceWorkspaceId`.
    pub fn resolve_unique_mod_source_workspace_id(&self, relative: &str, principal: Option<&str>) -> Result<Option<String>, ToolError> {
        let mut matches = Vec::new();
        for workspace in self.list(principal)? {
            if workspace.registration.kind != "mod" {
                continue;
            }
            if let Ok((path, _)) = self.resolve_path(&workspace.id, relative, "read", Some(&["mod"]), principal)
                && fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
            {
                matches.push(workspace.id.clone());
            }
        }
        match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.pop()),
            _ => Err(error_with(
                "WORKSPACE_SOURCE_AMBIGUOUS",
                format!("The requested source exists in more than one mod workspace: {relative}"),
                json!({ "relativePath": relative, "workspaceIds": matches }),
            )),
        }
    }

    /// `resolveOperationWorkspaceForSource`.
    pub fn resolve_for_source(
        &self,
        workspace_id: &str,
        relative: Option<&str>,
        principal: Option<&str>,
        current: &dyn Fn() -> Result<String, ToolError>,
    ) -> Result<String, ToolError> {
        let named = if workspace_id == CURRENT_WORKSPACE_ID { current() } else { self.resolve_workspace_id(workspace_id, principal) };
        let resolved = match named {
            Ok(resolved) => resolved,
            Err(failure) => {
                let Some(relative) = relative.filter(|_| {
                    workspace_id == CURRENT_WORKSPACE_ID && matches!(failure.code.as_str(), "WORKSPACE_CONTEXT_NOT_FOUND" | "WORKSPACE_CONTEXT_REQUIRED")
                }) else {
                    return Err(failure);
                };
                return self.resolve_unique_mod_source_workspace_id(relative, principal)?.ok_or(failure);
            }
        };
        let Some(relative) = relative.filter(|_| workspace_id == CURRENT_WORKSPACE_ID) else { return Ok(resolved) };
        if let Ok((path, _)) = self.resolve_path(&resolved, relative, "read", Some(&["mod"]), principal)
            && fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
        {
            return Ok(resolved);
        }
        Ok(self.resolve_unique_mod_source_workspace_id(relative, principal)?.unwrap_or(resolved))
    }

    fn assert_isolation(&self, workspace: &ResolvedWorkspace) -> Result<(), ToolError> {
        let details = json!({ "workspaceId": workspace.id });
        let read_roots: Vec<&Root> = workspace.roots.iter().filter(|root| matches!(root.kind.as_str(), "game" | "dlc" | "dependency" | "fixture")).collect();
        let owned_roots: Vec<&Root> = workspace.roots.iter().filter(|root| matches!(root.kind.as_str(), "mod" | "artifact" | "cache")).collect();
        for existing in self.by_id.values() {
            if existing.roots.iter().any(|root| overlap(&workspace.mod_root, &root.path)) {
                return Err(error_with("WORKSPACE_ROOT_OVERLAP", "Configured workspace root overlaps another registered workspace root", details));
            }
            if owned_roots.iter().any(|owned| existing.roots.iter().any(|root| overlap(&owned.path, &root.path))) {
                return Err(error_with(
                    "WORKSPACE_GENERATED_ROOT_OVERLAP",
                    "Workspace-owned source or generated storage overlaps another registered workspace",
                    details,
                ));
            }
            let protected: Vec<&Root> = existing.roots.iter().filter(|root| matches!(root.kind.as_str(), "mod" | "artifact" | "cache")).collect();
            if read_roots.iter().any(|requested| protected.iter().any(|root| overlap(&requested.path, &root.path))) {
                return Err(error_with("WORKSPACE_SOURCE_OVERLAP", "Configured source root overlaps another workspace-owned root", details));
            }
        }
        Ok(())
    }

    fn resolve_registration(&self, registration: Registration) -> Result<ResolvedWorkspace, ToolError> {
        let details = json!({ "workspaceId": registration.id });
        let mod_root = canonical_path(Path::new(&registration.root))?;
        if fs::symlink_metadata(&mod_root).is_err() {
            return Err(error("WORKSPACE_ROOT_MISSING", format!("Workspace root does not exist: {}", registration.root)));
        }
        let game_root = registration.game_root.as_deref().map(|root| canonical_path(Path::new(root))).transpose()?;
        let dependencies: Vec<Dependency> = if registration.dependencies.is_empty() {
            registration.dependency_roots.iter().map(|root| Dependency { root: root.clone(), replace_paths: Vec::new() }).collect()
        } else {
            registration.dependencies.clone()
        };
        let dependency_roots: Vec<PathBuf> = dependencies.iter().map(|dependency| canonical_path(Path::new(&dependency.root))).collect::<Result<_, _>>()?;
        let replace_for = |root: &Path, configured: &[String]| {
            let mut paths: Vec<String> = Vec::new();
            for path in configured.iter().cloned().chain(descriptor_replace_paths(root)) {
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
            paths
        };
        let mod_replace = if registration.kind == "game" { Vec::new() } else { replace_for(&mod_root, &registration.replace_paths) };
        let dependency_replace: Vec<Vec<String>> =
            dependency_roots.iter().zip(&dependencies).map(|(root, dependency)| replace_for(root, &dependency.replace_paths)).collect();
        if registration.kind != "mod" && (registration.artifact_root.is_none() || registration.cache_root.is_none()) {
            return Err(error_with(
                "WORKSPACE_GENERATED_ROOT_REQUIRED",
                "Read-only game and dependency workspaces require explicit operator-owned storage roots",
                details,
            ));
        }
        let artifact_root =
            canonical_path(&registration.artifact_root.as_deref().map(PathBuf::from).unwrap_or_else(|| mod_root.join(".hoi4-agent").join("artifacts")))?;
        let cache_root = canonical_path(&registration.cache_root.as_deref().map(PathBuf::from).unwrap_or_else(|| mod_root.join(".hoi4-agent").join("cache")))?;
        let optional = |value: &Option<String>| value.as_deref().map(|root| canonical_path(Path::new(root))).transpose();
        let fixture_root = optional(&registration.fixture_root)?;
        let wiki_root = optional(&registration.wiki_root)?;
        let script_docs_root = optional(&registration.script_docs_root)?;
        let generated_allowed = |candidate: &Path, kind: &str| {
            (registration.kind == "mod" && is_within(&mod_root.join(".hoi4-agent").join(kind), candidate))
                || self.storage_roots.iter().any(|root| is_within(root, candidate))
        };
        if !generated_allowed(&artifact_root, "artifacts") {
            return Err(error_with(
                "WORKSPACE_GENERATED_ROOT_ESCAPE",
                "Artifact storage must be inside the writable mod or a configured storage root",
                details,
            ));
        }
        if !generated_allowed(&cache_root, "cache") {
            return Err(error_with("WORKSPACE_GENERATED_ROOT_ESCAPE", "Cache storage must be inside the writable mod or a configured storage root", details));
        }
        if overlap(&artifact_root, &cache_root) {
            return Err(error_with("WORKSPACE_GENERATED_ROOT_OVERLAP", "Artifact and cache storage roots must be distinct and non-overlapping", details));
        }
        let source_roots: Vec<PathBuf> = game_root.iter().chain(dependency_roots.iter()).chain(fixture_root.iter()).cloned().collect();
        if source_roots.iter().any(|root| fs::symlink_metadata(root).is_err()) {
            return Err(error_with("WORKSPACE_SOURCE_ROOT_MISSING", "Configured game, dependency, or fixture root does not exist", details));
        }
        for (index, source) in source_roots.iter().enumerate() {
            if overlap(&mod_root, source) || source_roots[..index].iter().any(|existing| overlap(source, existing)) {
                return Err(error_with("WORKSPACE_INTERNAL_ROOT_OVERLAP", "Workspace source roots must be distinct and non-overlapping", details));
            }
        }
        for generated in [&artifact_root, &cache_root] {
            if (registration.kind != "mod" && overlap(&mod_root, generated))
                || (registration.kind == "mod" && !is_within(&mod_root, generated) && overlap(&mod_root, generated))
                || source_roots.iter().any(|source| overlap(source, generated))
            {
                return Err(error_with("WORKSPACE_GENERATED_SOURCE_OVERLAP", "Generated storage must not overlap a source root", details));
            }
        }
        if let Some(state) = &self.server_state_root {
            let mut checked: Vec<&PathBuf> = vec![&mod_root, &artifact_root, &cache_root];
            checked.extend(source_roots.iter());
            checked.extend(wiki_root.iter().chain(script_docs_root.iter()));
            if checked.iter().any(|root| overlap(state, root)) {
                return Err(error_with(
                    "SERVER_STATE_ROOT_OVERLAP",
                    "Server state root must not overlap a workspace source or generated-storage root",
                    details,
                ));
            }
        }
        fs::create_dir_all(&artifact_root)
            .map_err(|_| error_with("WORKSPACE_GENERATED_ROOT_ESCAPE", "Artifact storage could not be created", details.clone()))?;
        fs::create_dir_all(&cache_root).map_err(|_| error_with("WORKSPACE_GENERATED_ROOT_ESCAPE", "Cache storage could not be created", details.clone()))?;
        let dlc_base = if registration.kind == "game" { Some(mod_root.clone()) } else { game_root.clone() };
        let dlc_layers = match dlc_base {
            Some(base) if registration.include_game_dlc => discover_dlc_layers(&base)?,
            _ => Vec::new(),
        };
        let game = registration.kind == "game";
        let dependency_offset = if game { 0 } else { dlc_layers.len() as i64 };
        let primary_order = dependency_roots.len() as i64 + dependency_offset + 1;
        let first_dlc_order = if game { primary_order + 1 } else { 1 };
        let generated_order = (dependency_roots.len() + dlc_layers.len()) as i64 + 2;
        let root = |kind: &str, path: PathBuf, writable: bool, load_order: i64, replace_paths: Vec<String>, label: Option<String>| Root {
            kind: kind.to_owned(),
            path,
            writable,
            load_order,
            identity_replace_paths: replace_paths.clone(),
            replace_paths,
            label,
        };
        let mut roots = vec![root(&registration.kind, mod_root.clone(), registration.kind == "mod", primary_order, mod_replace, None)];
        for (index, dependency) in dependency_roots.iter().enumerate() {
            roots.push(root("dependency", dependency.clone(), false, index as i64 + 1 + dependency_offset, dependency_replace[index].clone(), None));
        }
        for (index, layer) in dlc_layers.iter().enumerate() {
            roots.push(root("dlc", PathBuf::from(&layer.path), false, first_dlc_order + index as i64, Vec::new(), Some(layer.folder.clone())));
        }
        if let Some(game) = &game_root {
            roots.push(root("game", game.clone(), false, 0, Vec::new(), None));
        }
        roots.push(root("artifact", artifact_root.clone(), true, generated_order, Vec::new(), None));
        roots.push(root("cache", cache_root.clone(), true, generated_order, Vec::new(), None));
        if let Some(fixture) = &fixture_root {
            roots.push(root("fixture", fixture.clone(), false, 0, Vec::new(), None));
        }
        for entry in &mut roots {
            entry.path = canonical_path(&entry.path)?;
        }
        let workspace_identity = resolved_identity(&registration.id, &registration, &roots);
        Ok(ResolvedWorkspace {
            id: registration.id.clone(),
            name: registration.name.clone(),
            write_enabled: registration.kind == "mod",
            registration,
            roots,
            mod_root,
            game_root,
            dependency_roots,
            dlc_layers,
            artifact_root,
            cache_root,
            fixture_root,
            wiki_root,
            script_docs_root,
            owner_identity: owner_identity(&workspace_identity),
            workspace_identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_discovered_mods_and_aliases_like_the_node_server() {
        assert_eq!(slug("My Café Mod!", 48), "my_cafe_mod");
        assert_eq!(slug("___", 48), "");
        assert_eq!(requested_alias("mod_my_mod_0123456789ab"), "my_mod");
        assert_eq!(requested_alias("my_mod"), "my_mod");
        assert!(is_within(Path::new("/a/b"), Path::new("/a/b/c")));
        assert!(!is_within(Path::new("/a/b"), Path::new("/a/bc")));
    }

    #[test]
    fn reads_the_configuration_path_in_node_order() {
        let none = |_: &str| None;
        let arguments = vec!["--config".to_owned(), "x.json".to_owned()];
        assert!(configuration_path(&arguments, &none).unwrap().ends_with("x.json"));
        assert_eq!(configuration_path(&["--config".to_owned()], &none).unwrap_err().code, "CONFIG_ARGUMENT_MISSING");
        let env = |name: &str| (name == "HOI4_AGENT_CONFIG").then(|| "y.json".to_owned());
        assert!(configuration_path(&[], &env).unwrap().ends_with("y.json"));
    }
}
