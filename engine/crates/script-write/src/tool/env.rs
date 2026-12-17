//! What a writer's tool operation reads: the workspace's selected files and their symbol index.
//!
//! New in the all-Rust port (packet at5-writers); adapted from `engine.scan` and `ScanSnapshot` in
//! `src/hoi4_agent_tools/core/engine.ts` and `scanner.ts`, commit `b55a8aad`. The server hands the
//! operation the resolved workspace (`hoi4_core::tool::ToolWorkspace`); these extra fields of it
//! are read here, because the contract type keeps unnamed fields in `extra`:
//!
//! - `roots`: the `ResolvedRoot` list of the workspace (`kind`, `path`, `loadOrder`, `label`,
//!   `replacePaths`); roots of kind `artifact` and `cache` are not sources and are left out.
//! - `scanLimits` (optional): `{ maxFiles, maxBytes, maxFileBytes }`, else the server defaults.
//! - `rootFingerprint`, `serverStateRoot`, `journalKey` and `principal`: the binding of the
//!   rewrite journal (see [`super::commit`]).
//! - `toolVersion` (optional): the package version written into artifact provenance.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use hoi4_core::canonical::sha256_hex;
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::{Limits, Patterns, Root, RootKind, ScannedFile, Symbol, SymbolIndex, SymbolKind};
use serde_json::{Value, json};

use crate::source::{WriteError, WriteResult, fail};

fn root_kind(name: &str) -> Option<RootKind> {
    match name {
        "mod" => Some(RootKind::Mod),
        "game" => Some(RootKind::Game),
        "dlc" => Some(RootKind::Dlc),
        "dependency" => Some(RootKind::Dependency),
        "fixture" => Some(RootKind::Fixture),
        _ => None,
    }
}

/// The source roots of the workspace, as the TypeScript scanner reads them.
pub fn source_roots(workspace: &ToolWorkspace) -> WriteResult<Vec<Root>> {
    let Some(Value::Array(roots)) = workspace.extra.get("roots") else {
        return fail("ENGINE_UNAVAILABLE", "The tool request carries no workspace roots", json!({ "reason": "roots_missing" }));
    };
    let mut out = Vec::new();
    for root in roots {
        let Some(kind) = root.get("kind").and_then(Value::as_str).and_then(root_kind) else { continue };
        let Some(path) = root.get("path").and_then(Value::as_str) else { continue };
        out.push(Root {
            kind,
            path: PathBuf::from(path),
            load_order: root.get("loadOrder").and_then(Value::as_i64).unwrap_or(0),
            label: root.get("label").and_then(Value::as_str).map(str::to_owned),
            replace_paths: root
                .get("replacePaths")
                .and_then(Value::as_array)
                .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

fn limits(workspace: &ToolWorkspace) -> Limits {
    let defaults = Limits::default();
    let Some(limits) = workspace.extra.get("scanLimits") else { return defaults };
    let read = |key: &str, default: u64| limits.get(key).and_then(Value::as_u64).unwrap_or(default);
    Limits {
        max_files: read("maxFiles", defaults.max_files),
        max_bytes: read("maxBytes", defaults.max_bytes),
        max_file_bytes: read("maxFileBytes", defaults.max_file_bytes),
    }
}

/// A scanned file read: its bytes and their hash.
pub struct Content {
    pub bytes: Vec<u8>,
    pub sha256: String,
}

/// One scan of the workspace with the symbol index built over it.
pub struct Snapshot {
    pub index: SymbolIndex,
    by_key: HashMap<(SymbolKind, String), Vec<usize>>,
}

/// `normalized` of the TypeScript writers: forward slashes, no leading `./`, lower case.
pub fn normalized(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.strip_prefix("./").unwrap_or(&path).to_lowercase()
}

impl Snapshot {
    /// Scans the workspace's roots with the patterns and indexes the selected files.
    pub fn scan(workspace: &ToolWorkspace, patterns: &[&str]) -> WriteResult<Snapshot> {
        let roots = source_roots(workspace)?;
        let raw: Vec<String> = patterns.iter().map(|pattern| (*pattern).to_owned()).collect();
        let compiled = Patterns::compile(&raw).map_err(|error| WriteError::new(error.code, error.message, json!({})))?;
        let index = SymbolIndex::build(roots, &compiled, limits(workspace)).map_err(|error| WriteError::new(error.code, error.message, json!({})))?;
        let mut by_key: HashMap<(SymbolKind, String), Vec<usize>> = HashMap::new();
        for (position, symbol) in index.symbols.iter().enumerate() {
            by_key.entry((symbol.kind, symbol.id.clone())).or_default().push(position);
        }
        Ok(Snapshot { index, by_key })
    }

    /// `SymbolIndex.find`: the active definition of the kind and id.
    pub fn find(&self, kind: SymbolKind, id: &str) -> Option<&Symbol> {
        self.by_key.get(&(kind, id.to_owned()))?.iter().map(|position| &self.index.symbols[*position]).find(|symbol| symbol.active)
    }

    /// `SymbolIndex.findAll`: every definition of the kind and id, with its display path.
    pub fn find_all(&self, kind: SymbolKind, id: &str) -> Vec<(&Symbol, &str)> {
        self.by_key
            .get(&(kind, id.to_owned()))
            .map(|positions| positions.iter().map(|position| &self.index.symbols[*position]).map(|symbol| (symbol, self.index.path(symbol))).collect())
            .unwrap_or_default()
    }

    /// The definitions of the kind and id that the mod itself holds (`path.startsWith('mod:')`).
    pub fn in_mod(&self, kind: SymbolKind, id: &str) -> Vec<&str> {
        self.find_all(kind, id).into_iter().map(|(_, path)| path).filter(|path| path.starts_with("mod:")).collect()
    }

    /// The mod's own unshadowed files whose relative path passes `accept`, in scan order.
    pub fn mod_files(&self, accept: impl Fn(&str) -> bool) -> Vec<&ScannedFile> {
        self.index.files.iter().filter(|file| file.kind == RootKind::Mod && file.shadowed_by.is_none() && accept(&file.relative)).collect()
    }
}

/// Reads a scanned file's bytes. A file that vanished or cannot be read is `SCAN_READ_FAILED`.
pub fn read(file: &ScannedFile) -> WriteResult<Content> {
    match fs::read(&file.absolute) {
        Ok(bytes) => {
            let sha256 = sha256_hex(&bytes);
            Ok(Content { bytes, sha256 })
        }
        Err(error) => fail("SCAN_READ_FAILED", format!("{} could not be read: {}", file.display, error.kind()), json!({ "path": file.display })),
    }
}

/// The first `max` UTF-16 code units of the text, never splitting a character (`slice(0, max)`).
pub fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > max {
            return &text[..at];
        }
    }
    text
}

/// The length of the text in UTF-16 code units (`String.length`).
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

impl Snapshot {
    /// A scan of the mod's own root only (`rootKinds: ['mod']`).
    pub fn scan_mod(workspace: &ToolWorkspace, patterns: &[&str]) -> WriteResult<Snapshot> {
        let roots: Vec<Root> = source_roots(workspace)?.into_iter().filter(|root| root.kind == RootKind::Mod).collect();
        let raw: Vec<String> = patterns.iter().map(|pattern| (*pattern).to_owned()).collect();
        let compiled = Patterns::compile(&raw).map_err(|error| WriteError::new(error.code, error.message, json!({})))?;
        let index = SymbolIndex::build(roots, &compiled, limits(workspace)).map_err(|error| WriteError::new(error.code, error.message, json!({})))?;
        Ok(Snapshot { index, by_key: HashMap::new() })
    }
}
