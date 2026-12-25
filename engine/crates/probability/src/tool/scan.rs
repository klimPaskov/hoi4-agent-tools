//! The workspace scan of a tool call and the probability scan patterns.
//!
//! Ported from `src/hoi4_agent_tools/core/engine.ts` (`CoreEngine.scan`: the revision),
//! `core/scanner.ts` (`ScannedFile`: size, modification time and SHA-256 of every selected file)
//! and `core/domain-scan-patterns.ts` (`probabilityDomainScanPatterns` and
//! `probabilitySharedDefinitionPatterns`). The file selection itself is the shared scanner of
//! `hoi4-engine` (`symbol_index::scan`), which was ported from `core/scanner.ts` for the symbol
//! index. This module adds what the analyzers need on top: the hashes and the revision.

use std::collections::{BTreeSet, HashMap};
use std::fs::Metadata;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use hoi4_core::canonical::{compare_code_units, hash_canonical, sha256_hex};
use hoi4_core::files::{RootKind as CoreRootKind, ScannedFile};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::scan::scan as scan_roots;
use hoi4_engine::symbol_index::{Patterns, Root, RootKind};
use serde_json::{Value, json};

use super::{ToolCtx, ToolError, ToolResult};

pub type ScanRoot = Root;

/// The scan of one tool call: the files in scan order, and the revision that names them.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub workspace_id: String,
    pub revision: String,
    /// Without bytes: the analysis operations read each file again and check its SHA-256.
    pub files: Vec<ScannedFile>,
}

impl Snapshot {
    /// The files as the wire form of `engine-analysis.ts` (`wireFile`).
    pub fn wire_files(&self) -> Vec<Value> {
        self.files.iter().map(|file| serde_json::to_value(file).expect("a scanned file serializes")).collect()
    }
}

/// `registration.roots`: the folders each kind of content lives under, relative to a root.
#[derive(Clone, Debug, Default)]
pub struct RegistrationRoots {
    map: std::collections::BTreeMap<String, Vec<String>>,
}

impl RegistrationRoots {
    pub fn get(&self, kind: &str) -> &[String] {
        self.map.get(kind).map(Vec::as_slice).unwrap_or(&[])
    }
}

pub fn registration_roots_of(workspace: &ToolWorkspace) -> RegistrationRoots {
    let mut map = std::collections::BTreeMap::new();
    if let Some(Value::Object(roots)) = workspace.extra.get("registration").and_then(|registration| registration.get("roots")) {
        for (kind, folders) in roots {
            if let Value::Array(folders) = folders {
                map.insert(kind.clone(), folders.iter().filter_map(|folder| folder.as_str().map(str::to_string)).collect());
            }
        }
    }
    RegistrationRoots { map }
}

/// The scannable roots of the resolved workspace (`workspace.roots` of `core/workspace.ts`).
pub fn roots_of(workspace: &ToolWorkspace) -> ToolResult<Vec<ScanRoot>> {
    let Some(Value::Array(roots)) = workspace.extra.get("roots") else {
        return Err(ToolError::new("WORKSPACE_REQUIRED", "The workspace of the request lists no roots"));
    };
    let mut out = Vec::new();
    for root in roots {
        let kind = match root.get("kind").and_then(Value::as_str) {
            Some("game") => RootKind::Game,
            Some("dlc") => RootKind::Dlc,
            Some("dependency") => RootKind::Dependency,
            Some("mod") => RootKind::Mod,
            Some("fixture") => RootKind::Fixture,
            _ => continue,
        };
        let Some(path) = root.get("path").and_then(Value::as_str) else { continue };
        out.push(Root {
            kind,
            path: PathBuf::from(path),
            load_order: root.get("loadOrder").and_then(Value::as_i64).unwrap_or(0),
            label: root.get("label").and_then(Value::as_str).map(str::to_string),
            replace_paths: root
                .get("replacePaths")
                .and_then(Value::as_array)
                .map(|paths| paths.iter().filter_map(|path| path.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
        });
    }
    out.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| compare_code_units(&a.path.to_string_lossy(), &b.path.to_string_lossy())));
    Ok(out)
}

fn core_kind(kind: RootKind) -> CoreRootKind {
    match kind {
        RootKind::Game => CoreRootKind::Game,
        RootKind::Dlc => CoreRootKind::Dlc,
        RootKind::Dependency => CoreRootKind::Dependency,
        RootKind::Mod => CoreRootKind::Mod,
        RootKind::Fixture => CoreRootKind::Fixture,
    }
}

