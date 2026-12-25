//! What a script file check reads from a scan of the workspace.
//!
//! Ported from `indexDerived`, `implicitTriggerNames`, `eventNamespaces`, `eventPopupContext`,
//! `playerTextContext`, `identifierContext`, `selectFile` and `locatePatterns` of
//! `src/hoi4_agent_tools/reference/operations.ts` and `reference/source-locate.ts` in packet
//! at5-health. The scan itself is the engine's symbol index over the file check patterns; when
//! the snapshot packet lands, this reads its snapshot instead.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use hoi4_engine::symbol_index::reader::{self, Entry, Value};
use hoi4_engine::symbol_index::{Patterns, RootKind, SymbolIndex, SymbolKind};
use regex::Regex;

use crate::ast::{SourceText, assignments, block_of, scalar_of};
use crate::jsre;
use crate::paths::{is_absolute, slashes};
use crate::patterns::{IMPLICIT_TRIGGER_SOURCES, file_check_patterns, locate_patterns};
use crate::player_text::{LocalisedText, PlayerTextContext};
use crate::popups::{EventPopup, event_popup_definitions};
use crate::view::{Config, ToolError, ToolResult, View};

/// The kinds of definition an identifier argument can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentifierKind {
    Idea,
    Event,
    Decision,
    Focus,
    Technology,
}

impl IdentifierKind {
    pub fn name(self) -> &'static str {
        match self {
            IdentifierKind::Idea => "idea",
            IdentifierKind::Event => "event",
            IdentifierKind::Decision => "decision",
            IdentifierKind::Focus => "focus",
            IdentifierKind::Technology => "technology",
        }
    }

    fn of_symbol(kind: SymbolKind) -> Option<IdentifierKind> {
        match kind {
            SymbolKind::Idea => Some(IdentifierKind::Idea),
            SymbolKind::Event => Some(IdentifierKind::Event),
            SymbolKind::Decision => Some(IdentifierKind::Decision),
            SymbolKind::Focus | SymbolKind::ContinuousFocus => Some(IdentifierKind::Focus),
            SymbolKind::Technology => Some(IdentifierKind::Technology),
            _ => None,
        }
    }
}

/// Definition ids of one kind, in index order, with the lowercase set built on first use.
#[derive(Default)]
pub struct IdSet {
    pub ordered: Vec<String>,
    pub set: HashSet<String>,
    lower: OnceLock<HashSet<String>>,
}

impl IdSet {
    fn add(&mut self, id: &str) {
        if self.set.insert(id.to_string()) {
            self.ordered.push(id.to_string());
        }
    }

    pub fn lowercase(&self) -> &HashSet<String> {
        self.lower.get_or_init(|| self.ordered.iter().map(|id| id.to_lowercase()).collect())
    }
}

/// One scanned file of the index with its bytes read on demand.
pub struct FileRef {
    pub display: String,
    pub relative: String,
    pub absolute: String,
    pub bytes: Vec<u8>,
}

/// Everything file mode derives from one scan.
pub struct Derived {
    pub index: SymbolIndex,
    pub ids: HashMap<IdentifierKind, IdSet>,
    pub effects: HashSet<String>,
    pub triggers: HashSet<String>,
    /// Scripted helper names defined by the mod or a dependency, not the game.
    pub mod_helpers: HashSet<String>,
    /// Name to documented generic trigger, in the order the names were first seen.
    pub implicit_triggers: Vec<(String, String)>,
    pub event_namespaces: HashSet<String>,
    pub event_popups: HashMap<String, EventPopup>,
    pub player_text: PlayerTextContext,
}

fn folder_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r"^common/([a-z_]+)/[^/]+\.txt$", false))
}

fn namespace_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| jsre::must(r#"(?m)^\s*add_namespace\s*=\s*"?([\w.]+)"?"#, false))
}

fn player_text_source(relative: &str) -> bool {
    let file = relative.replace('\\', "/").to_lowercase();
    (file.starts_with("localisation/") && file.ends_with("_l_english.yml")) || file.starts_with("common/scripted_localisation/")
}

/// `Buffer.toString('utf8')`: invalid sequences become U+FFFD and a byte order mark stays.
fn utf8_lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn read(absolute: &str) -> Vec<u8> {
    fs::read(Path::new(absolute)).unwrap_or_default()
}

