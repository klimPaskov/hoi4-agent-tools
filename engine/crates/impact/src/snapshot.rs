//! One revision-pinned view of a workspace's sources: the TypeScript `ScanSnapshot`.
//!
//! Adapted from `src/hoi4_agent_tools/core/engine.ts` (`CoreEngine.#scan`, the `revision` hash),
//! `core/scanner.ts` (`WorkspaceScanner.scan`: the files, their hashes and `shadowedBy`) and
//! `core/index.ts` (`SymbolIndex.fromEngine`, `selectedDefinitionFiles`, `possibleSymbolKinds`,
//! `recordSkippedSource`, `addSymbol`, `addReference`, `finalize`), commit `ef3d2215`. The engine's
//! `index-files` records (`hoi4_engine::symbol_index::records`) are asked for each file, as the
//! TypeScript index asked its engine, and the bookkeeping across files is kept here.
//!
//! Not carried over: the index's diagnostics list (no tool of this crate reports it), the skipped
//! source sample (only its count and kinds are read) and the incremental answer cache.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use hoi4_core::canonical::{compare_code_units, hash_canonical, sha256_hex};
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::SymbolKind;
use hoi4_engine::symbol_index::reader::{SOURCE_MAX_BYTES, decode, parse_clausewitz};
use hoi4_engine::symbol_index::records::{FileRequest, REQUEST_SCHEMA, Request, index_files};
use hoi4_engine::symbol_index::{Patterns, scan};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::wire::{Outcome, ServiceError};
use crate::workspace;

/// `INDEX_RECORD_LIMIT`.
const INDEX_RECORD_LIMIT: usize = 2_000_000;

/// A source location without its path: start line, column and offset, then the end's.
pub type Loc = [u32; 6];

/// `SymbolRecord`.
#[derive(Clone, Debug)]
pub struct Sym {
    pub kind: SymbolKind,
    pub id: String,
    /// Index into [`Snapshot::files`].
    pub file: u32,
    pub loc: Option<Loc>,
    /// Kept for the symbols the caller asked to keep (and sprites); `Null` otherwise.
    pub metadata: Value,
    pub overridden: bool,
    pub source_shadowed: bool,
}

/// `ReferenceRecord`.
#[derive(Clone, Debug)]
pub struct Ref {
    pub kind: String,
    pub from: String,
    pub to_kind: SymbolKind,
    pub to: String,
    pub file: u32,
    pub loc: Option<Loc>,
}

/// The shared symbol index of one snapshot.
#[derive(Debug, Default)]
pub struct Index {
    pub symbols: Vec<Sym>,
    pub references: Vec<Ref>,
    active: HashMap<(SymbolKind, String), usize>,
    skipped_paths: HashSet<u32>,
    skipped_kinds: BTreeSet<SymbolKind>,
    pub skipped_source_count: usize,
    pub complete: bool,
}

impl Index {
    /// `find`: the active definition of a kind and id.
    pub fn find(&self, kind: SymbolKind, id: &str) -> Option<&Sym> {
        self.active.get(&(kind, id.to_string())).map(|&position| &self.symbols[position])
    }

    /// `findAll`.
    pub fn find_all<'a>(&'a self, kind: SymbolKind, id: Option<&'a str>) -> impl Iterator<Item = &'a Sym> {
        self.symbols.iter().filter(move |symbol| symbol.kind == kind && id.is_none_or(|id| symbol.id == id))
    }

    /// `isSourceSkipped`.
    pub fn is_source_skipped(&self, file: u32) -> bool {
        self.skipped_paths.contains(&file)
    }

    /// `hasSkippedSourceForKind`.
    pub fn has_skipped_source_for_kind(&self, kind: SymbolKind) -> bool {
        self.skipped_kinds.contains(&kind)
    }
}

/// `ScanSnapshot`.
pub struct Snapshot {
    pub workspace_id: String,
    pub revision: String,
    pub files: Vec<ScannedFile>,
    pub index: Index,
    pub complete: bool,
    pub skipped_source_count: usize,
}

impl Snapshot {
    pub fn path(&self, file: u32) -> &str {
        &self.files[file as usize].display_path
    }

    pub fn file_by_display(&self, display: &str) -> Option<&ScannedFile> {
        self.files.iter().find(|file| file.display_path == display)
    }
}

