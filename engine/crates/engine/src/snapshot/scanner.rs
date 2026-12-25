//! The workspace scanner: which files every root contributes, read and checked.
//!
//! Ported from this repository's `src/hoi4_agent_tools/core/scanner.ts` (`WorkspaceScanner.scan`,
//! `prepareSource`, `verifySource`, `readBoundedFile`, `hiddenByReplacePath`, `rootLabel`) and
//! `core/workspace.ts` (`isWithin`) at commit `b55a8aad`.
//!
//! Every file is opened through its canonical path, which must lie inside its root, and is read
//! only while its identity (device or volume, file number, size and both change times) stays the
//! one it had when it was opened; a file that changes while it is read refuses the scan with
//! `SCAN_SOURCE_CHANGED`. Symbolic links and junctions are never followed (see [`super::glob`]).
//! An unchanged installed-game file keeps its bytes between scans (the TypeScript source cache).
//!
//! Not carried over: the game-build manifest of ADR 0087 (`ServerStateGameManifests`) and the
//! in-memory game inventory, which only save the walk of an unchanged game folder.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_os::{FileIdentity, file_identity};
use rayon::prelude::*;
use serde::Deserialize;

use super::glob;
use super::{ScanError, ServerScanLimits, SkippedLink};

/// One root of a resolved workspace (`ResolvedRoot` in `core/workspace.ts`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Root {
    pub(crate) kind: RootKind,
    pub(crate) path: String,
    pub(crate) load_order: u32,
    #[serde(default)]
    pub(crate) replace_paths: Vec<String>,
    #[serde(default)]
    pub(crate) label: Option<String>,
}

fn error(code: &str, message: &str) -> ScanError {
    ScanError { code: code.to_string(), message: message.to_string() }
}

fn io_error(error: std::io::Error) -> ScanError {
    ScanError { code: "SCAN_IO_FAILED".into(), message: format!("A source could not be read: {}", error.kind()) }
}

fn kind_name(kind: RootKind) -> &'static str {
    match kind {
        RootKind::Mod => "mod",
        RootKind::Game => "game",
        RootKind::Dlc => "dlc",
        RootKind::Dependency => "dependency",
        RootKind::Artifact => "artifact",
        RootKind::Cache => "cache",
        RootKind::Fixture => "fixture",
    }
}

/// `rootLabel`: the prefix of a file's display path.
pub(crate) fn root_label(root: &Root) -> String {
    match (root.kind, &root.label) {
        (RootKind::Dlc, Some(label)) => label.clone(),
        (RootKind::Dependency, _) => format!("dependency-{}", root.load_order),
        (kind, _) => kind_name(kind).to_string(),
    }
}

/// `normalizeRelative`.
fn normalize_relative(value: &str) -> String {
    let value = value.replace('\\', "/");
    value.strip_prefix("./").map(str::to_string).unwrap_or(value)
}

/// `hiddenByReplacePath`: a later mod or dependency root replaces the folder, subfolders included.
pub(crate) fn hidden_by_replace_path(roots: &[Root], root: &Root, relative: &str) -> bool {
    if matches!(root.kind, RootKind::Mod | RootKind::Artifact | RootKind::Cache) {
        return false;
    }
    let candidate = normalize_relative(relative);
    roots.iter().filter(|owner| matches!(owner.kind, RootKind::Mod | RootKind::Dependency) && owner.load_order > root.load_order).any(|owner| {
        owner.replace_paths.iter().any(|replace| {
            let normalized = normalize_relative(replace);
            let normalized = normalized.strip_suffix('/').unwrap_or(&normalized);
            candidate == normalized || candidate.strip_prefix(normalized).is_some_and(|rest| rest.starts_with('/'))
        })
    })
}

/// A canonical path without the Windows `\\?\` prefix, as Node's `realpath` gives it.
pub(crate) fn canonical(path: &Path) -> std::io::Result<String> {
    let resolved = std::fs::canonicalize(path)?;
    let text = resolved.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return Ok(format!(r"\\{rest}"));
    }
    Ok(text.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(text))
}

