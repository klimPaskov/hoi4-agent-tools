//! Test fixtures: synthetic scanned files and snapshots.
//!
//! New in the port; the TypeScript tests built the same objects in their own `source()` and
//! `snapshot()` helpers.

use hoi4_core::canonical::sha256_hex;
use hoi4_core::files::{RootKind, ScannedFile};

/// A mod file at load order 1 with the given relative path and text.
pub(crate) fn file(relative_path: &str, text: &str) -> ScannedFile {
    file_in(relative_path, text, RootKind::Mod, 1)
}

pub(crate) fn file_in(relative_path: &str, text: &str, root_kind: RootKind, load_order: u32) -> ScannedFile {
    let bytes = text.as_bytes().to_vec();
    let kind = format!("{root_kind:?}").to_lowercase();
    ScannedFile {
        absolute_path: format!("/fixture/{kind}/{relative_path}"),
        display_path: format!("{kind}:{relative_path}"),
        relative_path: relative_path.to_string(),
        root_kind,
        load_order,
        size: bytes.len() as u64,
        modified_ms: 0,
        sha256: sha256_hex(&bytes),
        bytes,
        shadowed_by: None,
    }
}