fn map_root_kind(kind: scan_kind::Kind) -> RootKind {
    match kind {
        scan_kind::Kind::Game => RootKind::Game,
        scan_kind::Kind::Dlc => RootKind::Dlc,
        scan_kind::Kind::Dependency => RootKind::Dependency,
        scan_kind::Kind::Mod => RootKind::Mod,
        scan_kind::Kind::Fixture => RootKind::Fixture,
    }
}

mod scan_kind {
    pub use hoi4_engine::symbol_index::RootKind as Kind;
}

/// `path.join(root, relative)` in the form Node writes it on this platform.
fn join_path(root: &Path, relative: &str) -> String {
    join_root(&root.to_string_lossy(), relative)
}

/// `path.join(root, relative)` for a root given as text.
pub fn join_root(root: &str, relative: &str) -> String {
    if root.contains('\\') {
        format!("{}\\{}", root.trim_end_matches('\\'), relative.replace('/', "\\"))
    } else {
        format!("{}/{relative}", root.trim_end_matches('/'))
    }
}

/// `revision`: the hash of the files' identities.
pub fn revision_of(files: &[ScannedFile]) -> String {
    let list: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "absolutePath": file.absolute_path,
                "displayPath": file.display_path,
                "relativePath": file.relative_path,
                "rootKind": file.root_kind,
                "loadOrder": file.load_order,
                "shadowedBy": file.shadowed_by,
                "sha256": file.sha256,
            })
        })
        .collect();
    hash_canonical(&Value::Array(list))
}

/// The files of the workspace's shared scan, read and hashed.
pub fn scan_files(workspace: &ToolWorkspace) -> Outcome<Vec<ScannedFile>> {
    let roots = workspace::scan_roots(workspace)?;
    let patterns = Patterns::compile(&workspace::default_patterns(workspace)).map_err(|error| ServiceError::new(error.code, error.message))?;
    let limits = workspace::scan_limits(&workspace.extra);
    let listed = scan::scan(&roots, &patterns, limits).map_err(|error| ServiceError::new(error.code, error.message))?;
    let read: Vec<Result<ScannedFile, ServiceError>> = listed
        .par_iter()
        .map(|file| {
            let bytes =
                std::fs::read(&file.absolute).map_err(|error| ServiceError::new("SCAN_READ_FAILED", format!("cannot read {}: {error}", file.display)))?;
            Ok(ScannedFile {
                absolute_path: join_path(&roots[file.root].path, &file.relative),
                display_path: file.display.clone(),
                relative_path: file.relative.clone(),
                root_kind: map_root_kind(file.kind),
                load_order: u32::try_from(file.load_order).unwrap_or(0),
                size: bytes.len() as u64,
                modified_ms: 0,
                sha256: sha256_hex(&bytes),
                bytes,
                shadowed_by: None,
            })
        })
        .collect();
    let mut files = Vec::with_capacity(read.len());
    for file in read {
        files.push(file?);
    }
    for (position, file) in listed.iter().enumerate() {
        files[position].shadowed_by = file.shadowed_by.map(|owner| listed[owner].display.clone());
    }
    Ok(files)
}

fn normalized_relative(value: &str) -> String {
    let value = value.replace('\\', "/");
    value.strip_prefix("./").unwrap_or(&value).to_lowercase()
}

fn posix_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn posix_dirname(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".into(),
        Some(i) => path[..i].to_string(),
        None => ".".into(),
    }
}

