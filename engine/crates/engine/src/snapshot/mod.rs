//! The workspace scan snapshot every tool reads: the scanned files with shadowing, and the shared
//! symbol index with its cross-file bookkeeping and diagnostics (ADR 0089 step 2, ADR 0091).
//!
//! Ported from this repository's `src/hoi4_agent_tools/core/engine.ts` (`CoreEngine.scan`,
//! `scanFiles`, `defaultPatterns`, the scan cache and its generations), `core/scanner.ts`,
//! `core/file-glob.ts`, `core/index.ts` (`SymbolIndex`) and `core/game-documentation.ts`
//! (`installedEffectCommands`) at commit `b55a8aad`.
//!
//! - [`scan_files`]: the files of one scan, read and checked, without the index.
//! - [`scan`]: the files and the index, with the documented effects of the installed game.
//! - [`scan_from_files`]: the index of files the caller supplies (a workspace with proposed
//!   rewrites overlaid); it keeps the files as given and is never cached.
//! - [`invalidate`]: a new generation for a workspace after a write.
//!
//! Every scan reads the files again; a completed snapshot is reused when the scan finds the same
//! revision (the canonical hash of every file's paths, root, load order, shadowing and SHA-256),
//! so an unchanged workspace skips the index. At most four snapshots are kept per workspace, and
//! all of them together within twice the server's scan byte ceiling.

pub mod dependency_walk;
mod glob;
mod index;
mod scanner;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use hoi4_core::canonical::{compare_code_units, hash_canonical, sha256_hex};
use hoi4_core::diagnostics::{Diagnostic, SourceLocation};
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_core::tool::ToolWorkspace;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// `ScanOptions` of `core/scanner.ts`, as `CoreEngine.scan` takes them (every field optional).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanOptions {
    /// Glob patterns relative to each root; [`default_patterns`] when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<Vec<String>>,
    /// Patterns to leave out; `**/.hoi4-agent/**` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore: Option<Vec<String>>,
    /// The root kinds to scan; every source root when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_kinds: Option<Vec<RootKind>>,
    /// At most the server's ceiling; the ceiling when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<u64>,
    /// At most the server's ceiling; the ceiling when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// The server's scan ceilings (`scanMaxFiles`, `scanMaxBytes`, `scanMaxFileBytes` of the
/// configuration). Set once at startup with [`configure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerScanLimits {
    pub max_files: u64,
    pub max_bytes: u64,
    pub max_file_bytes: u64,
}

impl Default for ServerScanLimits {
    fn default() -> Self {
        // DEFAULT_SCAN_MAX_FILES, DEFAULT_SCAN_MAX_BYTES and DEFAULT_SCAN_MAX_FILE_BYTES.
        ServerScanLimits { max_files: 100_000, max_bytes: 268_435_456, max_file_bytes: 67_108_864 }
    }
}

/// The files of one scan (`FileScanSnapshot`).
#[derive(Clone, Debug)]
pub struct FileScanSnapshot {
    pub workspace_id: String,
    pub revision: String,
    /// In load order, then by relative path.
    pub files: Vec<Arc<ScannedFile>>,
}

/// One definition (`SymbolRecord`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedSymbol {
    pub kind: String,
    pub id: String,
    /// Display path of its file.
    pub path: String,
    pub root_kind: RootKind,
    pub load_order: u32,
    /// Line, column and UTF-16 offset at both ends, as the TypeScript `SourceLocation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    pub metadata: Map<String, Value>,
    pub overridden: bool,
    pub source_shadowed: bool,
}

/// One reference (`ReferenceRecord`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedReference {
    pub kind: String,
    pub from: String,
    pub to_kind: String,
    pub to: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

/// A source the index could not read whole (`IndexSkippedSource`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedSource {
    pub path: String,
    pub relative_path: String,
    pub root_kind: RootKind,
    pub load_order: u32,
    pub sha256: String,
    pub reason_codes: Vec<String>,
    pub possible_symbol_kinds: Vec<String>,
}

/// A symbolic link or junction a scan did not follow (`onSkippedLink`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedLink {
    pub root_kind: RootKind,
    pub relative_path: String,
}

