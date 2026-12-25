//! The workspace index: the bookkeeping across files over the engine's per-file records.
//!
//! Ported from this repository's `src/hoi4_agent_tools/core/index.ts` (`SymbolIndex.fromEngine`,
//! `engineRequestFiles`, `selectedDefinitionFiles`, `possibleSymbolKinds`, `recordSkippedSource`,
//! `addSymbol`, `addReference`, `addDiagnostic`, `finalize`) and `core/engine-index.ts`
//! (`indexed`, `located`) at commit `b55a8aad`. The per-file work is
//! [`crate::symbol_index::records`], the same code the `index.files` operation runs (ADR 0085).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use hoi4_core::canonical::compare_code_units;
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, SourcePosition, sort_diagnostics};
use hoi4_core::files::{RootKind, ScannedFile};
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use super::{IndexedReference, IndexedSymbol, ScanError, SkippedSource, WorkspaceIndex};
use crate::symbol_index::reader::{SOURCE_MAX_BYTES, decode, parse_clausewitz_detailed, windows_1252_loss};
use crate::symbol_index::records::{FileRequest, Loc, Positions, index_file_answer};

pub(crate) const INDEX_RECORD_LIMIT: usize = 2_000_000;
pub(crate) const INDEX_DIAGNOSTIC_LIMIT: usize = 10_000;
const INDEX_RELATED_LOCATION_LIMIT: usize = 100;
pub(crate) const INDEX_SKIPPED_SOURCE_SAMPLE_LIMIT: usize = 100;

fn is_workspace_owned(kind: RootKind) -> bool {
    matches!(kind, RootKind::Mod | RootKind::Fixture)
}

/// `/(?:^|\/)focus(?:es)?(?:\/|$)|national_focus|continuous_focus/u`.
fn focus_path(path: &str) -> bool {
    if path.contains("national_focus") || path.contains("continuous_focus") {
        return true;
    }
    path.split('/').any(|part| part == "focus" || part == "focuses")
}

/// `possibleSymbolKinds`, sorted by code units.
fn possible_symbol_kinds(file: &ScannedFile, definition_file: bool) -> Vec<String> {
    let path = file.relative_path.replace('\\', "/").to_lowercase();
    let mut kinds: BTreeSet<&str> = BTreeSet::new();
    if path.ends_with(".yml") || path.ends_with(".yaml") {
        kinds.insert("localisation");
    }
    if definition_file || path.rsplit('/').next() == Some("default.map") {
        kinds.extend(["province", "province_color"]);
    }
    if path.ends_with("adjacencies.csv") {
        kinds.insert("adjacency");
    }
    if path.ends_with("supply_nodes.txt") {
        kinds.insert("supply_node");
    }
    if path.ends_with("railways.txt") {
        kinds.insert("railway");
    }
    if path.ends_with(".gfx") {
        kinds.extend(["sprite", "texture"]);
    }
    if path.ends_with(".gui") {
        kinds.insert("gui_element");
    }
    if path.ends_with(".txt") {
        let starts = |prefix: &str| path.starts_with(prefix);
        if starts("common/technologies/") {
            kinds.insert("technology");
        }
        if starts("common/technology_tags/") {
            kinds.extend(["technology_folder", "technology_category", "technology_tag"]);
        }
        if starts("common/units/equipment/modules/") {
            kinds.insert("equipment_module");
        } else if starts("common/units/equipment/") {
            kinds.insert("equipment");
        } else if starts("common/units/") {
            kinds.insert("sub_unit");
        }
        for (prefix, kind) in [
            ("common/unit_tags/", "unit_category"),
            ("common/buildings/", "building"),
            ("common/abilities/", "ability"),
            ("common/doctrines/folders/", "doctrine_folder"),
            ("common/doctrines/grand_doctrines/", "grand_doctrine"),
            ("common/doctrines/tracks/", "doctrine_track"),
            ("common/doctrines/subdoctrines/", "subdoctrine"),
            ("events/", "event"),
            ("common/scripted_effects/", "scripted_effect"),
            ("common/scripted_triggers/", "scripted_trigger"),
            ("common/script_constants/", "script_constant"),
            ("common/mtth/", "mtth_variable"),
            ("common/ai_strategy/", "ai_strategy"),
            ("common/ai_strategy_plans/", "ai_strategy_plan"),
            ("common/ideas/", "idea"),
            ("common/characters/", "leader"),
            ("common/scripted_guis/", "scripted_gui"),
        ] {
            if starts(prefix) {
                kinds.insert(kind);
            }
        }
        if path == "common/combat_tactics.txt" || starts("common/combat_tactics/") {
            kinds.insert("combat_tactic");
        }
        if focus_path(&path) {
            kinds.extend(["focus_tree", "focus", "continuous_focus_palette", "continuous_focus"]);
        }
        if starts("common/decisions/") {
            kinds.extend(["decision", "decision_category", "formable"]);
        }
        if starts("history/states/") || path.contains("/history/states/") {
            kinds.insert("state");
        }
        if starts("strategicregions/") || path.contains("/strategicregions/") {
            kinds.insert("strategic_region");
        }
    }
    kinds.into_iter().map(str::to_string).collect()
}

