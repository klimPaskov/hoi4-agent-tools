//! What the focus tools need of one workspace scan: the TypeScript `ScanSnapshot`, its shared
//! symbol index and the sprite lookup of the GUI source graph, and nothing else of them.
//!
//! New in the port. One implementation over `hoi4_engine::snapshot` connects the tools; the trait
//! keeps their logic free of how the scan is made.

use std::collections::HashSet;

use hoi4_core::diagnostics::SourceLocation;
use hoi4_core::files::ScannedFile;

/// The active definition of one symbol (`index.find`).
#[derive(Clone, Debug)]
pub struct SymbolFacts {
    /// Display path of its file.
    pub path: String,
    pub location: Option<SourceLocation>,
    /// `metadata.value` when it is text: the text of a localisation key.
    pub value: Option<String>,
}

/// One sprite of the GUI source graph, from the file whose definition the index names as active.
#[derive(Clone, Debug)]
pub struct SpriteFacts {
    pub source_path: String,
    pub texture_path: Option<String>,
}

pub trait FocusSources {
    /// `snapshot.revision`.
    fn revision(&self) -> &str;
    /// Every scanned file in scan order (load order, then relative path), shadowed ones included.
    fn files(&self) -> Vec<&ScannedFile>;
    /// `index.find(kind, id)`.
    fn symbol(&self, kind: &str, id: &str) -> Option<SymbolFacts>;
    /// The identifiers of every definition of a kind that is not overridden, in any order.
    fn symbol_ids(&self, kind: &str) -> Vec<String>;
    /// The display paths of every definition of this kind and identifier (`index.findAll`).
    fn defining_paths(&self, kind: &str, id: &str) -> Vec<String>;
    /// `index.hasSkippedSourceForKind`.
    fn has_skipped_source_for_kind(&self, kind: &str) -> bool;
    /// The effect names the installed game documents.
    fn documented_effects(&self) -> Option<&HashSet<String>>;
    /// The sprite of this name in the source graph of its active definition's file.
    fn sprite(&self, name: &str) -> Option<SpriteFacts>;
    /// The display path and SHA-256 of the file a sprite of `from_source` loads for
    /// `texture_path` (`GuiAssetCatalog.resolveFile` over a scan of exactly that path).
    fn texture_file(&self, texture_path: &str, from_source: &str) -> Option<(String, String)>;
}