/// The shared index of one scan (`SymbolIndex`).
#[derive(Clone, Debug, Default)]
pub struct WorkspaceIndex {
    /// In indexing order: by load order and display path, then in each file's order.
    pub symbols: Vec<IndexedSymbol>,
    pub references: Vec<IndexedReference>,
    /// Sorted as `sortDiagnostics` sorts.
    pub diagnostics: Vec<Diagnostic>,
    /// At most 100.
    pub skipped_sources: Vec<SkippedSource>,
    pub skipped_source_count: usize,
    pub complete: bool,
    active: HashMap<(String, String), usize>,
    files: HashMap<String, Arc<ScannedFile>>,
    skipped_paths: HashSet<String>,
    skipped_possible_kinds: BTreeSet<String>,
}

impl WorkspaceIndex {
    /// `find`: the definition of the highest load order whose source is not shadowed.
    pub fn active(&self, kind: &str, id: &str) -> Option<&IndexedSymbol> {
        self.active.get(&(kind.to_string(), id.to_string())).map(|&i| &self.symbols[i])
    }

    /// `findAll(kind)`: every definition of a kind, overridden ones included, in index order.
    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a IndexedSymbol> + 'a {
        self.symbols.iter().filter(move |s| s.kind == kind)
    }

    /// `findAll(kind, id)`.
    pub fn find_all<'a>(&'a self, kind: &'a str, id: &'a str) -> impl Iterator<Item = &'a IndexedSymbol> + 'a {
        self.symbols.iter().filter(move |s| s.kind == kind && s.id == id)
    }

    /// `files.get(displayPath)`: every scanned file, skipped ones included.
    pub fn file(&self, display_path: &str) -> Option<&ScannedFile> {
        self.files.get(display_path).map(|f| f.as_ref())
    }

    /// The shared handle of a scanned file.
    pub fn file_arc(&self, display_path: &str) -> Option<&Arc<ScannedFile>> {
        self.files.get(display_path)
    }

    /// `isSourceSkipped`.
    pub fn is_source_skipped(&self, display_path: &str) -> bool {
        self.skipped_paths.contains(display_path)
    }

    /// `hasSkippedSourceForKind`.
    pub fn has_skipped_source_for_kind(&self, kind: &str) -> bool {
        self.skipped_possible_kinds.contains(kind)
    }

    /// `skippedPossibleSymbolKinds`, sorted.
    pub fn skipped_possible_symbol_kinds(&self) -> Vec<String> {
        self.skipped_possible_kinds.iter().cloned().collect()
    }

    /// `unresolvedReferences`.
    pub fn unresolved_references(&self) -> impl Iterator<Item = &IndexedReference> + '_ {
        self.references.iter().filter(|r| self.active(&r.to_kind, &r.to).is_none())
    }
}

/// A scan and its index (`ScanSnapshot`).
#[derive(Clone, Debug)]
pub struct ScanSnapshot {
    pub files: FileScanSnapshot,
    pub index: WorkspaceIndex,
    /// The index's diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// Effect names the installed game documents, when its documentation is readable.
    pub documented_effects: Option<BTreeSet<String>>,
    /// SHA-256 of that documentation file (`DocumentedCommands.sha256`).
    pub documented_effects_sha256: Option<String>,
}

/// A refused scan, with the upper-case code the TypeScript `ServiceError` has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ScanError {}

fn refuse(code: &str, message: &str) -> ScanError {
    ScanError { code: code.into(), message: message.into() }
}

// ---------------------------------------------------------------------------------------------
// Configuration and workspace fields

static LIMITS: Mutex<Option<ServerScanLimits>> = Mutex::new(None);

/// Sets the server's scan ceilings from its configuration.
pub fn configure(limits: ServerScanLimits) {
    if let Ok(mut current) = LIMITS.lock() {
        *current = Some(limits);
    }
}

fn limits() -> ServerScanLimits {
    LIMITS.lock().ok().and_then(|l| *l).unwrap_or_default()
}

/// The roots of a resolved workspace: `roots` of the TypeScript `ResolvedWorkspace`, which the
/// tool request carries among the workspace's other fields.
fn roots(workspace: &ToolWorkspace) -> Result<Vec<scanner::Root>, ScanError> {
    let Some(value) = workspace.extra.get("roots") else {
        return Err(refuse("WORKSPACE_ROOTS_MISSING", "The resolved workspace carries no roots to scan"));
    };
    serde_json::from_value(value.clone()).map_err(|e| refuse("WORKSPACE_ROOTS_MISSING", &format!("The resolved workspace's roots are out of shape: {e}")))
}

fn configured_roots(workspace: &ToolWorkspace, name: &str, default: &[&str]) -> Vec<String> {
    workspace
        .extra
        .get("registration")
        .and_then(|r| r.get("roots"))
        .and_then(|r| r.get(name))
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_else(|| default.iter().map(|s| s.to_string()).collect())
}