fn kind_name(kind: CoreRootKind) -> &'static str {
    match kind {
        CoreRootKind::Mod => "mod",
        CoreRootKind::Game => "game",
        CoreRootKind::Dlc => "dlc",
        CoreRootKind::Dependency => "dependency",
        CoreRootKind::Artifact => "artifact",
        CoreRootKind::Cache => "cache",
        CoreRootKind::Fixture => "fixture",
    }
}

/// The path as `path.join(root, relative)` writes it: native separators.
fn native_join(root: &std::path::Path, relative: &str) -> String {
    let joined = root.join(relative).to_string_lossy().into_owned();
    if cfg!(windows) { joined.replace('/', "\\") } else { joined }
}

/// Length, modification time, creation time and, on Unix, change time: a write moves one of them.
type Identity = (u64, Option<SystemTime>, Option<SystemTime>, (i64, i64));

fn identity(metadata: &Metadata) -> Identity {
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ctime(), metadata.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed = (0, 0);
    (metadata.len(), metadata.modified().ok(), metadata.created().ok(), changed)
}

/// The hashes of installed game files, as the TypeScript scanner keeps them: the installed game
/// changes only when it updates, so an unchanged file is not read again. Mod files are always read.
fn installed_hashes() -> &'static Mutex<HashMap<PathBuf, (Identity, String)>> {
    static HASHES: OnceLock<Mutex<HashMap<PathBuf, (Identity, String)>>> = OnceLock::new();
    HASHES.get_or_init(Mutex::default)
}

/// The length and SHA-256 of one scanned file.
fn size_and_hash(path: &std::path::Path, metadata: Option<&Metadata>, installed: bool) -> std::io::Result<(u64, String)> {
    let known = metadata.filter(|_| installed).map(identity);
    if let Some(known) = known {
        let hashes = installed_hashes().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((retained, sha256)) = hashes.get(path)
            && *retained == known
        {
            return Ok((known.0, sha256.clone()));
        }
    }
    let bytes = std::fs::read(path)?;
    let sha256 = sha256_hex(&bytes);
    if let Some(known) = known.filter(|known| known.0 == bytes.len() as u64) {
        installed_hashes().lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf(), (known, sha256.clone()));
    }
    Ok((bytes.len() as u64, sha256))
}

/// `CoreEngine.scan` without the index: scans the workspace with the given patterns.
pub fn scan_workspace(ctx: &ToolCtx, patterns: &[String]) -> ToolResult<Snapshot> {
    let compiled = Patterns::compile(patterns).map_err(|error| ToolError::new(error.code, error.message))?;
    let selected = scan_roots(&ctx.roots, &compiled, ctx.limits).map_err(|error| ToolError::new(error.code, error.message))?;
    let mut files: Vec<ScannedFile> = Vec::with_capacity(selected.len());
    for file in &selected {
        let absolute = native_join(&ctx.roots[file.root].path, &file.relative);
        let metadata = std::fs::metadata(&file.absolute).ok();
        let installed = matches!(file.kind, RootKind::Game | RootKind::Dlc);
        let (size, sha256) = size_and_hash(&file.absolute, metadata.as_ref(), installed)
            .map_err(|error| ToolError::new("SCAN_FILE_UNREADABLE", format!("A scanned file could not be read: {} ({error})", file.display)))?;
        let modified_ms = metadata
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0);
        files.push(ScannedFile {
            absolute_path: absolute,
            display_path: file.display.clone(),
            relative_path: file.relative.clone(),
            root_kind: core_kind(file.kind),
            load_order: u32::try_from(file.load_order.max(0)).unwrap_or(u32::MAX),
            size,
            modified_ms,
            sha256,
            bytes: Vec::new(),
            shadowed_by: file.shadowed_by.map(|index| selected[index].display.clone()),
        });
    }
    let revision = revision_of(&files);
    Ok(Snapshot { workspace_id: ctx.workspace.id.clone(), revision, files })
}

/// The revision of a scan: the canonical hash of the identity fields of every file.
pub fn revision_of(files: &[ScannedFile]) -> String {
    let rows: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "absolutePath": file.absolute_path,
                "displayPath": file.display_path,
                "relativePath": file.relative_path,
                "rootKind": kind_name(file.root_kind),
                "loadOrder": file.load_order,
                "shadowedBy": file.shadowed_by,
                "sha256": file.sha256,
            })
        })
        .collect();
    hash_canonical(&Value::Array(rows))
}

fn under(roots: &[String], glob: &str) -> Vec<String> {
    roots.iter().map(|root| format!("{}/{}", root.replace('\\', "/").trim_end_matches('/'), glob)).collect()
}

fn unique_patterns(patterns: impl IntoIterator<Item = String>) -> Vec<String> {
    let set: BTreeSet<String> = patterns.into_iter().collect();
    let mut sorted: Vec<String> = set.into_iter().collect();
    sorted.sort_by(|a, b| compare_code_units(a, b));
    sorted
}