/// `normalizedRelative`.
fn normalized_relative(value: &str) -> String {
    let value = value.replace('\\', "/");
    value.strip_prefix("./").unwrap_or(&value).to_lowercase()
}

/// `path.posix.normalize` of a joined relative path.
fn posix_normalize(path: &str) -> String {
    let trailing = path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            _ => parts.push(part),
        }
    }
    let mut out = parts.join("/");
    if out.is_empty() {
        out.push('.');
    }
    if trailing && out != "." {
        out.push('/');
    }
    out
}

fn posix_dirname(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".into(),
        Some(i) => path[..i].to_string(),
        None => ".".into(),
    }
}

fn posix_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn to_diagnostic(value: Value) -> Result<Diagnostic, ScanError> {
    serde_json::from_value(value)
        .map_err(|e| ScanError { code: "ENGINE_UNAVAILABLE".into(), message: format!("The index answered a diagnostic out of shape: {e}") })
}

/// A parsed `default.map`: its `definitions` value, or the ceiling diagnostics that skip it.
type DefaultMap = Result<Option<String>, Vec<Value>>;

fn parse_default(file: &ScannedFile) -> DefaultMap {
    let (text, lossy) = decode(&file.bytes);
    let loss = if lossy { windows_1252_loss(&file.bytes) } else { None };
    let document = parse_clausewitz_detailed(&text, file.bytes.len(), loss.as_ref());
    let limits = document.diagnostics.retained_limits();
    if !limits.is_empty() {
        let positions = Positions::new(&text);
        return Err(limits.iter().map(|d| positions.diagnostic(&file.display_path, d)).collect());
    }
    Ok(document.root.first_scalar("definitions").map(|s| s.value.to_string()))
}

