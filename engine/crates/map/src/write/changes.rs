//! The changes a map plan collects, and the index they give.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`MutableChange`, `addChange`,
//! `proposedChanges`, `syntheticFile`, `indexWithProposedChanges`, `currentIndex`,
//! `removalContent`, `normalizeRelative`, `findActiveFile`), commit `b55a8aad`.

use std::collections::{BTreeMap, BTreeSet};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::diagnostics::Diagnostic;
use hoi4_core::files::{RootKind, ScannedFile};
use serde::Serialize;

use crate::model::{MapError, MapIndex};

/// `normalizeRelative`: forward slashes, no leading `./`, lower case.
pub fn normalize_relative(value: &str) -> String {
    let slashed = value.replace('\\', "/");
    slashed.strip_prefix("./").unwrap_or(&slashed).to_lowercase()
}

/// `MutableChange`.
#[derive(Clone, Debug)]
pub struct Change {
    pub relative_path: String,
    /// The new bytes, or `None` for a removal.
    pub content: Option<Vec<u8>>,
    pub operation_ids: BTreeSet<String>,
    pub media_type: String,
}

/// `ProposedFileChange`: a change as the plan reports it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedChange {
    pub relative_path: String,
    #[serde(skip)]
    pub content: Option<Vec<u8>>,
    pub operation_ids: Vec<String>,
    pub media_type: String,
}

/// The changes of one plan, keyed by normalized path, with the diagnostics an operation raises
/// while it applies (`diagnosticsByPlan`) and the folders a new world replaces
/// (`replacedRootsByPlan`).
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub files: BTreeMap<String, Change>,
    pub pending_diagnostics: Vec<Diagnostic>,
    pub replaced_roots: Vec<String>,
}

impl Changes {
    /// `addChange`.
    pub fn add(&mut self, relative_path: &str, content: Option<Vec<u8>>, operation_id: &str, media_type: &str) {
        let key = normalize_relative(relative_path);
        match self.files.get_mut(&key) {
            None => {
                self.files.insert(
                    key,
                    Change {
                        relative_path: relative_path.replace('\\', "/"),
                        content,
                        operation_ids: BTreeSet::from([operation_id.to_string()]),
                        media_type: media_type.to_string(),
                    },
                );
            }
            Some(current) => {
                current.content = content;
                current.operation_ids.insert(operation_id.to_string());
                current.media_type = media_type.to_string();
            }
        }
    }

    /// `addChange` of a text file.
    pub fn add_text(&mut self, relative_path: &str, content: Vec<u8>, operation_id: &str) {
        self.add(relative_path, Some(content), operation_id, "text/plain");
    }

    /// `proposedChanges`: sorted by path in code-unit order, operation ids sorted too.
    pub fn proposed(&self) -> Vec<ProposedChange> {
        let mut out: Vec<ProposedChange> = self
            .files
            .values()
            .map(|change| {
                let mut operation_ids: Vec<String> = change.operation_ids.iter().cloned().collect();
                operation_ids.sort_by(|a, b| compare_code_units(a, b));
                ProposedChange {
                    relative_path: change.relative_path.clone(),
                    content: change.content.clone(),
                    operation_ids,
                    media_type: change.media_type.clone(),
                }
            })
            .collect();
        out.sort_by(|a, b| compare_code_units(&a.relative_path, &b.relative_path));
        out
    }

    /// The new bytes of a path this plan changes: `Some(None)` for a removal.
    pub fn content_of(&self, relative_path: &str) -> Option<Option<&[u8]>> {
        self.files.get(&normalize_relative(relative_path)).map(|c| c.content.as_deref())
    }
}

/// `syntheticFile`: a proposed file as the index reads it.
fn synthetic_file(relative_path: &str, bytes: &[u8], load_order: u32) -> ScannedFile {
    ScannedFile {
        absolute_path: format!("virtual://{relative_path}"),
        display_path: format!("mod:{relative_path}"),
        relative_path: relative_path.to_string(),
        root_kind: RootKind::Mod,
        load_order,
        size: bytes.len() as u64,
        modified_ms: 0,
        sha256: sha256_hex(bytes),
        bytes: bytes.to_vec(),
        shadowed_by: None,
    }
}

fn posix_dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(at) => &path[..at],
        None => ".",
    }
}