/// `isWithin`: `candidate` is `root` or below it. Windows compares without case, as
/// `path.win32.relative` does.
pub(crate) fn is_within(root: &str, candidate: &str) -> bool {
    let fold = |s: &str| if cfg!(windows) { s.replace('/', "\\").to_lowercase() } else { s.to_string() };
    let separator = if cfg!(windows) { '\\' } else { '/' };
    let root = fold(root);
    let candidate = fold(candidate);
    let root = if root.len() > 1 && root.ends_with(separator) && !root.ends_with(&format!(":{separator}")) { root[..root.len() - 1].to_string() } else { root };
    if candidate == root {
        return true;
    }
    let with_separator = if root.ends_with(separator) { root.clone() } else { format!("{root}{separator}") };
    candidate.starts_with(&with_separator)
}

/// `path.join(root, relative)` on this platform.
pub(crate) fn join_path(root: &str, relative: &str) -> String {
    if cfg!(windows) {
        let relative = relative.replace('/', "\\");
        if root.ends_with('\\') || root.ends_with('/') { format!("{root}{relative}") } else { format!("{root}\\{relative}") }
    } else if root.ends_with('/') {
        format!("{root}{relative}")
    } else {
        format!("{root}/{relative}")
    }
}

/// An open source and the identity it had when it was opened.
struct Prepared {
    relative: String,
    absolute: String,
    canonical: String,
    file: File,
    identity: FileIdentity,
    modified_ms: u64,
}