fn posix_join(directory: &str, name: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let joined = format!("{directory}/{name}");
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

type DefinitionSelection = (HashSet<usize>, Vec<(usize, Vec<String>)>);

/// `selectedDefinitionFiles`: the `definition.csv` files that hold provinces, and the `default.map`
/// files that could not be read whole with their partial-limit codes.
fn selected_definition_files(files: &[ScannedFile]) -> DefinitionSelection {
    let defaults: Vec<usize> = (0..files.len()).filter(|&i| posix_basename(&normalized_relative(&files[i].relative_path)) == "default.map").collect();
    let mut directories: Vec<String> = Vec::new();
    for &i in &defaults {
        let directory = posix_dirname(&normalized_relative(&files[i].relative_path));
        if !directories.contains(&directory) {
            directories.push(directory);
        }
    }
    let mut parsed: HashMap<usize, Result<Option<String>, Vec<String>>> = HashMap::new();
    let mut parse_default = |i: usize| -> Result<Option<String>, Vec<String>> {
        if let Some(known) = parsed.get(&i) {
            return known.clone();
        }
        let (text, lossy) = decode(&files[i].bytes);
        let document = parse_clausewitz(&text, files[i].bytes.len(), lossy);
        let result = if document.diagnostics.is_partial() {
            Err(document.diagnostics.partial_limits().iter().map(|limit| limit.code().to_string()).collect())
        } else {
            Ok(document.root.first_scalar("definitions").map(|scalar| scalar.value.to_string()))
        };
        parsed.insert(i, result.clone());
        result
    };
    let mut by_priority = defaults.clone();
    by_priority
        .sort_by(|&a, &b| files[b].load_order.cmp(&files[a].load_order).then_with(|| compare_code_units(&files[a].display_path, &files[b].display_path)));
    let mut active_selector: HashMap<String, String> = HashMap::new();
    let mut decided: HashSet<String> = HashSet::new();
    let mut blocked: HashSet<String> = HashSet::new();
    let mut skipped: Vec<(usize, Vec<String>)> = Vec::new();
    for &i in &by_priority {
        let directory = posix_dirname(&normalized_relative(&files[i].relative_path));
        if !decided.insert(directory.clone()) {
            continue;
        }
        match parse_default(i) {
            Err(codes) => {
                if !skipped.iter().any(|(seen, _)| *seen == i) {
                    skipped.push((i, codes));
                }
                blocked.insert(directory);
            }
            Ok(selector) => {
                active_selector.insert(directory, selector.unwrap_or_else(|| "definition.csv".into()));
            }
        }
    }
    let mut groups: Vec<((RootKind, u32), Vec<usize>)> = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let key = (file.root_kind, file.load_order);
        match groups.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, members)) => members.push(i),
            None => groups.push((key, vec![i])),
        }
    }
    let mut selected = HashSet::new();
    for (_, members) in &groups {
        let mut by_relative: HashMap<String, usize> = HashMap::new();
        for &i in members {
            by_relative.insert(normalized_relative(&files[i].relative_path), i);
        }
        for directory in &directories {
            if blocked.contains(directory) {
                continue;
            }
            let default_map = by_relative.get(&posix_join(directory, "default.map")).copied();
            let own = match default_map {
                Some(i) => match parse_default(i) {
                    Ok(selector) => selector,
                    Err(codes) => {
                        if !skipped.iter().any(|(seen, _)| *seen == i) {
                            skipped.push((i, codes));
                        }
                        continue;
                    }
                },
                None => None,
            };
            let selector = own.or_else(|| active_selector.get(directory).cloned()).unwrap_or_else(|| "definition.csv".into());
            let target = normalized_relative(&posix_join(directory, &selector).replace('\\', "/"));
            if let Some(&definition) = by_relative.get(&target) {
                selected.insert(definition);
            }
        }
    }
    for (i, file) in files.iter().enumerate() {
        let relative = normalized_relative(&file.relative_path);
        if posix_basename(&relative) == "definition.csv" && !directories.contains(&posix_dirname(&relative)) {
            selected.insert(i);
        }
    }
    (selected, skipped)
}