/// `selectedDefinitionFiles`: the selected `definition.csv` files (by display path) and the
/// `default.map` files a ceiling skipped, with their diagnostics.
fn selected_definition_files(files: &[Arc<ScannedFile>]) -> (HashSet<String>, Vec<(usize, Vec<Value>)>) {
    let defaults: Vec<usize> = (0..files.len()).filter(|&i| posix_basename(&normalized_relative(&files[i].relative_path)) == "default.map").collect();
    let mut directories: Vec<String> = Vec::new();
    for &i in &defaults {
        let directory = posix_dirname(&normalized_relative(&files[i].relative_path));
        if !directories.contains(&directory) {
            directories.push(directory);
        }
    }
    let mut parsed: HashMap<String, Option<String>> = HashMap::new();
    let mut skipped: Vec<(usize, Vec<Value>)> = Vec::new();
    let mut skipped_paths: HashSet<String> = HashSet::new();
    let mut parse = |i: usize, skipped: &mut Vec<(usize, Vec<Value>)>| -> Option<Option<String>> {
        let file = &files[i];
        if skipped_paths.contains(&file.display_path) {
            return None;
        }
        if let Some(known) = parsed.get(&file.display_path) {
            return Some(known.clone());
        }
        match parse_default(file) {
            Ok(selector) => {
                parsed.insert(file.display_path.clone(), selector.clone());
                Some(selector)
            }
            Err(diagnostics) => {
                skipped_paths.insert(file.display_path.clone());
                skipped.push((i, diagnostics));
                None
            }
        }
    };
    let mut by_priority = defaults.clone();
    by_priority
        .sort_by(|&a, &b| files[b].load_order.cmp(&files[a].load_order).then_with(|| compare_code_units(&files[a].display_path, &files[b].display_path)));
    let mut active_selector: HashMap<String, String> = HashMap::new();
    let mut decided: HashSet<String> = HashSet::new();
    let mut blocked: HashSet<String> = HashSet::new();
    for &i in &by_priority {
        let directory = posix_dirname(&normalized_relative(&files[i].relative_path));
        if !decided.insert(directory.clone()) {
            continue;
        }
        match parse(i, &mut skipped) {
            None => {
                blocked.insert(directory);
            }
            Some(selector) => {
                active_selector.insert(directory, selector.unwrap_or_else(|| "definition.csv".into()));
            }
        }
    }
    let mut groups: Vec<((RootKind, u32), Vec<usize>)> = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let key = (file.root_kind, file.load_order);
        match groups.iter_mut().find(|(k, _)| *k == key) {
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
            let default_map = by_relative.get(&posix_normalize(&format!("{directory}/default.map"))).copied();
            let own = match default_map {
                Some(i) => match parse(i, &mut skipped) {
                    Some(selector) => selector,
                    None => continue,
                },
                None => None,
            };
            let selector = own.or_else(|| active_selector.get(directory).cloned()).unwrap_or_else(|| "definition.csv".into());
            let target = normalized_relative(&posix_normalize(&format!("{directory}/{selector}")).replace('\\', "/"));
            if let Some(&definition) = by_relative.get(&target) {
                selected.insert(files[definition].display_path.clone());
            }
        }
    }
    for file in files {
        let relative = normalized_relative(&file.relative_path);
        if posix_basename(&relative) == "definition.csv" && !directories.contains(&posix_dirname(&relative)) {
            selected.insert(file.display_path.clone());
        }
    }
    (selected, skipped)
}

/// `indexed`: whether the per-file index reads anything from this file.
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

fn location(path: &str, loc: &Loc, symbol: Option<&str>) -> SourceLocation {
    SourceLocation {
        path: path.to_string(),
        start: SourcePosition { line: loc[0], column: loc[1], offset: loc[2] },
        end: SourcePosition { line: loc[3], column: loc[4], offset: loc[5] },
        symbol: symbol.map(str::to_string),
    }
}

/// `(kind, id, location, metadata)` of one symbol.
type LocatedSymbol = (String, String, Option<SourceLocation>, Map<String, Value>);

/// One file's records, located.
struct Answer {
    symbols: Vec<LocatedSymbol>,
    references: Vec<IndexedReference>,
    diagnostics: Vec<Diagnostic>,
    skip: Option<Vec<Diagnostic>>,
    incomplete: bool,
}