fn modified_ms(file: &File) -> u64 {
    file.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

fn escape(relative: &str) -> ScanError {
    let _ = relative;
    error("SCAN_ROOT_ESCAPE", "Source path resolves outside its authorized root")
}

/// `verifySource`: the canonical path still lies in the root and names the same file.
fn verify(root_path: &str, prepared: &Prepared) -> Result<(), ScanError> {
    let resolved = canonical(Path::new(&prepared.absolute)).map_err(io_error)?;
    if !is_within(root_path, &resolved) {
        return Err(escape(&prepared.relative));
    }
    let current = File::open(&resolved).and_then(|f| file_identity(&f)).map_err(io_error)?;
    if current != prepared.identity {
        return Err(error("SCAN_SOURCE_CHANGED", "Source changed while it was being scanned; retry a focused query"));
    }
    Ok(())
}

/// `prepareSource`.
fn prepare(root_path: &str, relative: &str) -> Result<Prepared, ScanError> {
    let absolute = join_path(root_path, relative);
    let canonical_path = canonical(Path::new(&absolute)).map_err(io_error)?;
    if !is_within(root_path, &canonical_path) {
        return Err(escape(relative));
    }
    let file = File::open(&canonical_path).map_err(io_error)?;
    let identity = file_identity(&file).map_err(io_error)?;
    let modified_ms = modified_ms(&file);
    let prepared = Prepared { relative: relative.to_string(), absolute, canonical: canonical_path, file, identity, modified_ms };
    verify(root_path, &prepared)?;
    Ok(prepared)
}

/// `readBoundedFile`: at most `size` bytes; a file that grew or shrank refuses the scan.
fn read_bounded(prepared: &mut Prepared, size: u64) -> Result<Vec<u8>, ScanError> {
    let mut bytes = Vec::with_capacity(size as usize);
    (&mut prepared.file).take(size + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > size {
        return Err(error("SCAN_SOURCE_CHANGED", "Source grew while it was being scanned; retry a focused query"));
    }
    if bytes.len() as u64 != size {
        return Err(error("SCAN_SOURCE_CHANGED", "Source changed while it was being scanned; retry a focused query"));
    }
    Ok(bytes)
}

/// A read file, and the retained one it was taken from when its bytes did not change.
type ReadSource = (ScannedFile, Option<Arc<ScannedFile>>);

/// An installed-game file kept between scans while its identity stays the same.
struct Retained {
    identity: FileIdentity,
    file: Arc<ScannedFile>,
    stamp: u64,
}

#[derive(Default)]
struct SourceCache {
    entries: HashMap<String, Retained>,
    bytes: u64,
    stamp: u64,
}

const SOURCE_CACHE_MAX_ENTRIES: usize = 16_384;

static SOURCE_CACHE: Mutex<Option<SourceCache>> = Mutex::new(None);

fn cache_key(path: &str) -> String {
    if cfg!(windows) { path.to_lowercase() } else { path.to_string() }
}

/// Drops every retained source (`WorkspaceScanner.clearCaches`).
pub(crate) fn clear_source_cache() {
    if let Ok(mut cache) = SOURCE_CACHE.lock() {
        *cache = None;
    }
}

fn retained(key: &str, identity: &FileIdentity) -> Option<Arc<ScannedFile>> {
    let mut guard = SOURCE_CACHE.lock().ok()?;
    let cache = guard.as_mut()?;
    cache.stamp += 1;
    let stamp = cache.stamp;
    let entry = cache.entries.get_mut(key)?;
    if entry.identity != *identity {
        return None;
    }
    entry.stamp = stamp;
    Some(entry.file.clone())
}

fn retain(key: String, identity: FileIdentity, file: Arc<ScannedFile>, max_bytes: u64) {
    let Ok(mut guard) = SOURCE_CACHE.lock() else { return };
    let cache = guard.get_or_insert_with(SourceCache::default);
    if let Some(previous) = cache.entries.remove(&key) {
        cache.bytes -= previous.file.bytes.len() as u64;
    }
    let size = file.bytes.len() as u64;
    if size > max_bytes {
        return;
    }
    cache.stamp += 1;
    let stamp = cache.stamp;
    cache.entries.insert(key, Retained { identity, file, stamp });
    cache.bytes += size;
    if cache.bytes > max_bytes || cache.entries.len() > SOURCE_CACHE_MAX_ENTRIES {
        let mut order: Vec<(u64, String)> = cache.entries.iter().map(|(k, v)| (v.stamp, k.clone())).collect();
        order.sort();
        for (_, key) in order {
            if cache.bytes <= max_bytes && cache.entries.len() <= SOURCE_CACHE_MAX_ENTRIES {
                break;
            }
            if let Some(old) = cache.entries.remove(&key) {
                cache.bytes -= old.file.bytes.len() as u64;
            }
        }
    }
}

/// What the scan of the selected roots found.
pub(crate) struct Scanned {
    pub(crate) files: Vec<Arc<ScannedFile>>,
    pub(crate) skipped_links: Vec<SkippedLink>,
}

/// The options the scanner reads, with the request's limits already resolved.
pub(crate) struct Request<'a> {
    pub(crate) patterns: &'a [String],
    pub(crate) ignore: &'a [String],
    pub(crate) root_kinds: Option<&'a [RootKind]>,
    pub(crate) max_files: u64,
    pub(crate) max_bytes: u64,
}

/// `WorkspaceScanner.scan`.
pub(crate) fn scan(roots: &[Root], request: &Request<'_>, server: &ServerScanLimits) -> Result<Scanned, ScanError> {
    let (max_files, max_bytes) = (request.max_files, request.max_bytes);
    if max_files < 1 || max_files > server.max_files || max_bytes < 1 || max_bytes > server.max_bytes {
        return Err(error("SCAN_LIMIT_EXCEEDS_POLICY", "Requested scan limits exceed the configured server ceiling"));
    }
    let source_cache_max = server.max_bytes.clamp(1, 134_217_728);
    let mut selected: Vec<&Root> = roots
        .iter()
        .filter(|root| {
            matches!(root.kind, RootKind::Game | RootKind::Dlc | RootKind::Dependency | RootKind::Mod | RootKind::Fixture)
                && request.root_kinds.is_none_or(|kinds| kinds.contains(&root.kind))
        })
        .collect();
    selected.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| compare_code_units(&a.path, &b.path)));
    let mut result: Vec<ScannedFile> = Vec::new();
    let mut reused: Vec<Option<Arc<ScannedFile>>> = Vec::new();
    let mut skipped_links = Vec::new();
    let mut total_bytes = 0u64;
    let mut enumerated = 0u64;
    for root in selected {
        let walk = glob::iterate_files(request.patterns, request.ignore, Path::new(&root.path))?;
        skipped_links.extend(walk.skipped_links.into_iter().map(|relative_path| SkippedLink { root_kind: root.kind, relative_path }));
        let mut relatives = Vec::new();
        for relative in walk.files {
            enumerated += 1;
            if enumerated > max_files {
                return Err(error("SCAN_FILE_LIMIT", "Scan exceeds the configured file limit"));
            }
            let relative = normalize_relative(&relative);
            if hidden_by_replace_path(roots, root, &relative) {
                continue;
            }
            relatives.push(relative);
        }
        let prepared: Vec<Result<Prepared, ScanError>> = relatives.par_iter().map(|relative| prepare(&root.path, relative)).collect();
        let mut opened = Vec::with_capacity(prepared.len());
        for source in prepared {
            opened.push(source?);
        }
        let mut readable = Vec::with_capacity(opened.len());
        for source in opened {
            let is_file = source.file.metadata().map(|m| m.is_file()).unwrap_or(false);
            if !is_file {
                continue;
            }
            let size = source.identity.size;
            if size > max_bytes.saturating_sub(total_bytes) || size > server.max_file_bytes {
                return Err(error("SCAN_BYTE_LIMIT", "Scan exceeds the configured byte limit"));
            }
            total_bytes += size;
            readable.push(source);
        }
        let installed = matches!(root.kind, RootKind::Game | RootKind::Dlc);
        let label = root_label(root);
        let reads: Vec<Result<ReadSource, ScanError>> = readable
            .into_par_iter()
            .map(|mut source| {
                let key = cache_key(&source.absolute);
                let display_path = format!("{label}:{}", source.relative);
                if installed && let Some(kept) = retained(&key, &source.identity) {
                    verify(&root.path, &source)?;
                    let same = kept.absolute_path == source.absolute
                        && kept.display_path == display_path
                        && kept.relative_path == source.relative
                        && kept.root_kind == root.kind
                        && kept.load_order == root.load_order;
                    if same {
                        let shell = ScannedFile { bytes: Vec::new(), ..(*kept).clone_without_bytes() };
                        return Ok((shell, Some(kept)));
                    }
                }
                let size = source.identity.size;
                let bytes = read_bounded(&mut source, size)?;
                verify(&root.path, &source)?;
                let sha256 = sha256_hex(&bytes);
                let file = ScannedFile {
                    absolute_path: source.absolute.clone(),
                    display_path,
                    relative_path: source.relative.clone(),
                    root_kind: root.kind,
                    load_order: root.load_order,
                    size: bytes.len() as u64,
                    modified_ms: source.modified_ms,
                    sha256,
                    bytes,
                    shadowed_by: None,
                };
                let _ = &source.canonical;
                if installed {
                    let shared = Arc::new(file);
                    retain(key, source.identity, shared.clone(), source_cache_max);
                    let shell = ScannedFile { bytes: Vec::new(), ..shared.clone_without_bytes() };
                    return Ok((shell, Some(shared)));
                }
                Ok((file, None))
            })
            .collect();
        for read in reads {
            let (file, shared) = read?;
            result.push(file);
            reused.push(shared);
        }
    }
    // Sort by load order and relative path, then mark every file another root overrides.
    let mut order: Vec<usize> = (0..result.len()).collect();
    order
        .sort_by(|&a, &b| result[a].load_order.cmp(&result[b].load_order).then_with(|| compare_code_units(&result[a].relative_path, &result[b].relative_path)));
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();
    for &i in &order {
        let key = result[i].relative_path.to_lowercase();
        let entry = groups.entry(key.clone()).or_default();
        if entry.is_empty() {
            group_order.push(key);
        }
        entry.push(i);
    }
    for key in group_order {
        let Some(group) = groups.get_mut(&key) else { continue };
        if group.len() < 2 {
            continue;
        }
        group.sort_by(|&a, &b| {
            result[b].load_order.cmp(&result[a].load_order).then_with(|| compare_code_units(&result[a].display_path, &result[b].display_path))
        });
        let active = result[group[0]].display_path.clone();
        for &shadowed in &group[1..] {
            result[shadowed].shadowed_by = Some(active.clone());
        }
    }
    let mut slots: Vec<Option<(ScannedFile, Option<Arc<ScannedFile>>)>> = result.into_iter().zip(reused).map(Some).collect();
    let files = order
        .into_iter()
        .filter_map(|i| slots[i].take())
        .map(|(shell, shared)| match shared {
            Some(shared) if shared.shadowed_by == shell.shadowed_by => shared,
            Some(shared) => Arc::new(ScannedFile { shadowed_by: shell.shadowed_by, ..(*shared).clone() }),
            None => Arc::new(shell),
        })
        .collect();
    Ok(Scanned { files, skipped_links })
}