/// `possibleSymbolKinds`.
fn possible_symbol_kinds(file: &ScannedFile, definition_file: bool) -> BTreeSet<SymbolKind> {
    use SymbolKind as K;
    let path = normalized_relative(&file.relative_path);
    let mut kinds = BTreeSet::new();
    if path.ends_with(".yml") || path.ends_with(".yaml") {
        kinds.insert(K::Localisation);
    }
    if definition_file || posix_basename(&path) == "default.map" {
        kinds.insert(K::Province);
        kinds.insert(K::ProvinceColor);
    }
    if path.ends_with("adjacencies.csv") {
        kinds.insert(K::Adjacency);
    }
    if path.ends_with("supply_nodes.txt") {
        kinds.insert(K::SupplyNode);
    }
    if path.ends_with("railways.txt") {
        kinds.insert(K::Railway);
    }
    if path.ends_with(".gfx") {
        kinds.insert(K::Sprite);
        kinds.insert(K::Texture);
    }
    if path.ends_with(".gui") {
        kinds.insert(K::GuiElement);
    }
    if path.ends_with(".txt") {
        let starts = |prefix: &str| path.starts_with(prefix);
        if starts("common/technologies/") {
            kinds.insert(K::Technology);
        }
        if starts("common/technology_tags/") {
            kinds.extend([K::TechnologyFolder, K::TechnologyCategory, K::TechnologyTag]);
        }
        if starts("common/units/equipment/modules/") {
            kinds.insert(K::EquipmentModule);
        } else if starts("common/units/equipment/") {
            kinds.insert(K::Equipment);
        } else if starts("common/units/") {
            kinds.insert(K::SubUnit);
        }
        for (prefix, kind) in [
            ("common/unit_tags/", K::UnitCategory),
            ("common/buildings/", K::Building),
            ("common/abilities/", K::Ability),
            ("common/doctrines/folders/", K::DoctrineFolder),
            ("common/doctrines/grand_doctrines/", K::GrandDoctrine),
            ("common/doctrines/tracks/", K::DoctrineTrack),
            ("common/doctrines/subdoctrines/", K::Subdoctrine),
            ("events/", K::Event),
            ("common/scripted_effects/", K::ScriptedEffect),
            ("common/scripted_triggers/", K::ScriptedTrigger),
            ("common/script_constants/", K::ScriptConstant),
            ("common/mtth/", K::MtthVariable),
            ("common/ai_strategy/", K::AiStrategy),
            ("common/ai_strategy_plans/", K::AiStrategyPlan),
            ("common/ideas/", K::Idea),
            ("common/characters/", K::Leader),
            ("common/scripted_guis/", K::ScriptedGui),
        ] {
            if starts(prefix) {
                kinds.insert(kind);
            }
        }
        if path == "common/combat_tactics.txt" || starts("common/combat_tactics/") {
            kinds.insert(K::CombatTactic);
        }
        if focus_path(&path) {
            kinds.extend([K::FocusTree, K::Focus, K::ContinuousFocusPalette, K::ContinuousFocus]);
        }
        if starts("events/") {
            kinds.insert(K::Event);
        }
        if starts("common/decisions/") {
            kinds.extend([K::Decision, K::DecisionCategory, K::Formable]);
        }
        if starts("history/states/") || path.contains("/history/states/") {
            kinds.insert(K::State);
        }
        if starts("strategicregions/") || path.contains("/strategicregions/") {
            kinds.insert(K::StrategicRegion);
        }
    }
    kinds
}

/// `/(?:^|\/)focus(?:es)?(?:\/|$)|national_focus|continuous_focus/`.
fn focus_path(path: &str) -> bool {
    if path.contains("national_focus") || path.contains("continuous_focus") {
        return true;
    }
    path.split('/').any(|segment| segment == "focus" || segment == "focuses")
}

fn is_workspace_owned(kind: RootKind) -> bool {
    matches!(kind, RootKind::Mod | RootKind::Fixture)
}

#[derive(Deserialize)]
struct Skip {
    #[serde(default)]
    code: String,
}

#[derive(Default, Deserialize)]
struct FullAnswer {
    #[serde(default)]
    symbols: Vec<(String, String, Option<Loc>, Value)>,
    #[serde(default)]
    references: Vec<(String, String, String, String, Loc)>,
    #[serde(default)]
    skip: Option<Vec<Skip>>,
    #[serde(default)]
    incomplete: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Retry {
        #[allow(dead_code)]
        retry: bool,
    },
    Full(FullAnswer),
}

#[derive(Deserialize)]
struct Answers {
    files: Vec<Answer>,
}

/// Whether the TypeScript index reads anything from this file (`indexed` of `engine-index.ts`).
fn indexed(file: &ScannedFile, definition_file: bool) -> bool {
    let lower = file.relative_path.to_lowercase();
    if lower.ends_with(".yml") || definition_file {
        return true;
    }
    if lower.ends_with("adjacencies.csv") || lower.ends_with("supply_nodes.txt") || lower.ends_with("railways.txt") {
        return true;
    }
    (lower.ends_with(".txt") || lower.ends_with(".gui") || lower.ends_with(".gfx")) && file.bytes.contains(&b'=')
}

/// Bytes sent to the engine in one request.
const CHUNK_BYTES: usize = 48 * 1024 * 1024;
const CHUNK_FILES: usize = 4096;

struct Pending<'a> {
    position: usize,
    file: &'a ScannedFile,
    definition_file: bool,
}

fn engine_unavailable(message: String) -> ServiceError {
    ServiceError::new("ENGINE_UNAVAILABLE", message).with("reason", "invalid_output")
}