/// `probabilitySharedDefinitionPatterns`.
pub fn probability_shared_definition_patterns() -> Vec<String> {
    unique_patterns(
        ["common/scripted_effects/**/*.txt", "common/scripted_triggers/**/*.txt", "common/script_constants/**/*.txt", "common/mtth/**/*.txt"].map(String::from),
    )
}

/// `probabilityDomainScanPatterns`: weighted source surfaces and the shared definitions.
pub fn probability_domain_scan_patterns(roots: &RegistrationRoots, source_paths: &[String]) -> ToolResult<Vec<String>> {
    let mut normalized_paths = Vec::new();
    for source in source_paths {
        let mut normalized = source.replace('\\', "/");
        if let Some(rest) = normalized.strip_prefix("./") {
            normalized = rest.to_string();
        }
        if normalized.starts_with('/')
            || normalized.split('/').any(|part| part == "..")
            || normalized.chars().any(|ch| matches!(ch, ':' | '*' | '?' | '[' | ']' | '{' | '}' | '!' | '\0'))
        {
            return Err(ToolError::new("PROBABILITY_SOURCE_PATH_INVALID", "Probability source paths must be exact workspace-relative files"));
        }
        normalized_paths.push(normalized);
    }
    if !normalized_paths.is_empty() {
        return Ok(unique_patterns(normalized_paths.into_iter().chain(probability_shared_definition_patterns())));
    }
    let mut all = under(roots.get("focus"), "**/*.txt");
    all.extend(
        [
            "common/decisions/**/*.txt",
            "common/technologies/**/*.txt",
            "common/doctrines/**/*.txt",
            "common/ai_strategy/**/*.txt",
            "common/ai_strategy_plans/**/*.txt",
            "common/ai_focuses/**/*.txt",
            "common/on_actions/**/*.txt",
            "common/scripted_effects/**/*.txt",
            "common/scripted_triggers/**/*.txt",
            "common/script_constants/**/*.txt",
            "common/mtth/**/*.txt",
            "events/**/*.txt",
        ]
        .map(String::from),
    );
    Ok(unique_patterns(all))
}

/// `defaultPatterns` of `core/engine.ts`: the glob patterns of the shared scan, relative to each
/// root (the decision inspection scans the whole workspace with them).
pub fn default_scan_patterns(roots: &RegistrationRoots) -> Vec<String> {
    let mut all = under(roots.get("focus"), "**/*.txt");
    all.extend(under(roots.get("focus"), "**/*.focus-plan.json"));
    all.push("common/continuous_focus/**/*.txt".to_string());
    all.extend(under(roots.get("scriptedGui"), "**/*.txt"));
    all.extend(
        [
            "common/decisions/**/*.txt",
            "common/ideas/**/*.txt",
            "common/characters/**/*.txt",
            "common/scripted_effects/**/*.txt",
            "common/scripted_triggers/**/*.txt",
            "common/script_constants/**/*.txt",
            "common/mtth/**/*.txt",
            "common/ai_strategy/**/*.txt",
            "common/ai_strategy_plans/**/*.txt",
            "common/ai_focuses/**/*.txt",
            "common/on_actions/**/*.txt",
            "common/operations/**/*.txt",
            "common/raids/**/*.txt",
            "common/bop/**/*.txt",
            "common/resistance_compliance_modifiers/**/*.txt",
            "common/special_projects/**/*.txt",
            "common/technologies/**/*.txt",
            "common/technology_tags/**/*.txt",
            "common/technology_sharing/**/*.txt",
            "common/doctrines/**/*.txt",
            "common/units/**/*.txt",
            "common/unit_tags/**/*.txt",
            "common/buildings/**/*.txt",
            "common/abilities/**/*.txt",
            "common/combat_tactics.txt",
            "events/**/*.txt",
            "history/countries/**/*.txt",
            "history/states/**/*.txt",
        ]
        .map(String::from),
    );
    all.extend(under(roots.get("states"), "**/*.txt"));
    all.extend(under(roots.get("map"), "**/*.map"));
    all.extend(under(roots.get("map"), "**/*.csv"));
    all.extend(under(roots.get("map"), "**/strategicregions/**/*.txt"));
    all.extend(under(roots.get("map"), "**/supply_nodes.txt"));
    all.extend(under(roots.get("map"), "**/railways.txt"));
    all.extend(under(roots.get("interface"), "**/*.{gui,gfx}"));
    all.extend(under(roots.get("gfx"), "**/*.gfx"));
    all.extend(under(roots.get("localisation"), "english/**/*.{yml,yaml}"));
    all.extend(under(roots.get("localisation"), "*.{yml,yaml}"));
    unique_patterns(all)
}