impl Derived {
    /// A scan of the file check patterns and `extra` over the workspace's source roots.
    pub fn scan(view: &View, config: &Config, extra: &[String]) -> ToolResult<Derived> {
        let mut patterns = file_check_patterns();
        patterns.extend(extra.iter().cloned());
        let compiled = Patterns::compile(&patterns).map_err(|e| ToolError::new(e.code, e.message))?;
        let roots = view.roots_of(&[RootKind::Game, RootKind::Dlc, RootKind::Dependency, RootKind::Mod, RootKind::Fixture]);
        let index = SymbolIndex::build(roots, &compiled, config.limits).map_err(|e| ToolError::new(e.code, e.message))?;
        Ok(Derived::from_index(index))
    }

    fn from_index(index: SymbolIndex) -> Derived {
        let mut ids: HashMap<IdentifierKind, IdSet> = HashMap::new();
        let mut effects = HashSet::new();
        let mut triggers = HashSet::new();
        let mut mod_helpers = HashSet::new();
        for symbol in &index.symbols {
            let helper = match symbol.kind {
                SymbolKind::ScriptedEffect => {
                    effects.insert(symbol.id.clone());
                    true
                }
                SymbolKind::ScriptedTrigger => {
                    triggers.insert(symbol.id.clone());
                    true
                }
                _ => false,
            };
            if helper && matches!(index.files[symbol.file as usize].kind, RootKind::Mod | RootKind::Dependency) {
                mod_helpers.insert(symbol.id.clone());
            }
            if let Some(kind) = IdentifierKind::of_symbol(symbol.kind) {
                ids.entry(kind).or_default().add(&symbol.id);
            }
        }
        let mut implicit: Vec<(String, String)> = Vec::new();
        let mut implicit_at: HashMap<String, usize> = HashMap::new();
        let mut event_namespaces = HashSet::new();
        let mut event_popups: HashMap<String, EventPopup> = HashMap::new();
        for file in &index.files {
            let folder = folder_regex().captures(&file.relative).map(|c| c[1].to_string());
            let heading = folder.as_deref().and_then(|f| IMPLICIT_TRIGGER_SOURCES.iter().find(|(name, _)| *name == f).map(|(_, heading)| *heading));
            if let (Some(folder), Some(heading)) = (folder, heading) {
                let source = SourceText::from_bytes(&read(&file.absolute.to_string_lossy()));
                let document = source.parse();
                for top in assignments(&document.root) {
                    if top.key.value != folder {
                        continue;
                    }
                    let Some(block) = block_of(top) else { continue };
                    for entry in assignments(block) {
                        if block_of(entry).is_none() {
                            continue;
                        }
                        let name = entry.key.value.to_string();
                        match implicit_at.get(&name) {
                            Some(&at) => implicit[at].1 = heading.to_string(),
                            None => {
                                implicit_at.insert(name.clone(), implicit.len());
                                implicit.push((name, heading.to_string()));
                            }
                        }
                    }
                }
            }
        }
        let mut sources: Vec<usize> =
            (0..index.files.len()).filter(|&i| index.files[i].shadowed_by.is_none() && index.files[i].relative.starts_with("events/")).collect();
        sources.sort_by_key(|&i| index.files[i].load_order);
        for &i in &sources {
            let bytes = read(&index.files[i].absolute.to_string_lossy());
            for found in namespace_regex().captures_iter(&utf8_lossy(&bytes)) {
                event_namespaces.insert(found[1].to_string());
            }
            let source = SourceText::from_bytes(&bytes);
            let document = source.parse();
            event_popups.extend(event_popup_definitions(&document.root));
        }
        let player_text = player_text_context(&index);
        Derived { index, ids, effects, triggers, mod_helpers, implicit_triggers: implicit, event_namespaces, event_popups, player_text }
    }

    /// Every source file was indexed, so an id missing from `ids` is not defined.
    pub fn complete(&self) -> bool {
        self.index.complete
    }