/// Asks the engine's index-files for each file and keeps the bookkeeping across files.
pub fn build_index(files: &[ScannedFile], keep_metadata: &dyn Fn(SymbolKind, &str) -> bool) -> Outcome<Index> {
    let (definitions, skipped_defaults) = selected_definition_files(files);
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| files[a].load_order.cmp(&files[b].load_order).then_with(|| compare_code_units(&files[a].display_path, &files[b].display_path)));
    let definition_kinds: HashSet<usize> = definitions.clone();
    let mut index = Index { complete: true, ..Index::default() };
    let file_number = |position: usize| position as u32;
    let mut record_skipped = |index: &mut Index, file_position: usize, extra_kinds: &HashSet<usize>| {
        let file = &files[file_position];
        if file.shadowed_by.is_some() || index.skipped_paths.contains(&file_number(file_position)) {
            return;
        }
        let kinds = possible_symbol_kinds(file, extra_kinds.contains(&file_position));
        if kinds.is_empty() {
            return;
        }
        index.skipped_paths.insert(file_number(file_position));
        index.complete = false;
        index.skipped_source_count += 1;
        index.skipped_kinds.extend(kinds);
    };
    for (file_position, _) in &skipped_defaults {
        record_skipped(&mut index, *file_position, &definition_kinds);
    }
    // The records of each indexed file, in the index's order, requested in bounded chunks.
    let mut answers: Vec<Option<FullAnswer>> = Vec::new();
    answers.resize_with(order.len(), || None);
    let mut pending: Vec<Pending<'_>> = Vec::new();
    let mut pending_bytes = 0usize;
    let mut flush = |pending: &mut Vec<Pending<'_>>, answers: &mut Vec<Option<FullAnswer>>| -> Outcome<()> {
        if pending.is_empty() {
            return Ok(());
        }
        let mut payload: Vec<u8> = Vec::new();
        let mut requests = Vec::with_capacity(pending.len());
        for item in pending.iter() {
            let file = item.file;
            let mut request = FileRequest {
                path: None,
                payload: None,
                oversized_bytes: None,
                sha256: None,
                display_path: file.display_path.clone(),
                relative_path: file.relative_path.clone(),
                definition_file: item.definition_file,
                owned: is_workspace_owned(file.root_kind),
                shadowed: file.shadowed_by.is_some(),
            };
            if file.bytes.len() > SOURCE_MAX_BYTES {
                request.oversized_bytes = Some(file.bytes.len());
            } else {
                request.payload = Some((payload.len(), file.bytes.len()));
                payload.extend_from_slice(&file.bytes);
            }
            requests.push(request);
        }
        let bytes = index_files(&Request { schema: REQUEST_SCHEMA.into(), files: requests }, &payload).map_err(|refusal| {
            ServiceError::new("ENGINE_UNAVAILABLE", format!("hoi4-engine index-files refused the request: {}", refusal.message))
                .with("reason", "invalid_output")
        })?;
        let parsed: Answers =
            serde_json::from_slice(&bytes).map_err(|error| engine_unavailable(format!("hoi4-engine index-files answered out of shape: {error}")))?;
        if parsed.files.len() != pending.len() {
            return Err(engine_unavailable("hoi4-engine index-files answered out of shape".into()));
        }
        for (item, answer) in pending.iter().zip(parsed.files) {
            match answer {
                Answer::Full(full) => answers[item.position] = Some(full),
                Answer::Retry { .. } => return Err(engine_unavailable("hoi4-engine index-files asked for a retry of a file sent in full".into())),
            }
        }
        pending.clear();
        Ok(())
    };
    for (position, &file_position) in order.iter().enumerate() {
        let file = &files[file_position];
        let definition_file = definitions.contains(&file_position);
        if !indexed(file, definition_file) {
            continue;
        }
        pending_bytes += file.bytes.len().min(SOURCE_MAX_BYTES);
        pending.push(Pending { position, file, definition_file });
        if pending_bytes >= CHUNK_BYTES || pending.len() >= CHUNK_FILES {
            flush(&mut pending, &mut answers)?;
            pending_bytes = 0;
        }
    }
    flush(&mut pending, &mut answers)?;
    for (position, &file_position) in order.iter().enumerate() {
        let Some(answer) = answers[position].take() else { continue };
        let file = &files[file_position];
        let shadowed = file.shadowed_by.is_some();
        if let Some(skip) = answer.skip {
            let _codes: Vec<&str> = skip.iter().map(|entry| entry.code.as_str()).collect();
            record_skipped(&mut index, file_position, &definition_kinds);
            continue;
        }
        for (kind, id, loc, metadata) in answer.symbols {
            let Some(kind) = SymbolKind::parse(&kind) else {
                return Err(engine_unavailable(format!("hoi4-engine index-files named the unknown symbol kind {kind}")));
            };
            if index.symbols.len() >= INDEX_RECORD_LIMIT {
                index.complete = false;
                index.skipped_kinds.insert(kind);
                continue;
            }
            let keep = kind == SymbolKind::Sprite || keep_metadata(kind, &id);
            index.symbols.push(Sym {
                kind,
                id,
                file: file_number(file_position),
                loc,
                metadata: if keep { metadata } else { Value::Null },
                overridden: shadowed,
                source_shadowed: shadowed,
            });
        }
        for (kind, from, to_kind, to, loc) in answer.references {
            let Some(to_kind) = SymbolKind::parse(&to_kind) else {
                return Err(engine_unavailable(format!("hoi4-engine index-files named the unknown symbol kind {to_kind}")));
            };
            if index.references.len() >= INDEX_RECORD_LIMIT {
                index.complete = false;
                continue;
            }
            index.references.push(Ref { kind, from, to_kind, to, file: file_number(file_position), loc: Some(loc) });
        }
        if answer.incomplete {
            index.complete = false;
        }
    }
    finalize(&mut index, files);
    Ok(index)
}

