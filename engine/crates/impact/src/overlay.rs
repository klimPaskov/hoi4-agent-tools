//! The proposed-source overlay: a baseline snapshot with a few mod sources replaced in memory.
//!
//! Ported from `src/hoi4_agent_tools/core/source-overlay.ts` (`buildProposedSourceOverlay`),
//! commit `ef3d2215`. Nothing is written: the overlay files carry their bytes.

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::SymbolKind;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::snapshot::Snapshot;
use crate::wire::{Outcome, ServiceError, internal_error};
use crate::workspace;

const MAX_EDITS: usize = 64;
const MAX_EDIT_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

/// `ProposedSourceEdit`: `content` null removes a source.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedSourceEdit {
    pub relative_path: String,
    pub content: Option<String>,
}

/// One change the overlay makes.
#[derive(Clone, Debug)]
pub struct Change {
    pub path: String,
    pub change: &'static str,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
}

impl Change {
    pub fn to_value(&self) -> Value {
        json!({ "path": self.path, "change": self.change, "beforeHash": self.before_hash, "afterHash": self.after_hash })
    }
}

pub struct Overlay {
    pub snapshot: Snapshot,
    pub changes: Vec<Change>,
}

fn range_error(message: &str) -> ServiceError {
    internal_error("RangeError", message)
}

fn checked_relative_path(path: &str) -> Outcome<&str> {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if path.is_empty() || path.encode_utf16().count() > 4096 || path.contains('\\') || path.contains('\0') || path.starts_with('/') || drive {
        return Err(range_error("Proposed source path is not workspace-relative"));
    }
    if path.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(range_error("Proposed source path is not normalized"));
    }
    let lower = path.to_lowercase();
    if ![".txt", ".gui", ".gfx", ".yml", ".yaml"].iter().any(|extension| lower.ends_with(extension)) {
        return Err(range_error("Proposed source must be a supported text source"));
    }
    Ok(path)
}

/// `buildProposedSourceOverlay`.
pub fn build_overlay(
    baseline: &Snapshot,
    workspace: &ToolWorkspace,
    edits: &[ProposedSourceEdit],
    keep_metadata: &dyn Fn(SymbolKind, &str) -> bool,
) -> Outcome<Overlay> {
    if edits.is_empty() || edits.len() > MAX_EDITS {
        return Err(range_error(&format!("Proposed overlay requires 1-{MAX_EDITS} edits")));
    }
    if baseline.workspace_id != workspace.id {
        return Err(internal_error("Error", "Proposed overlay workspace does not match its baseline snapshot"));
    }
    let roots = workspace::scan_roots(workspace)?;
    let mod_root = roots
        .iter()
        .find(|root| root.kind == hoi4_engine::symbol_index::RootKind::Mod && root.path.to_string_lossy() == workspace.mod_root)
        .ok_or_else(|| internal_error("Error", "Authorized mod root is unavailable"))?;
    let mut files: Vec<ScannedFile> = baseline
        .files
        .iter()
        .map(|file| {
            let mut copy = file.clone();
            copy.shadowed_by = None;
            copy
        })
        .collect();
    let mut changes: Vec<Change> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total_bytes = 0usize;
    let mod_load_order = u32::try_from(mod_root.load_order).unwrap_or(0);
    for edit in edits {
        let relative_path = checked_relative_path(&edit.relative_path)?;
        let key = relative_path.to_lowercase();
        if !seen.insert(key.clone()) {
            return Err(internal_error("Error", &format!("Duplicate proposed source path: {relative_path}")));
        }
        let existing_index = files.iter().position(|file| file.root_kind == RootKind::Mod && file.relative_path.to_lowercase() == key);
        let existing = existing_index.map(|position| files[position].clone());
        let source_path = existing.as_ref().map_or_else(|| relative_path.to_string(), |file| file.relative_path.clone());
        let absolute_path = crate::snapshot::join_root(&workspace.mod_root, &source_path);
        let display_path = existing.as_ref().map_or_else(|| format!("mod:{source_path}"), |file| file.display_path.clone());
        if let Some(position) = existing_index {
            files.remove(position);
        }
        let Some(content) = &edit.content else {
            let Some(existing) = existing else {
                return Err(internal_error("Error", &format!("Proposed removal has no mod source: {relative_path}")));
            };
            changes.push(Change { path: existing.display_path.clone(), change: "removed", before_hash: Some(existing.sha256.clone()), after_hash: None });
            continue;
        };
        let bytes = content.clone().into_bytes();
        total_bytes += bytes.len();
        if bytes.len() > MAX_EDIT_BYTES || total_bytes > MAX_TOTAL_BYTES {
            return Err(range_error("Proposed source content exceeds the overlay limit"));
        }
        let sha256 = sha256_hex(&bytes);
        files.push(ScannedFile {
            absolute_path,
            display_path: display_path.clone(),
            relative_path: source_path,
            root_kind: RootKind::Mod,
            load_order: mod_load_order,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: sha256.clone(),
            bytes,
            shadowed_by: None,
        });
        changes.push(Change {
            path: display_path,
            change: if existing.is_none() { "added" } else { "replaced" },
            before_hash: existing.map(|file| file.sha256),
            after_hash: Some(sha256),
        });
    }
    files.sort_by(|left, right| left.load_order.cmp(&right.load_order).then_with(|| compare_code_units(&left.relative_path, &right.relative_path)));
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, file) in files.iter().enumerate() {
        groups.entry(file.relative_path.to_lowercase()).or_default().push(position);
    }
    let mut shadowed: Vec<(usize, String)> = Vec::new();
    for mut group in groups.into_values() {
        group.sort_by(|&a, &b| files[b].load_order.cmp(&files[a].load_order).then_with(|| compare_code_units(&files[a].display_path, &files[b].display_path)));
        let active = files[group[0]].display_path.clone();
        for &position in &group[1..] {
            shadowed.push((position, active.clone()));
        }
    }
    for (position, by) in shadowed {
        files[position].shadowed_by = Some(by);
    }
    let snapshot = Snapshot::from_files(&baseline.workspace_id, files, keep_metadata)?;
    Ok(Overlay { snapshot, changes })
}
