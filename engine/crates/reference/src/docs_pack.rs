//! The installed docs pack: the modding kit's HOI4 wiki pages at one pinned kit commit, downloaded
//! once by `hoi4-agent-tools-setup --fetch-docs`. The reference tools read an installed pack as
//! the wiki when no mod folder holds one.
//!
//! Adapted from `src/hoi4_agent_tools/reference/docs-pack.ts` (`installedDocsPackWiki`). The fetch
//! half stays with the setup program, so this module only finds a complete installed pack.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Serialize, Deserialize)]
struct PackFile {
    path: String,
    sha256: String,
    bytes: u64,
}

/// Field order is the manifest's, because the marker hashes its compact JSON.
#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    version: u32,
    repository: String,
    pub commit: String,
    folder: String,
    license: String,
    files: Vec<PackFile>,
}

pub static MANIFEST: LazyLock<Manifest> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../src/hoi4_agent_tools/reference/docs-pack.json")).expect("docs-pack.json is a valid manifest")
});

/// The pack's subfolder that holds the pages, which the reference tools read as the wiki.
pub const WIKI_FOLDER: &str = "hoi4_wiki";
const MARKER_FILE: &str = ".complete";

/// The marker a complete pack carries: the SHA-256 of the manifest it was installed from.
pub fn marker(manifest: &Manifest) -> String {
    let text = serde_json::to_string(manifest).expect("a manifest serialises");
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The wiki folder of an installed, complete pack for this manifest, or `None`.
pub fn installed_wiki(docs_root: Option<&Path>) -> Option<PathBuf> {
    installed_wiki_of(docs_root?, &MANIFEST)
}

fn installed_wiki_of(docs_root: &Path, manifest: &Manifest) -> Option<PathBuf> {
    let folder = docs_root.join(&manifest.commit[..12]);
    let found = std::fs::read_to_string(folder.join(MARKER_FILE)).ok()?;
    if found.trim() != marker(manifest) {
        return None;
    }
    let wiki = folder.join(WIKI_FOLDER);
    std::fs::metadata(&wiki).ok().filter(|metadata| metadata.is_dir())?;
    // The canonical path: a data folder named by its 8.3 short form must not look like a root that
    // resolves outside itself.
    Some(std::fs::canonicalize(&wiki).unwrap_or(wiki))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pack_marked_with_this_manifest_counts_as_installed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(&MANIFEST.commit[..12]);
        std::fs::create_dir_all(folder.join(WIKI_FOLDER)).unwrap();
        assert!(installed_wiki(Some(dir.path())).is_none());
        std::fs::write(folder.join(MARKER_FILE), "not the marker").unwrap();
        assert!(installed_wiki(Some(dir.path())).is_none());
        std::fs::write(folder.join(MARKER_FILE), format!("{}\n", marker(&MANIFEST))).unwrap();
        assert!(installed_wiki(Some(dir.path())).is_some());
        assert!(installed_wiki(None).is_none());
    }
}