/// `finalize`: the active definition of each kind and id and the overridden flags.
fn finalize(index: &mut Index, files: &[ScannedFile]) {
    let mut groups: HashMap<(SymbolKind, &str), Vec<usize>> = HashMap::new();
    for (position, symbol) in index.symbols.iter().enumerate() {
        groups.entry((symbol.kind, symbol.id.as_str())).or_default().push(position);
    }
    let mut overridden: Vec<(usize, bool)> = Vec::new();
    let mut active: HashMap<(SymbolKind, String), usize> = HashMap::new();
    for ((kind, id), mut group) in groups {
        if group.len() == 1 {
            let position = group[0];
            if !index.symbols[position].source_shadowed {
                active.insert((kind, id.to_string()), position);
                overridden.push((position, false));
            }
            continue;
        }
        group.sort_by(|&a, &b| {
            let (left, right) = (&index.symbols[a], &index.symbols[b]);
            let (left_file, right_file) = (&files[left.file as usize], &files[right.file as usize]);
            right_file.load_order.cmp(&left_file.load_order).then_with(|| compare_code_units(&left_file.display_path, &right_file.display_path))
        });
        let Some(&chosen) = group.iter().find(|&&position| !index.symbols[position].source_shadowed) else { continue };
        active.insert((kind, id.to_string()), chosen);
        let additive = kind.is_additive();
        for &position in &group {
            overridden.push((position, if additive { index.symbols[position].source_shadowed } else { position != chosen }));
        }
    }
    for (position, value) in overridden {
        index.symbols[position].overridden = value;
    }
    index.active = active;
}

impl Snapshot {
    /// `CoreEngine.scan`: the workspace's files, revision and index.
    pub fn scan(workspace: &ToolWorkspace, keep_metadata: &dyn Fn(SymbolKind, &str) -> bool) -> Outcome<Snapshot> {
        let files = scan_files(workspace)?;
        Snapshot::from_files(&workspace.id, files, keep_metadata)
    }

    /// A snapshot of already scanned (or overlaid) files.
    pub fn from_files(workspace_id: &str, files: Vec<ScannedFile>, keep_metadata: &dyn Fn(SymbolKind, &str) -> bool) -> Outcome<Snapshot> {
        let revision = revision_of(&files);
        let index = build_index(&files, keep_metadata)?;
        let complete = index.complete;
        let skipped_source_count = index.skipped_source_count;
        Ok(Snapshot { workspace_id: workspace_id.to_string(), revision, files, index, complete, skipped_source_count })
    }
}

/// The revision of the workspace as it is now, without building an index (the check
/// `ScenarioAnalyzer` makes after each case).
pub fn observed_revision(workspace: &ToolWorkspace) -> Outcome<String> {
    Ok(revision_of(&scan_files(workspace)?))
}