trait CloneWithoutBytes {
    fn clone_without_bytes(&self) -> ScannedFile;
}

impl CloneWithoutBytes for ScannedFile {
    fn clone_without_bytes(&self) -> ScannedFile {
        ScannedFile {
            absolute_path: self.absolute_path.clone(),
            display_path: self.display_path.clone(),
            relative_path: self.relative_path.clone(),
            root_kind: self.root_kind,
            load_order: self.load_order,
            size: self.size,
            modified_ms: self.modified_ms,
            sha256: self.sha256.clone(),
            bytes: Vec::new(),
            shadowed_by: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(kind: RootKind, load_order: u32, replace: &[&str]) -> Root {
        Root { kind, path: String::new(), load_order, replace_paths: replace.iter().map(|s| s.to_string()).collect(), label: None }
    }

    #[test]
    fn replace_paths_hide_earlier_roots_and_their_subfolders() {
        let roots = [root(RootKind::Game, 0, &[]), root(RootKind::Dlc, 1, &[]), root(RootKind::Mod, 10, &["common/ideas/", "./events"])];
        assert!(hidden_by_replace_path(&roots, &roots[0], "common/ideas/a.txt"));
        assert!(hidden_by_replace_path(&roots, &roots[1], "common/ideas/sub/a.txt"));
        assert!(hidden_by_replace_path(&roots, &roots[0], "events/a.txt"));
        assert!(!hidden_by_replace_path(&roots, &roots[0], "common/ideas_extra/a.txt"));
        assert!(!hidden_by_replace_path(&roots, &roots[2], "common/ideas/a.txt"));
    }

    #[test]
    fn labels_name_dlc_folders_and_dependencies_by_load_order() {
        let mut dlc = root(RootKind::Dlc, 3, &[]);
        dlc.label = Some("dlc001_x".into());
        assert_eq!(root_label(&dlc), "dlc001_x");
        assert_eq!(root_label(&root(RootKind::Dependency, 2, &[])), "dependency-2");
        assert_eq!(root_label(&root(RootKind::Game, 0, &[])), "game");
    }

    #[test]
    fn containment_compares_whole_path_parts() {
        let sep = if cfg!(windows) { "\\" } else { "/" };
        let root = format!("{sep}m{sep}mod");
        assert!(is_within(&root, &format!("{root}{sep}a.txt")));
        assert!(is_within(&root, &root));
        assert!(!is_within(&root, &format!("{sep}m{sep}mod2{sep}a.txt")));
        assert!(!is_within(&root, &format!("{sep}m{sep}a.txt")));
    }
}