fn under(roots: &[String], glob: &str) -> Vec<String> {
    roots
        .iter()
        .map(|root| {
            let root = root.replace('\\', "/");
            let root = root.strip_suffix('/').unwrap_or(&root);
            format!("{root}/{glob}")
        })
        .collect()
}

/// `defaultPatterns`: the glob patterns of the shared scan, from the workspace's configured roots.
pub fn default_patterns(workspace: &ToolWorkspace) -> Vec<String> {
    let focus = configured_roots(workspace, "focus", &["common/national_focus"]);
    let scripted_gui = configured_roots(workspace, "scriptedGui", &["common/scripted_guis"]);
    let states = configured_roots(workspace, "states", &["history/states"]);
    let map = configured_roots(workspace, "map", &["map"]);
    let interface = configured_roots(workspace, "interface", &["interface"]);
    let gfx = configured_roots(workspace, "gfx", &["gfx"]);
    let localisation = configured_roots(workspace, "localisation", &["localisation", "localisation_synced"]);
    let mut all: Vec<String> = Vec::new();
    all.extend(under(&focus, "**/*.txt"));
    all.extend(under(&focus, "**/*.focus-plan.json"));
    all.push("common/continuous_focus/**/*.txt".into());
    all.extend(under(&scripted_gui, "**/*.txt"));
    for fixed in [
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
    ] {
        all.push(fixed.into());
    }
    all.extend(under(&states, "**/*.txt"));
    all.extend(under(&map, "**/*.map"));
    all.extend(under(&map, "**/*.csv"));
    all.extend(under(&map, "**/strategicregions/**/*.txt"));
    all.extend(under(&map, "**/supply_nodes.txt"));
    all.extend(under(&map, "**/railways.txt"));
    all.extend(under(&interface, "**/*.{gui,gfx}"));
    all.extend(under(&gfx, "**/*.gfx"));
    all.extend(under(&localisation, "english/**/*.{yml,yaml}"));
    all.extend(under(&localisation, "*.{yml,yaml}"));
    let mut seen = HashSet::new();
    let mut unique: Vec<String> = all.into_iter().filter(|p| seen.insert(p.clone())).collect();
    unique.sort_by(|a, b| compare_code_units(a, b));
    unique
}

/// `documentedCommandNames`: the `## name` headings of an installed documentation file.
pub fn documented_command_names(markdown: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for line in markdown.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let Some(rest) = line.strip_prefix("## ") else { continue };
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')).unwrap_or(rest.len());
        let (name, tail) = rest.split_at(end);
        let starts_well = name.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_');
        if starts_well && tail.chars().all(|c| c == ' ' || c == '\t') {
            names.insert(name.to_string());
        }
    }
    names
}

/// `installedEffectCommands`.
fn documented_effects(workspace: &ToolWorkspace) -> Option<(BTreeSet<String>, String)> {
    let game = workspace.game_root.as_ref()?;
    let path = std::path::Path::new(game).join("documentation").join("effects_documentation.md");
    let bytes = std::fs::read(path).ok()?;
    let names = documented_command_names(&String::from_utf8_lossy(&bytes));
    if names.is_empty() { None } else { Some((names, sha256_hex(&bytes))) }
}

// ---------------------------------------------------------------------------------------------
// The cache

const SCAN_CACHE_ENTRIES_PER_WORKSPACE: usize = 4;

#[derive(Clone)]
enum Cached {
    Files(Arc<FileScanSnapshot>),
    Full(Arc<ScanSnapshot>),
}

impl Cached {
    fn bytes(&self) -> u64 {
        let files = match self {
            Cached::Files(s) => &s.files,
            Cached::Full(s) => &s.files.files,
        };
        files.iter().map(|f| f.size).sum()
    }
}