    /// `selectFile`: the scanned file a requested path names, preferring the active layer.
    pub fn select_file(&self, requested: &str) -> ToolResult<FileRef> {
        let slashed = slashes(requested);
        let normalized = slashed.strip_prefix("./").unwrap_or(&slashed).to_string();
        let absolute = is_absolute(requested).then(|| crate::paths::resolve(requested, "."));
        let matches = |file: &hoi4_engine::symbol_index::ScannedFile| {
            file.display == normalized
                || slashes(&file.relative) == normalized
                || absolute.as_ref().is_some_and(|a| {
                    let own = crate::paths::resolve(&file.absolute.to_string_lossy(), ".");
                    if cfg!(windows) { own.to_lowercase() == a.to_lowercase() } else { own == *a }
                })
        };
        let candidates: Vec<&hoi4_engine::symbol_index::ScannedFile> = self.index.files.iter().filter(|f| matches(f)).collect();
        let Some(chosen) = candidates.iter().find(|f| f.shadowed_by.is_none()).or(candidates.first()) else {
            return Err(ToolError::new(
                "SOURCE_FILE_NOT_INDEXED",
                "No indexed source file matches the path; use a mod-relative path such as events/example.txt",
            ));
        };
        let path = chosen.absolute.to_string_lossy().to_string();
        Ok(FileRef { display: chosen.display.clone(), relative: chosen.relative.clone(), bytes: read(&path), absolute: path })
    }
}

/// English localisation as the game resolves it, and the branches of scripted localisation.
fn player_text_context(index: &SymbolIndex) -> PlayerTextContext {
    let mut by_file: HashMap<usize, HashMap<(String, u32), String>> = HashMap::new();
    for (i, file) in index.files.iter().enumerate() {
        if file.shadowed_by.is_some() || !player_text_source(&file.relative) || !file.relative.to_lowercase().ends_with("_l_english.yml") {
            continue;
        }
        let bytes = read(&file.absolute.to_string_lossy());
        let (text, _) = reader::decode(&bytes);
        let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        let parsed = reader::parse_localisation(&text, bytes.len(), bom);
        by_file.insert(i, parsed.entries.into_iter().map(|e| ((format!("{}:{}", e.language, e.key), e.line), e.value)).collect());
    }
    let mut localisation: HashMap<String, (LocalisedText, i64)> = HashMap::new();
    for symbol in &index.symbols {
        if symbol.kind != SymbolKind::Localisation || symbol.source_shadowed || !symbol.id.starts_with("l_english:") {
            continue;
        }
        let key = symbol.id["l_english:".len()..].to_string();
        let file = &index.files[symbol.file as usize];
        if let Some((_, previous_order)) = localisation.get(&key) {
            if *previous_order > file.load_order {
                continue;
            }
        }
        let value = by_file.get(&(symbol.file as usize)).and_then(|m| m.get(&(symbol.id.clone(), symbol.line))).cloned().unwrap_or_default();
        localisation.insert(key, (LocalisedText { value, path: file.display.clone(), line: symbol.line }, file.load_order));
    }
    let mut scripted: HashMap<String, Vec<String>> = HashMap::new();
    for file in &index.files {
        if !player_text_source(&file.relative) || !file.relative.starts_with("common/scripted_localisation/") {
            continue;
        }
        let source = SourceText::from_bytes(&read(&file.absolute.to_string_lossy()));
        let document = source.parse();
        for definition in document.root.entries.iter() {
            let Entry::Assignment(definition) = definition else { continue };
            if definition.key.value != "defined_text" {
                continue;
            }
            let Value::Block(body) = &definition.value else { continue };
            let mut name: Option<String> = None;
            let mut keys: Vec<String> = Vec::new();
            for entry in assignments(body) {
                if entry.key.value == "name" {
                    if let Some(value) = scalar_of(entry) {
                        name = Some(value.to_string());
                    }
                }
                if entry.key.value != "text" {
                    continue;
                }
                let Some(text) = block_of(entry) else { continue };
                for branch in assignments(text) {
                    if (branch.key.value == "localisation_key" || branch.key.value == "localization_key") && scalar_of(branch).is_some() {
                        keys.push(scalar_of(branch).unwrap_or_default().to_string());
                    }
                }
            }
            if let Some(name) = name {
                scripted.insert(name, keys);
            }
        }
    }
    PlayerTextContext { localisation: localisation.into_iter().map(|(k, (text, _))| (k, text)).collect(), scripted_localisation: scripted }
}

/// A scan holding the file `requested` names: the shared scan, then one that adds its folder.
pub fn scan_for(view: &View, config: &Config, requested: &str) -> ToolResult<(Derived, FileRef)> {
    let derived = Derived::scan(view, config, &[])?;
    match derived.select_file(requested) {
        Ok(file) => Ok((derived, file)),
        Err(error) => {
            let Some(extra) = locate_patterns(view, requested) else { return Err(error) };
            let derived = Derived::scan(view, config, &extra)?;
            let file = derived.select_file(requested)?;
            Ok((derived, file))
        }
    }
}