/// `indexWithProposedChanges`: the base files with every proposed change in place. A change
/// replaces the mod file of its path and shadows lower layers; a replaced root drops every
/// lower-layer file directly inside it.
pub fn index_with_proposed_changes(base: &MapIndex, changes: &[ProposedChange], replaced_roots: &[String]) -> Result<MapIndex, MapError> {
    let load_order = base.files.iter().map(|f| f.load_order).max().unwrap_or(0) + 1;
    let by_path: BTreeSet<String> = changes.iter().map(|c| normalize_relative(&c.relative_path)).collect();
    let replaced: Vec<String> = replaced_roots.iter().map(|root| normalize_relative(root).trim_end_matches('/').to_string()).collect();
    let mut files: Vec<ScannedFile> = base
        .files
        .iter()
        .filter(|file| {
            let normalized = normalize_relative(&file.relative_path);
            !(file.root_kind == RootKind::Mod && by_path.contains(&normalized))
                && !(file.root_kind != RootKind::Mod && replaced.iter().any(|root| posix_dirname(&normalized) == root))
        })
        .cloned()
        .collect();
    for change in changes {
        if let Some(content) = &change.content {
            files.push(synthetic_file(&change.relative_path, content, load_order));
        }
    }
    MapIndex::build(files, base.roots.clone())
}

/// `currentIndex`: the base index with every change made so far.
pub fn current_index(base: &MapIndex, changes: &Changes) -> Result<MapIndex, MapError> {
    if changes.files.is_empty() && changes.replaced_roots.is_empty() {
        return MapIndex::build(base.files.clone(), base.roots.clone());
    }
    index_with_proposed_changes(base, &changes.proposed(), &changes.replaced_roots)
}

/// The active file of a display path.
pub fn file_by_display<'a>(index: &'a MapIndex, display_path: &str) -> Result<&'a ScannedFile, MapError> {
    index
        .files
        .iter()
        .find(|f| f.display_path == display_path)
        .ok_or_else(|| MapError::plain("MAP_FILE_MISSING", format!("Required map file is missing: {display_path}")))
}

/// `findActiveFile`: an active file by relative path; a `map/` path also looks in the map roots.
pub fn find_active_file<'a>(index: &'a MapIndex, relative_path: &str) -> Result<&'a ScannedFile, MapError> {
    let normalized = normalize_relative(relative_path);
    let mut found = index.active_file(&normalized);
    if found.is_none()
        && let Some(filename) = normalized.strip_prefix("map/")
    {
        found = index.roots.map.iter().find_map(|root| index.active_file(&normalize_relative(&format!("{root}/{filename}"))));
    }
    found.map(|at| index.file(at)).ok_or_else(|| MapError::plain("MAP_FILE_MISSING", format!("Required map file is missing: {relative_path}")))
}

/// `removalContent`: a mod file no lower layer provides is removed; anything else is emptied to
/// one comment line, so the lower file stays shadowed.
pub fn removal_content(index: &MapIndex, file: &ScannedFile, label: &str) -> Option<Vec<u8>> {
    let normalized = normalize_relative(&file.relative_path);
    let lower_exists = index.files.iter().any(|candidate| {
        normalize_relative(&candidate.relative_path) == normalized && candidate.display_path != file.display_path && candidate.load_order < file.load_order
    });
    if file.root_kind == RootKind::Mod && !lower_exists {
        None
    } else {
        let newline = if file.bytes.contains(&b'\r') { "\r\n" } else { "\n" };
        Some(format!("# {label}{newline}").into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_one_change_per_path_and_sorts_like_the_typescript() {
        let mut changes = Changes::default();
        changes.add_text("map\\B.txt", b"1".to_vec(), "op-2");
        changes.add_text("map/b.txt", b"2".to_vec(), "op-1");
        changes.add("map/a.txt", None, "op-1", "text/plain");
        let proposed = changes.proposed();
        assert_eq!(proposed.iter().map(|c| c.relative_path.as_str()).collect::<Vec<_>>(), ["map/B.txt", "map/a.txt"]);
        assert_eq!(proposed[0].content.as_deref(), Some(&b"2"[..]));
        assert_eq!(proposed[0].operation_ids, ["op-1", "op-2"]);
        assert_eq!(normalize_relative("./Map\\X.txt"), "map/x.txt");
        assert_eq!(posix_dirname("history/states/1.txt"), "history/states");
    }
}