#[derive(Default)]
struct Cache {
    generations: HashMap<String, u64>,
    /// In insertion order; the key is `<workspace>:<generation>:<request>:<revision>`.
    entries: Vec<(String, String, Cached)>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn with_cache<T>(action: impl FnOnce(&mut Cache) -> T) -> T {
    let mut guard = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    action(guard.get_or_insert_with(Cache::default))
}

/// A new generation for a workspace: every cached snapshot of it is dropped (`invalidate`).
pub fn invalidate(workspace_id: &str) {
    with_cache(|cache| {
        *cache.generations.entry(workspace_id.to_string()).or_insert(0) += 1;
        let prefix = format!("{workspace_id}:");
        cache.entries.retain(|(key, _, _)| !key.starts_with(&prefix));
    });
}

/// The workspace's cache generation (`generation`), for domain caches derived from a snapshot.
pub fn generation(workspace_id: &str) -> u64 {
    with_cache(|cache| cache.generations.get(workspace_id).copied().unwrap_or(0))
}

/// Drops completed snapshots and retained sources without changing generations
/// (`releaseScanCaches`).
pub fn release_scan_caches() {
    with_cache(|cache| cache.entries.clear());
    scanner::clear_source_cache();
}

fn retain(workspace_id: &str, generation: u64, request_key: &str, cache_key: String, revision: String, snapshot: Cached) {
    let limit = limits().max_bytes.saturating_mul(2);
    with_cache(|cache| {
        if cache.generations.get(workspace_id).copied().unwrap_or(0) != generation {
            return;
        }
        let request_prefix = format!("{request_key}:");
        let workspace_prefix = format!("{workspace_id}:");
        let generation_prefix = format!("{workspace_id}:{generation}:");
        cache.entries.retain(|(key, _, _)| !(key.starts_with(&request_prefix) || (key.starts_with(&workspace_prefix) && !key.starts_with(&generation_prefix))));
        cache.entries.push((cache_key.clone(), revision, snapshot));
        let ours: Vec<String> = cache.entries.iter().filter(|(k, _, _)| k.starts_with(&workspace_prefix)).map(|(k, _, _)| k.clone()).collect();
        if ours.len() > SCAN_CACHE_ENTRIES_PER_WORKSPACE {
            let drop: HashSet<&String> = ours[..ours.len() - SCAN_CACHE_ENTRIES_PER_WORKSPACE].iter().collect();
            cache.entries.retain(|(k, _, _)| !drop.contains(k));
        }
        let mut total: u64 = cache.entries.iter().map(|(_, _, s)| s.bytes()).sum();
        let mut i = 0;
        while i < cache.entries.len() && total > limit {
            if cache.entries[i].0 == cache_key {
                i += 1;
                continue;
            }
            total -= cache.entries[i].2.bytes();
            cache.entries.remove(i);
        }
    });
}

fn lookup(cache_key: &str) -> Option<Cached> {
    with_cache(|cache| {
        let position = cache.entries.iter().position(|(k, _, _)| k == cache_key)?;
        let entry = cache.entries.remove(position);
        let found = entry.2.clone();
        cache.entries.push(entry);
        Some(found)
    })
}

// ---------------------------------------------------------------------------------------------
// Scans

/// `revision`: the canonical hash of every file's identity in the scan.
fn revision(files: &[Arc<ScannedFile>]) -> String {
    let list: Vec<Value> = files
        .iter()
        .map(|f| {
            json!({
                "absolutePath": f.absolute_path,
                "displayPath": f.display_path,
                "relativePath": f.relative_path,
                "rootKind": f.root_kind,
                "loadOrder": f.load_order,
                "shadowedBy": f.shadowed_by,
                "sha256": f.sha256,
            })
        })
        .collect();
    hash_canonical(&Value::Array(list))
}

fn sorted(list: &[String]) -> Vec<String> {
    // `Array.prototype.sort` without a comparator orders by UTF-16 code units.
    let mut list = list.to_vec();
    list.sort_by(|a, b| compare_code_units(a, b));
    list
}

struct Prepared {
    roots: Vec<scanner::Root>,
    patterns: Vec<String>,
    ignore: Option<Vec<String>>,
    generation: u64,
    request_key: String,
    max_files: u64,
    max_bytes: u64,
}

fn prepare(workspace: &ToolWorkspace, options: &ScanOptions, with_index: bool) -> Result<Prepared, ScanError> {
    let roots = roots(workspace)?;
    let patterns = options.patterns.clone().unwrap_or_else(|| default_patterns(workspace));
    let server = limits();
    let generation = generation(&workspace.id);
    let mut root_kinds: Vec<String> =
        options.root_kinds.iter().flatten().map(|k| serde_json::to_value(k).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()).collect();
    root_kinds.sort_by(|a, b| compare_code_units(a, b));
    let max_files = options.max_files.unwrap_or(server.max_files);
    let max_bytes = options.max_bytes.unwrap_or(server.max_bytes);
    let mut request = json!({
        "patterns": sorted(&patterns),
        "ignore": sorted(options.ignore.as_deref().unwrap_or(&[])),
        "rootKinds": root_kinds,
        "maxFiles": max_files,
        "maxBytes": max_bytes,
        "workspaceIdentity": workspace.workspace_identity,
    });
    if !with_index {
        request["index"] = json!(false);
    }
    let request_key = format!("{}:{generation}:{}", workspace.id, hash_canonical(&request));
    Ok(Prepared { roots, patterns, ignore: options.ignore.clone(), generation, request_key, max_files, max_bytes })
}

const DEFAULT_IGNORE: &str = "**/.hoi4-agent/**";

fn run_scan(prepared: &Prepared, root_kinds: Option<&[RootKind]>) -> Result<scanner::Scanned, ScanError> {
    let default_ignore = [DEFAULT_IGNORE.to_string()];
    let request = scanner::Request {
        patterns: &prepared.patterns,
        ignore: prepared.ignore.as_deref().unwrap_or(&default_ignore),
        root_kinds,
        max_files: prepared.max_files,
        max_bytes: prepared.max_bytes,
    };
    scanner::scan(&prepared.roots, &request, &limits())
}

/// [`scan_files`] with the symbolic links and junctions the walk passed over.
pub fn scan_files_with_links(workspace: &ToolWorkspace, options: &ScanOptions) -> Result<(Arc<FileScanSnapshot>, Vec<SkippedLink>), ScanError> {
    let prepared = prepare(workspace, options, false)?;
    let scanned = run_scan(&prepared, options.root_kinds.as_deref())?;
    let revision = revision(&scanned.files);
    let cache_key = format!("{}:{revision}", prepared.request_key);
    if let Some(Cached::Files(found)) = lookup(&cache_key) {
        return Ok((found, scanned.skipped_links));
    }
    let snapshot = Arc::new(FileScanSnapshot { workspace_id: workspace.id.clone(), revision: revision.clone(), files: scanned.files });
    retain(&workspace.id, prepared.generation, &prepared.request_key, cache_key, revision, Cached::Files(snapshot.clone()));
    Ok((snapshot, scanned.skipped_links))
}

/// `CoreEngine.scanFiles`: the files of one scan, without the symbol index.
pub fn scan_files(workspace: &ToolWorkspace, options: &ScanOptions) -> Result<Arc<FileScanSnapshot>, ScanError> {
    scan_files_with_links(workspace, options).map(|(snapshot, _)| snapshot)
}

fn snapshot_of(workspace: &ToolWorkspace, files: FileScanSnapshot) -> Result<ScanSnapshot, ScanError> {
    let index = index::build(&files.files)?;
    let documented = documented_effects(workspace);
    Ok(ScanSnapshot {
        diagnostics: index.diagnostics.clone(),
        files,
        index,
        documented_effects: documented.as_ref().map(|(names, _)| names.clone()),
        documented_effects_sha256: documented.map(|(_, sha)| sha),
    })
}

/// `CoreEngine.scan`: the files and the shared index.
pub fn scan(workspace: &ToolWorkspace, options: &ScanOptions) -> Result<Arc<ScanSnapshot>, ScanError> {
    let prepared = prepare(workspace, options, true)?;
    let scanned = run_scan(&prepared, options.root_kinds.as_deref())?;
    let revision = revision(&scanned.files);
    let cache_key = format!("{}:{revision}", prepared.request_key);
    if let Some(Cached::Full(found)) = lookup(&cache_key) {
        return Ok(found);
    }
    let files = FileScanSnapshot { workspace_id: workspace.id.clone(), revision: revision.clone(), files: scanned.files };
    let snapshot = Arc::new(snapshot_of(workspace, files)?);
    retain(&workspace.id, prepared.generation, &prepared.request_key, cache_key, revision, Cached::Full(snapshot.clone()));
    Ok(snapshot)
}

/// The index of files the caller supplies, such as a scan with proposed rewrites overlaid
/// (`indexFiles` of the TypeScript engine). The files are kept as given, shadowing included, in
/// load order and then by relative path; nothing is cached.
pub fn scan_from_files(workspace: &ToolWorkspace, files: Vec<Arc<ScannedFile>>, options: &ScanOptions) -> Result<Arc<ScanSnapshot>, ScanError> {
    let _ = options;
    let mut files = files;
    files.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| compare_code_units(&a.relative_path, &b.relative_path)));
    let revision = revision(&files);
    let files = FileScanSnapshot { workspace_id: workspace.id.clone(), revision, files };
    Ok(Arc::new(snapshot_of(workspace, files)?))
}

#[cfg(test)]
mod tests;