fn answer_for(file: &ScannedFile, definition_file: bool) -> Result<Answer, ScanError> {
    let empty = Answer { symbols: Vec::new(), references: Vec::new(), diagnostics: Vec::new(), skip: None, incomplete: false };
    if !indexed(file, definition_file) {
        return Ok(empty);
    }
    let request = FileRequest {
        path: None,
        payload: None,
        oversized_bytes: None,
        sha256: None,
        display_path: file.display_path.clone(),
        relative_path: file.relative_path.clone(),
        definition_file,
        owned: is_workspace_owned(file.root_kind),
        shadowed: file.shadowed_by.is_some(),
    };
    // The index skips a file past the parsing ceiling on its size alone.
    let raw = if file.bytes.len() > SOURCE_MAX_BYTES {
        index_file_answer(&request, &[], file.bytes.len())
    } else {
        index_file_answer(&request, &file.bytes, file.bytes.len())
    };
    let display = file.display_path.as_str();
    let symbols = raw
        .symbols
        .into_iter()
        .map(|(kind, id, loc, metadata)| {
            // A localisation key's location names no symbol, as `locationFor` gives it.
            let symbol = if kind == "localisation" { None } else { Some(id.as_str()) };
            let located = loc.map(|loc| location(display, &loc, symbol));
            (kind.to_string(), id, located, metadata)
        })
        .collect();
    let references = raw
        .references
        .into_iter()
        .map(|(kind, from, to_kind, to, loc)| IndexedReference {
            location: Some(location(display, &loc, Some(&from))),
            kind: kind.into_owned(),
            from,
            to_kind: to_kind.to_string(),
            to,
            path: display.to_string(),
        })
        .collect();
    let diagnostics = raw.diagnostics.into_iter().map(to_diagnostic).collect::<Result<Vec<_>, _>>()?;
    let skip = match raw.skip {
        Some(list) => Some(list.into_iter().map(to_diagnostic).collect::<Result<Vec<_>, _>>()?),
        None => None,
    };
    Ok(Answer { symbols, references, diagnostics, skip, incomplete: raw.incomplete })
}

fn index_diagnostic(code: &str, severity: Severity, message: String, details: Value) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Reference, message);
    if let Value::Object(map) = details {
        diagnostic.details = Some(map);
    }
    diagnostic
}

struct Builder {
    index: WorkspaceIndex,
    definition_files: HashSet<String>,
    current_shadowed: bool,
    symbol_limit_reported: bool,
    reference_limit_reported: bool,
    diagnostics_truncated: bool,
}

impl Builder {
    fn add_diagnostic(&mut self, diagnostic: Diagnostic) {
        if self.diagnostics_truncated {
            return;
        }
        if self.index.diagnostics.len() < INDEX_DIAGNOSTIC_LIMIT {
            self.index.diagnostics.push(diagnostic);
            return;
        }
        self.index.diagnostics[INDEX_DIAGNOSTIC_LIMIT - 1] = index_diagnostic(
            "INDEX_DIAGNOSTICS_TRUNCATED",
            Severity::Blocker,
            "Shared index diagnostics exceeded the configured output limit".into(),
            json!({ "limit": INDEX_DIAGNOSTIC_LIMIT }),
        );
        self.diagnostics_truncated = true;
    }

    fn record_skipped(&mut self, file: &ScannedFile, diagnostics: &[Diagnostic]) {
        if file.shadowed_by.is_some() || self.index.skipped_paths.contains(&file.display_path) {
            return;
        }
        let candidates = possible_symbol_kinds(file, self.definition_files.contains(&file.display_path));
        if candidates.is_empty() {
            return;
        }
        self.index.skipped_paths.insert(file.display_path.clone());
        self.index.complete = false;
        self.index.skipped_source_count += 1;
        let mut reason_codes: Vec<String> = diagnostics.iter().map(|d| d.code.clone()).collect();
        reason_codes.sort_by(|a, b| compare_code_units(a, b));
        reason_codes.dedup();
        for kind in &candidates {
            self.index.skipped_possible_kinds.insert(kind.clone());
        }
        if self.index.skipped_sources.len() >= INDEX_SKIPPED_SOURCE_SAMPLE_LIMIT {
            return;
        }
        self.index.skipped_sources.push(SkippedSource {
            path: file.display_path.clone(),
            relative_path: file.relative_path.clone(),
            root_kind: file.root_kind,
            load_order: file.load_order,
            sha256: file.sha256.clone(),
            reason_codes: reason_codes.clone(),
            possible_symbol_kinds: candidates.clone(),
        });
        let mut diagnostic = index_diagnostic(
            "INDEX_SOURCE_SKIPPED_LIMIT",
            Severity::Warning,
            format!("Shared inventory skipped {} because it exceeds a source parsing limit", file.display_path),
            json!({ "path": file.display_path, "reasonCodes": reason_codes, "possibleSymbolKinds": candidates }),
        );
        diagnostic.location = diagnostics.iter().find_map(|d| d.location.clone());
        self.add_diagnostic(diagnostic);
    }

    fn add_symbol(&mut self, file: &ScannedFile, kind: String, id: String, location: Option<SourceLocation>, metadata: Map<String, Value>) {
        if self.index.symbols.len() >= INDEX_RECORD_LIMIT {
            self.index.complete = false;
            self.index.skipped_possible_kinds.insert(kind);
            if !self.symbol_limit_reported {
                self.symbol_limit_reported = true;
                self.add_diagnostic(symbol_limit());
            }
            return;
        }
        self.index.symbols.push(IndexedSymbol {
            kind,
            id,
            path: file.display_path.clone(),
            root_kind: file.root_kind,
            load_order: file.load_order,
            location,
            metadata,
            overridden: self.current_shadowed,
            source_shadowed: self.current_shadowed,
        });
    }

    fn add_reference(&mut self, reference: IndexedReference) {
        if self.index.references.len() >= INDEX_RECORD_LIMIT {
            self.index.complete = false;
            if !self.reference_limit_reported {
                self.reference_limit_reported = true;
                self.add_diagnostic(reference_limit());
            }
            return;
        }
        self.index.references.push(reference);
    }

    fn owned(&self, path: &str) -> bool {
        self.index.files.get(path).is_some_and(|f| is_workspace_owned(f.root_kind))
    }

    fn finalize(&mut self) {
        if self.index.skipped_source_count > self.index.skipped_sources.len() {
            self.add_diagnostic(index_diagnostic(
                "INDEX_SKIPPED_SOURCE_LIST_TRUNCATED",
                Severity::Warning,
                "Shared inventory skipped more sources than the bounded source list can retain".into(),
                json!({
                    "skippedSourceCount": self.index.skipped_source_count,
                    "retained": self.index.skipped_sources.len(),
                    "limit": INDEX_SKIPPED_SOURCE_SAMPLE_LIMIT,
                }),
            ));
        }
        if self.symbol_limit_reported && !self.index.diagnostics.iter().any(|d| d.code == "INDEX_SYMBOL_LIMIT") {
            self.add_diagnostic(symbol_limit());
        }
        if self.reference_limit_reported && !self.index.diagnostics.iter().any(|d| d.code == "INDEX_REFERENCE_LIMIT") {
            self.add_diagnostic(reference_limit());
        }
        // Groups by kind and id, in first-seen order.
        let mut slots: HashMap<(&str, &str), usize> = HashMap::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (i, symbol) in self.index.symbols.iter().enumerate() {
            match slots.get(&(symbol.kind.as_str(), symbol.id.as_str())) {
                Some(&g) => groups[g].push(i),
                None => {
                    slots.insert((symbol.kind.as_str(), symbol.id.as_str()), groups.len());
                    groups.push(vec![i]);
                }
            }
        }
        drop(slots);
        let mut collisions = Vec::new();
        for mut group in groups {
            if group.len() == 1 {
                let i = group[0];
                let symbol = &mut self.index.symbols[i];
                if symbol.source_shadowed {
                    continue;
                }
                symbol.overridden = false;
                self.index.active.insert((symbol.kind.clone(), symbol.id.clone()), i);
                continue;
            }
            let symbols = &self.index.symbols;
            group.sort_by(|&a, &b| symbols[b].load_order.cmp(&symbols[a].load_order).then_with(|| compare_code_units(&symbols[a].path, &symbols[b].path)));
            let candidates: Vec<usize> = group.iter().copied().filter(|&i| !symbols[i].source_shadowed).collect();
            let Some(&active) = candidates.first() else { continue };
            let kind = symbols[active].kind.clone();
            let additive = matches!(kind.as_str(), "decision_category" | "technology_category" | "gui_element" | "texture");
            for &i in &group {
                let symbol = &mut self.index.symbols[i];
                symbol.overridden = if additive { symbol.source_shadowed } else { i != active };
            }
            let symbols = &self.index.symbols;
            self.index.active.insert((kind.clone(), symbols[active].id.clone()), active);
            let same_level: Vec<usize> = candidates.iter().copied().filter(|&i| symbols[i].load_order == symbols[active].load_order).collect();
            if !additive && same_level.len() > 1 && same_level.iter().any(|&i| self.owned(&symbols[i].path)) {
                let key = format!("{}:{}", kind, symbols[active].id);
                let mut diagnostic =
                    Diagnostic::new("INDEX_SYMBOL_COLLISION", Severity::Error, Category::Reference, format!("Multiple active definitions for {key}"));
                diagnostic.location = symbols[active].location.clone();
                diagnostic.related = Some(same_level.iter().skip(1).take(INDEX_RELATED_LOCATION_LIMIT).filter_map(|&i| symbols[i].location.clone()).collect());
                collisions.push(diagnostic);
            }
        }
        for diagnostic in collisions {
            self.add_diagnostic(diagnostic);
        }
        let mut unresolved = Vec::new();
        for reference in &self.index.references {
            if self.index.active.contains_key(&(reference.to_kind.clone(), reference.to.clone())) || !self.owned(&reference.path) {
                continue;
            }
            let partial = self.index.skipped_possible_kinds.contains(&reference.to_kind);
            let mut details = json!({ "referenceKind": reference.kind, "toKind": reference.to_kind, "from": reference.from });
            if partial {
                details["skippedSourceCount"] = json!(self.index.skipped_source_count);
            }
            let mut diagnostic = if partial {
                index_diagnostic(
                    "INDEX_UNRESOLVED_REFERENCE_PARTIAL",
                    Severity::Warning,
                    format!("The partial shared inventory cannot resolve {} reference {}; a skipped source could define it", reference.to_kind, reference.to),
                    details,
                )
            } else {
                index_diagnostic(
                    "INDEX_UNRESOLVED_REFERENCE",
                    Severity::Error,
                    format!("Unresolved {} reference: {}", reference.to_kind, reference.to),
                    details,
                )
            };
            diagnostic.location = reference.location.clone();
            unresolved.push(diagnostic);
        }
        for diagnostic in unresolved {
            self.add_diagnostic(diagnostic);
        }
        sort_diagnostics(&mut self.index.diagnostics);
    }
}

fn symbol_limit() -> Diagnostic {
    index_diagnostic(
        "INDEX_SYMBOL_LIMIT",
        Severity::Blocker,
        "Shared symbol index exceeds the configured record limit".into(),
        json!({ "limit": INDEX_RECORD_LIMIT }),
    )
}

fn reference_limit() -> Diagnostic {
    index_diagnostic(
        "INDEX_REFERENCE_LIMIT",
        Severity::Blocker,
        "Shared reference index exceeds the configured record limit".into(),
        json!({ "limit": INDEX_RECORD_LIMIT }),
    )
}

/// `SymbolIndex.fromEngine` over the engine's own per-file records.
pub(crate) fn build(files: &[Arc<ScannedFile>]) -> Result<WorkspaceIndex, ScanError> {
    let (definition_files, skipped_defaults) = selected_definition_files(files);
    let mut builder = Builder {
        index: WorkspaceIndex { complete: true, ..WorkspaceIndex::default() },
        definition_files,
        current_shadowed: false,
        symbol_limit_reported: false,
        reference_limit_reported: false,
        diagnostics_truncated: false,
    };
    for (i, diagnostics) in skipped_defaults {
        let diagnostics = diagnostics.into_iter().map(to_diagnostic).collect::<Result<Vec<_>, _>>()?;
        builder.record_skipped(&files[i], &diagnostics);
    }
    let mut ordered: Vec<&Arc<ScannedFile>> = files.iter().collect();
    ordered.sort_by(|a, b| a.load_order.cmp(&b.load_order).then_with(|| compare_code_units(&a.display_path, &b.display_path)));
    let definitions = &builder.definition_files;
    let answers: Vec<Result<Answer, ScanError>> = ordered.par_iter().map(|file| answer_for(file, definitions.contains(&file.display_path))).collect();
    for (file, answer) in ordered.into_iter().zip(answers) {
        let answer = answer?;
        builder.index.files.insert(file.display_path.clone(), file.clone());
        builder.current_shadowed = file.shadowed_by.is_some();
        if let Some(skip) = answer.skip {
            builder.record_skipped(file, &skip);
            continue;
        }
        for diagnostic in answer.diagnostics {
            builder.add_diagnostic(diagnostic);
        }
        for (kind, id, location, metadata) in answer.symbols {
            builder.add_symbol(file, kind, id, location, metadata);
        }
        for reference in answer.references {
            builder.add_reference(reference);
        }
        if answer.incomplete {
            builder.index.complete = false;
        }
    }
    builder.finalize();
    Ok(builder.index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(display: &str, kind: RootKind, load_order: u32, bytes: &str) -> Arc<ScannedFile> {
        let (_, relative) = display.split_once(':').unwrap();
        Arc::new(ScannedFile {
            absolute_path: String::new(),
            display_path: display.into(),
            relative_path: relative.into(),
            root_kind: kind,
            load_order,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: hoi4_core::canonical::sha256_hex(bytes.as_bytes()),
            bytes: bytes.as_bytes().to_vec(),
            shadowed_by: None,
        })
    }

    fn shadowed(file: &Arc<ScannedFile>, by: &str) -> Arc<ScannedFile> {
        Arc::new(ScannedFile { shadowed_by: Some(by.into()), ..(**file).clone() })
    }

    #[test]
    fn a_later_root_overrides_and_shadowed_sources_never_win() {
        let game = file("game:common/ideas/a.txt", RootKind::Game, 0, "ideas = { country = { x = { } } }\n");
        let modded = file("mod:common/ideas/b.txt", RootKind::Mod, 5, "ideas = { country = { x = { } } }\n");
        let index = build(&[game, modded]).unwrap();
        let active = index.active("idea", "x").unwrap();
        assert_eq!(active.path, "mod:common/ideas/b.txt");
        assert!(!active.overridden);
        let all: Vec<_> = index.of_kind("idea").collect();
        assert_eq!(all.len(), 2);
        assert!(all.iter().find(|s| s.path.starts_with("game:")).unwrap().overridden);
        assert!(index.complete);
    }

    #[test]
    fn a_shadowed_file_keeps_its_symbols_as_overridden_and_drops_its_references() {
        let base = file("game:common/ideas/a.txt", RootKind::Game, 0, "ideas = { country = { only = { } } }\n");
        let base = shadowed(&base, "mod:common/ideas/a.txt");
        let index = build(&[base]).unwrap();
        assert!(index.active("idea", "only").is_none());
        let symbol = index.of_kind("idea").next().unwrap();
        assert!(symbol.overridden && symbol.source_shadowed);
    }

    #[test]
    fn collisions_in_owned_files_and_unresolved_references_are_reported() {
        let a = file("mod:common/ideas/a.txt", RootKind::Mod, 5, "ideas = { country = { x = { } } }\n");
        let b = file("mod:common/ideas/b.txt", RootKind::Mod, 5, "ideas = { country = { x = { } } }\n");
        let focus = file(
            "mod:common/national_focus/t.txt",
            RootKind::Mod,
            5,
            "focus_tree = {\n\tid = t\n\tfocus = {\n\t\tid = f\n\t\tprerequisite = { focus = missing }\n\t}\n}\n",
        );
        let index = build(&[a, b, focus]).unwrap();
        let codes: Vec<&str> = index.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"INDEX_SYMBOL_COLLISION"), "{codes:?}");
        assert!(codes.contains(&"INDEX_UNRESOLVED_REFERENCE"), "{codes:?}");
        let collision = index.diagnostics.iter().find(|d| d.code == "INDEX_SYMBOL_COLLISION").unwrap();
        assert_eq!(collision.message, "Multiple active definitions for idea:x");
        assert_eq!(collision.related.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn additive_kinds_do_not_override_each_other() {
        let a = file("game:common/decisions/categories/a.txt", RootKind::Game, 0, "cat = { }\n");
        let b = file("mod:common/decisions/categories/b.txt", RootKind::Mod, 5, "cat = { }\n");
        let index = build(&[a, b]).unwrap();
        for symbol in index.of_kind("decision_category") {
            assert!(!symbol.overridden, "{}", symbol.path);
        }
    }

    #[test]
    fn a_default_map_selects_its_definition_table() {
        let default_map = file("mod:map/default.map", RootKind::Mod, 5, "definitions = \"defs.csv\"\n");
        let defs = file("mod:map/defs.csv", RootKind::Mod, 5, "1;10;20;30;land;false;plains;1\n");
        let ignored = file("mod:map/definition.csv", RootKind::Mod, 5, "2;10;20;31;land;false;plains;1\n");
        let index = build(&[default_map, defs, ignored]).unwrap();
        assert!(index.active("province", "1").is_some());
        assert!(index.active("province", "2").is_none());
        assert_eq!(index.active("province", "1").unwrap().metadata["color"], "10,20,30");
    }

    #[test]
    fn an_oversized_source_is_skipped_and_makes_the_index_partial() {
        let big = "a = b\n".repeat(SOURCE_MAX_BYTES / 6 + 1);
        let huge = file("mod:common/ideas/huge.txt", RootKind::Mod, 5, &big);
        let index = build(&[huge]).unwrap();
        assert!(!index.complete);
        assert_eq!(index.skipped_source_count, 1);
        assert_eq!(index.skipped_sources[0].reason_codes, ["SOURCE_FILE_SIZE_LIMIT"]);
        assert_eq!(index.skipped_sources[0].possible_symbol_kinds, ["idea"]);
        assert!(index.diagnostics.iter().any(|d| d.code == "INDEX_SOURCE_SKIPPED_LIMIT"));
        assert!(index.has_skipped_source_for_kind("idea"));
    }

    #[test]
    fn sources_outside_indexed_domains_never_make_the_index_partial() {
        let big = "a = b\n".repeat(SOURCE_MAX_BYTES / 6 + 1);
        let other = file("mod:common/other/huge.txt", RootKind::Mod, 5, &big);
        let index = build(&[other]).unwrap();
        assert!(index.complete);
        assert_eq!(index.skipped_source_count, 0);
    }

    #[test]
    fn locations_carry_line_column_and_offset_at_both_ends() {
        let focus = file("mod:common/national_focus/t.txt", RootKind::Mod, 5, "focus_tree = {\n\tid = t\n}\n");
        let index = build(&[focus]).unwrap();
        let tree = index.active("focus_tree", "t").unwrap();
        let location = tree.location.as_ref().unwrap();
        assert_eq!((location.start.line, location.start.column, location.start.offset), (1, 1, 0));
        assert_eq!(location.end.line, 3);
        assert_eq!(location.symbol.as_deref(), Some("t"));
    }
}
