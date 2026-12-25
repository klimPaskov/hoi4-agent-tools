//! `hoi4.compat_check`, operation `tool.compat_check`: one mod against another in both load orders
//! (mode `mod`), an ordered list of mods (mode `playset`), and what a game patch changed under the
//! mod's overrides (mode `patch`).
//!
//! Adapted from `src/hoi4_agent_tools/reference/compat.ts` and `compat-patch.ts` (commit
//! `1751fb71`; patch mode from the port saved on `at5-reference`). The removed references and the
//! playset mode are new. The server resolves the other mods and passes them as
//! `arguments.otherWorkspace` and `arguments.playsetWorkspaces`.
//!
//! Modes `mod` and `playset` keep what involves several mods: findings about one mod and the game
//! are not compatibility problems. Both list the references the loaded files still make to
//! definitions that another mod's `replace_path` or same-path file took away.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use hoi4_core::tool::{ToolRequest, ToolWorkspace};
use hoi4_engine::context::{self, Ctx, Walker, is_dynamic};
use hoi4_engine::findings::{Finding, Severity};
use hoi4_engine::index::Kind;
use hoi4_engine::workspace::{Hidden, LayerKind};
use hoi4_engine::{Analysis, Vocabulary, Workspace, WorkspaceOptions, defs};
use hoi4_syntax::{Document, Grammar, LocFile, grammar_for};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::paths::{canonical, is_within, normalise};
use crate::util::{
    ToolError, ToolOutcome, arg_str, arg_u64, arguments, compare_code_units, envelope, is_js_space, js_trim, registration_kind, set_check, truncate_utf16,
    utf16_len, workspace_of,
};

/// The data of a result stays well under the 32 KiB tool result limit.
pub const COMPAT_DATA_BUDGET_BYTES: usize = 24_000;
const MESSAGE_LIMIT: usize = 400;
const SUMMARY_LIMIT: usize = 600;
const REPLACE_FILES_SHOWN: usize = 5;
const DROPPED_CODES: [&str; 4] = ["OVERRIDE_DROPS_DEFINITION", "OVERRIDE_DROPS_ON_ACTION_HOOK", "OVERRIDE_BREAKS_REFERENCE", "OVERRIDE_CASE_ONLY_SHADOW"];

pub const SNAPSHOT_SCHEMA: &str = "hoi4-compat-snapshot/1";
pub const SNAPSHOT_FOLDER: &str = "compat-snapshots";
pub const MAX_COPIED_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SNAPSHOT_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_SNAPSHOTS: usize = 3;
const MAX_SNAPSHOT_FILES: usize = 20_000;
const HUNK_CONTEXT: usize = 3;
const HUNK_GAP: usize = 6;
const HUNK_MAX_LINES: usize = 40;
const HUNK_MAX_CHARS: usize = 1_500;
const HUNK_LINE_CHARS: usize = 160;
const DIFF_CELL_LIMIT: usize = 4_000_000;
const TEXT_SNIFF_BYTES: usize = 8_192;

/// A mod as the server resolved it: a registered workspace, or a folder that is only read.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModInput {
    id: String,
    name: String,
    mod_root: PathBuf,
    /// The mods this one is configured to load after.
    #[serde(default)]
    dependency_roots: Vec<PathBuf>,
}

impl ModInput {
    fn of(workspace: &ToolWorkspace) -> Self {
        Self {
            id: workspace.id.clone(),
            name: workspace.name.clone(),
            mod_root: PathBuf::from(&workspace.mod_root),
            dependency_roots: workspace.dependency_roots.iter().map(PathBuf::from).collect(),
        }
    }
}

fn resolved_mods<T: for<'de> Deserialize<'de>>(args: &Map<String, Value>, key: &str) -> Result<T, ToolError> {
    let raw = args.get(key).ok_or_else(|| ToolError::new("COMPAT_OTHER_NOT_RESOLVED", "The server did not resolve the other mod"))?;
    T::deserialize(raw).map_err(|error| ToolError::new("COMPAT_OTHER_NOT_RESOLVED", format!("The other mod is malformed: {error}")))
}

/// Collapse white space, trim and cut to `limit` UTF-16 units with an ellipsis.
fn clip(input: &str, limit: usize) -> String {
    let mut single = String::new();
    let mut in_space = false;
    for character in input.chars() {
        if is_js_space(character) {
            if !in_space {
                single.push(' ');
            }
            in_space = true;
        } else {
            single.push(character);
            in_space = false;
        }
    }
    let single = js_trim(&single);
    if utf16_len(single) <= limit { single.to_owned() } else { format!("{}…", truncate_utf16(single, limit - 1)) }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct ModRef {
    id: String,
    name: String,
}

impl From<&ModInput> for ModRef {
    fn from(input: &ModInput) -> Self {
        Self { id: input.id.clone(), name: input.name.clone() }
    }
}

#[derive(Debug, Serialize)]
struct Listed<T> {
    count: usize,
    omitted: usize,
    items: Vec<T>,
}

/// Keeps the first `limit` items and counts the rest.
fn bounded<T: Clone>(items: &[T], limit: usize) -> Listed<T> {
    Listed { count: items.len(), omitted: items.len().saturating_sub(limit), items: items.iter().take(limit).cloned().collect() }
}

#[derive(Debug, Clone, Serialize)]
struct CompatFinding {
    code: String,
    severity: Severity,
    subject: Option<String>,
    layer: String,
    path: String,
    message: String,
}

#[derive(Debug, Clone, Serialize)]
struct SameFile {
    path: String,
    winner: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplaceDrop {
    folder: String,
    file_count: usize,
    files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MissingItem {
    name: String,
    /// The mod that still refers to the name.
    layer: String,
    path: String,
    line: u32,
    /// The mod whose `replace_path` or same-path file takes the definition away.
    removed_by: String,
    /// `layer:path` of the definition that no longer loads.
    defined_in: String,
}

#[derive(Debug, Serialize)]
struct MissingKind {
    kind: &'static str,
    count: usize,
    omitted: usize,
    items: Vec<MissingItem>,
}

/// One missing reference, with the layers it is between.
#[derive(Debug, Clone)]
struct Missing {
    kind: Kind,
    item: MissingItem,
    referrer: usize,
    remover: usize,
}

fn missing_by_kind(missing: &[Missing], limit: usize) -> Vec<MissingKind> {
    let mut kinds: BTreeMap<&'static str, Vec<&MissingItem>> = BTreeMap::new();
    for entry in missing {
        kinds.entry(entry.kind.as_str()).or_default().push(&entry.item);
    }
    kinds
        .into_iter()
        .map(|(kind, items)| MissingKind {
            kind,
            count: items.len(),
            omitted: items.len().saturating_sub(limit),
            items: items.into_iter().take(limit).cloned().collect(),
        })
        .collect()
}

/// A missing localisation key or sprite shows wrong; anything else is dropped by the game.
fn is_cosmetic(kind: Kind) -> bool {
    matches!(kind, Kind::LocalisationKey | Kind::Sprite)
}

/// Builds with the largest list limit (at most `limit`) whose JSON stays within the data budget.
/// The counts stay complete; only the listed items shrink.
fn fit_to_budget<T: Serialize>(build: impl Fn(usize) -> T, limit: usize, budget: usize) -> T {
    let size = |data: &T| serde_json::to_vec(data).map_or(0, |bytes| bytes.len());
    let mut current = limit;
    let mut data = build(current);
    while current > 0 && size(&data) > budget {
        current = if current > 4 { current / 2 } else { current - 1 };
        data = build(current);
    }
    data
}

fn check_root(path: &Path) -> Result<(), ToolError> {
    if path.is_absolute() && path.is_dir() {
        Ok(())
    } else {
        Err(ToolError::new("ENGINE_INVALID_REQUEST", format!("{} is not an existing folder", path.display())))
    }
}

/// The game folder the command line would take: the workspace's, else `HOI4_GAME_DIR`, if it exists.
fn game_folder(game: Option<&str>) -> Option<PathBuf> {
    game.map(PathBuf::from).or_else(|| std::env::var_os("HOI4_GAME_DIR").map(PathBuf::from)).filter(|path| path.is_dir())
}

/// The game, the mods loaded first and the last mod, read for definitions, duplicates and overrides.
fn read(game: Option<&str>, include_dlc: bool, dependencies: Vec<PathBuf>, target: &Path) -> Result<Analysis, ToolError> {
    for root in dependencies.iter().map(PathBuf::as_path).chain([target]) {
        check_root(root)?;
    }
    let game = game_folder(game);
    let vocabulary = game.as_deref().map(Vocabulary::from_game).unwrap_or_default();
    let options = WorkspaceOptions { game, include_dlc, dependencies, target: Some(target.to_path_buf()) };
    Ok(Analysis::audit(Workspace::load(&options), vocabulary))
}

fn is_mod_layer(analysis: &Analysis, layer: usize) -> bool {
    matches!(analysis.workspace.layers[layer].kind, LayerKind::Mod | LayerKind::Dependency)
}

/// The mod layer that keeps a file from loading, following a chain of same-path files.
fn remover(analysis: &Analysis, file: usize) -> Option<usize> {
    let mut hidden = analysis.workspace.hidden[file].as_ref()?;
    loop {
        match hidden {
            Hidden::ReplacePath { by_layer, .. } => return is_mod_layer(analysis, *by_layer).then_some(*by_layer),
            Hidden::Overridden { by } => match &analysis.workspace.hidden[*by] {
                Some(next) => hidden = next,
                None => {
                    let layer = analysis.workspace.files[*by].layer;
                    return is_mod_layer(analysis, layer).then_some(layer);
                }
            },
        }
    }
}

/// The definitions of one file a mod keeps from loading, with the file and the mod's layer.
struct Unloaded {
    file: usize,
    by: usize,
    definitions: Vec<(Kind, String)>,
}

/// Definitions only files a mod keeps from loading have: `(kind, name)` to `(file, remover)`.
fn removed_definitions(analysis: &Analysis) -> HashMap<(Kind, String), (usize, usize)> {
    let hidden: Vec<(usize, usize)> = (0..analysis.workspace.files.len()).filter_map(|file| Some((file, remover(analysis, file)?))).collect();
    let found: Vec<Unloaded> = hidden
        .par_iter()
        .filter_map(|&(file, by)| {
            let source = &analysis.workspace.files[file];
            let path = source.relative.to_ascii_lowercase();
            let grammar = grammar_for(&path)?;
            let bytes = fs::read(&source.absolute).ok()?;
            let definitions = match grammar {
                Grammar::Localisation => defs::localisation_definitions(&LocFile::parse(bytes), file),
                Grammar::Script => defs::script_definitions(&Document::parse(bytes), &path, file),
            };
            let gone = definitions.into_iter().filter(|d| !analysis.index.contains_folded(d.kind, &d.name)).map(|d| (d.kind, d.name)).collect();
            Some(Unloaded { file, by, definitions: gone })
        })
        .collect();
    let mut removed = HashMap::new();
    for Unloaded { file, by, definitions } in found {
        for definition in definitions {
            removed.entry(definition).or_insert((file, by));
        }
    }
    removed
}

/// Every reference a loaded mod file makes to a definition another mod took away, sorted.
fn missing_references(analysis: &Analysis) -> Vec<Missing> {
    let removed = removed_definitions(analysis);
    if removed.is_empty() {
        return Vec::new();
    }
    let layers = &analysis.workspace.layers;
    let found: Vec<Vec<Missing>> = analysis
        .parsed
        .par_iter()
        .map(|parsed| {
            let source = &analysis.workspace.files[parsed.file];
            let path = source.relative.to_ascii_lowercase();
            if !is_mod_layer(analysis, source.layer) || !parsed.script {
                return Vec::new();
            }
            let (Some(slot), Ok(bytes)) = (context::file_model(&path), fs::read(&source.absolute)) else { return Vec::new() };
            let document = Document::parse(bytes);
            let mut walker = Walker::new(&document, &analysis.vocab, true);
            walker.walk_file(slot);
            let mut out = Vec::new();
            let mut push = |kind: Kind, name: &str, start: u32| {
                let Some(&(file, by)) = removed.get(&(kind, name.to_string())) else { return false };
                if by == source.layer {
                    return false;
                }
                let definition = &analysis.workspace.files[file];
                out.push(Missing {
                    kind,
                    item: MissingItem {
                        name: clip(name, 256),
                        layer: layers[source.layer].name.clone(),
                        path: source.relative.clone(),
                        line: document.position(start).0,
                        removed_by: layers[by].name.clone(),
                        defined_in: clip(&format!("{}:{}", layers[definition.layer].name, definition.relative), 512),
                    },
                    referrer: source.layer,
                    remover: by,
                });
                true
            };
            for reference in &walker.facts.references {
                if is_dynamic(&reference.name) || reference.name.contains(':') || analysis.index.contains_folded(reference.kind, &reference.name) {
                    continue;
                }
                push(reference.kind, &reference.name, reference.start);
            }
            // A command that is no documented word can be a scripted call or a scope.
            for command in &walker.facts.commands {
                let scripted = if command.ctx == Ctx::Effect { Kind::ScriptedEffect } else { Kind::ScriptedTrigger };
                let candidates = [scripted, Kind::CountryTag, Kind::Character, Kind::State];
                if candidates.iter().any(|kind| analysis.index.contains_folded(*kind, &command.key)) {
                    continue;
                }
                let _ = candidates.iter().any(|kind| push(*kind, &command.key, command.start));
            }
            out
        })
        .collect();
    let mut missing: Vec<Missing> = found.into_iter().flatten().collect();
    missing.sort_by(|a, b| {
        (a.kind.as_str(), &a.item.name, &a.item.layer, &a.item.path, a.item.line).cmp(&(
            b.kind.as_str(),
            &b.item.name,
            &b.item.layer,
            &b.item.path,
            b.item.line,
        ))
    });
    // One entry per name and file, at its first line.
    missing.dedup_by(|a, b| a.kind == b.kind && a.item.name == b.item.name && a.item.layer == b.item.layer && a.item.path == b.item.path);
    missing
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
    }
}

fn pick_findings(findings: &[Finding], keep: impl Fn(&Finding) -> bool) -> Vec<CompatFinding> {
    let mut picked: Vec<CompatFinding> = findings
        .iter()
        .filter(|finding| keep(finding))
        .map(|finding| CompatFinding {
            code: finding.code.clone(),
            severity: finding.severity,
            subject: finding.subject.clone(),
            layer: finding.layer.clone(),
            path: finding.path.clone(),
            message: clip(&finding.message, MESSAGE_LIMIT),
        })
        .collect();
    picked.sort_by(|a, b| {
        (severity_rank(a.severity), &a.code, &a.path, a.subject.as_deref().unwrap_or(""), &a.message).cmp(&(
            severity_rank(b.severity),
            &b.code,
            &b.path,
            b.subject.as_deref().unwrap_or(""),
            &b.message,
        ))
    });
    picked
}

/// A descriptor's replace_path as a folder below the mod root, or `None` when it is not one.
fn replace_folder(raw: &str) -> Option<String> {
    let slashed = raw.replace('\\', "/");
    let folder = slashed.trim_matches('/');
    if folder.is_empty() || folder.contains(['\0', ':']) || folder.split('/').any(|segment| matches!(segment, "" | "." | "..")) {
        return None;
    }
    Some(folder.to_owned())
}

/// Files a mod ships directly in the folders another mod replaces. The folders come from a
/// descriptor, so each is checked to stay inside the mod root, and only plain files count.
fn shipped_in_folders(root: &Path, folders: &[String]) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for raw in folders {
        let Some(folder) = replace_folder(raw) else { continue };
        if !seen.insert(folder.to_lowercase()) {
            continue;
        }
        let Ok(real) = canonical(&folder.split('/').fold(root.to_path_buf(), |path, part| path.join(part))) else { continue };
        if !is_within(root, &real) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&real) else { continue };
        let mut files: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        files.sort_by(|a, b| compare_code_units(a, b));
        if !files.is_empty() {
            found.push((folder, files));
        }
    }
    found
}

/// Everything one load order tells about the pair, before any list is bounded.
struct Order {
    first: ModRef,
    second: ModRef,
    same_file: Vec<SameFile>,
    duplicates: Vec<CompatFinding>,
    dropped: Vec<CompatFinding>,
    replace_drops: Vec<ReplaceDrop>,
    missing: Vec<Missing>,
}

impl Order {
    fn count(&self, severity: Severity) -> usize {
        self.duplicates.iter().chain(&self.dropped).filter(|finding| finding.severity == severity).count()
    }

    fn errors(&self) -> usize {
        self.count(Severity::Error) + self.missing.iter().filter(|m| !is_cosmetic(m.kind)).count()
    }

    fn warnings(&self) -> usize {
        self.count(Severity::Warning)
            + self.replace_drops.iter().map(|drop| drop.file_count).sum::<usize>()
            + self.missing.iter().filter(|m| is_cosmetic(m.kind)).count()
    }

    fn clashes(&self) -> bool {
        self.same_file.len() + self.errors() + self.warnings() + self.replace_drops.len() > 0
    }

    fn describe(&self) -> String {
        format!(
            "{} after {}: {} errors, {} warnings, {} files at the same path, {} references removed",
            self.second.name,
            self.first.name,
            self.errors(),
            self.warnings(),
            self.same_file.len(),
            self.missing.len()
        )
    }

    fn data(&self, limit: usize) -> LoadOrder {
        LoadOrder {
            first: self.first.clone(),
            second: self.second.clone(),
            errors: self.errors(),
            warnings: self.warnings(),
            same_file: bounded(&self.same_file, limit),
            duplicate_definitions: bounded(&self.duplicates, limit),
            dropped: bounded(&self.dropped, limit),
            replace_path_drops: bounded(&self.replace_drops, limit),
            missing_references: missing_by_kind(&self.missing, limit),
        }
    }
}

/// One load order: `first` loaded just before `second`.
fn load_order(analysis: &Analysis, first: &ModInput, second: &ModInput) -> Result<Order, ToolError> {
    let layers = &analysis.workspace.layers;
    let [.., loaded_first, loaded_second] = layers.as_slice() else {
        return Err(ToolError::new("COMPAT_ENGINE_LAYERS", "The two mods are not the last two layers"));
    };
    let pair = (layers.len() - 2, layers.len() - 1);
    let first_prefix = format!("{}:", loaded_first.name);
    let first_marker = format!(" {}:", loaded_first.name);
    let dependency_marker = format!("dependency {} in ", loaded_first.name);
    let mut same_file: Vec<SameFile> = analysis
        .overrides
        .iter()
        .filter(|entry| entry.replaced.iter().any(|replaced| replaced.starts_with(&first_prefix)))
        .map(|entry| SameFile { path: entry.path.clone(), winner: second.name.clone() })
        .collect();
    same_file.sort_by(|a, b| compare_code_units(&a.path, &b.path));
    let duplicates = pick_findings(&analysis.findings, |f| f.code == "LINT_DUPLICATE_ACROSS_LAYERS" && f.message.contains(&dependency_marker));
    let dropped =
        pick_findings(&analysis.findings, |f| DROPPED_CODES.contains(&f.code.as_str()) && f.severity != Severity::Info && f.message.contains(&first_marker));
    let replace_drops: Vec<ReplaceDrop> = {
        let mut drops: Vec<ReplaceDrop> = shipped_in_folders(&first.mod_root, &loaded_second.replace_paths)
            .into_iter()
            .map(|(folder, files)| ReplaceDrop { folder, file_count: files.len(), files: files.into_iter().take(REPLACE_FILES_SHOWN).collect() })
            .collect();
        drops.sort_by(|a, b| a.folder.cmp(&b.folder));
        drops
    };
    // Between the two mods, and not a broken scripted call already listed under dropped.
    let missing = missing_references(analysis)
        .into_iter()
        .filter(|m| (m.referrer, m.remover) == (pair.0, pair.1) || (m.referrer, m.remover) == (pair.1, pair.0))
        .filter(|m| {
            !dropped.iter().any(|d| d.code == "OVERRIDE_BREAKS_REFERENCE" && d.path == m.item.path && d.subject.as_deref() == Some(m.item.name.as_str()))
        })
        .collect();
    Ok(Order { first: first.into(), second: second.into(), same_file, duplicates, dropped, replace_drops, missing })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LoadOrder {
    first: ModRef,
    second: ModRef,
    errors: usize,
    warnings: usize,
    same_file: Listed<SameFile>,
    duplicate_definitions: Listed<CompatFinding>,
    dropped: Listed<CompatFinding>,
    replace_path_drops: Listed<ReplaceDrop>,
    missing_references: Vec<MissingKind>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LessLoss {
    loads_last: ModRef,
    errors: usize,
    warnings: usize,
    other_order_errors: usize,
    other_order_warnings: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModData {
    mode: &'static str,
    workspace: ModRef,
    other: ModRef,
    verdict: &'static str,
    less_loss: Option<LessLoss>,
    summary: String,
    load_orders: Vec<LoadOrder>,
    notes: Vec<&'static str>,
    duration_ms: u64,
}

const REFERENCES_NOTE: &str = "missingReferences lists references of the kinds the engine models, in the folders it models, to definitions that a replace_path or a same-path file keeps from loading. Other references are not checked.";
const NOT_PROOF_NOTE: &str = "No result here shows that mods work together: script that shares no file or definition can still clash in the game.";

/// Conflicts or not, and the order that loses less.
fn compare(a: &Order, b: &Order) -> (&'static str, Option<LessLoss>, String) {
    let clashes = a.clashes() || b.clashes();
    if !clashes {
        let summary = format!(
            "No shared files, definitions or removed references between {} and {} in either load order. This does not show that the two work together.",
            a.first.name, a.second.name
        );
        return ("no_conflicts", None, clip(&summary, SUMMARY_LIMIT));
    }
    let difference = a.errors().cmp(&b.errors()).then_with(|| a.warnings().cmp(&b.warnings()));
    let less = match difference {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Less => Some((a, b)),
        std::cmp::Ordering::Greater => Some((b, a)),
    }
    .map(|(winner, loser)| LessLoss {
        loads_last: winner.second.clone(),
        errors: winner.errors(),
        warnings: winner.warnings(),
        other_order_errors: loser.errors(),
        other_order_warnings: loser.warnings(),
    });
    let advice = less.as_ref().map_or_else(
        || "Both load orders lose the same number of errors and warnings.".to_string(),
        |l| {
            format!(
                "Loading {} last loses less ({} errors and {} warnings, against {} and {}).",
                l.loads_last.name, l.errors, l.warnings, l.other_order_errors, l.other_order_warnings
            )
        },
    );
    let summary = format!("Conflicts. {}. {}. {advice}", a.describe(), b.describe());
    ("conflicts", less, clip(&summary, SUMMARY_LIMIT))
}

/// The mods loaded before `checked` when `before` loads just before it.
fn dependencies_for(checked: &ModInput, before: &ModInput) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in &checked.dependency_roots {
        if *root != before.mod_root && *root != checked.mod_root && !roots.contains(root) {
            roots.push(root.clone());
        }
    }
    roots.push(before.mod_root.clone());
    roots
}

fn check_mod(workspace: &ToolWorkspace, args: &Map<String, Value>) -> Result<ModData, ToolError> {
    let started = Instant::now();
    let other: ModInput = resolved_mods(args, "otherWorkspace")?;
    let subject = ModInput::of(workspace);
    if other.mod_root == subject.mod_root {
        return Err(ToolError::new("COMPAT_OTHER_IS_SELF", "The other mod is the mod being checked"));
    }
    let limit = arg_u64(args, "limit", 10) as usize;
    let include_dlc = !workspace.dlc_layers.is_empty();
    // One load order at a time: each holds every file of the game and both mods.
    let order = |checked: &ModInput, before: &ModInput| -> Result<Order, ToolError> {
        let analysis = read(workspace.game_root.as_deref(), include_dlc, dependencies_for(checked, before), &checked.mod_root)?;
        load_order(&analysis, before, checked)
    };
    let other_first = order(&subject, &other)?;
    let workspace_first = order(&other, &subject)?;
    let (verdict, less_loss, summary) = compare(&other_first, &workspace_first);
    let build = |limit: usize| ModData {
        mode: "mod",
        workspace: (&subject).into(),
        other: (&other).into(),
        verdict,
        less_loss: less_loss.clone(),
        summary: summary.clone(),
        load_orders: vec![other_first.data(limit), workspace_first.data(limit)],
        notes: vec![
            "Only findings that involve both mods are listed. Findings about one mod and the game are left out.",
            "A file at the same path replaces the whole file of the mod that loads first. What it drops is listed under dropped.",
            "Errors and warnings count every duplicate definition, every dropped or broken definition, every removed reference and every file a replace_path unloads, not only the ones listed.",
            REFERENCES_NOTE,
            NOT_PROOF_NOTE,
        ],
        duration_ms: started.elapsed().as_millis() as u64,
    };
    Ok(fit_to_budget(build, limit, COMPAT_DATA_BUDGET_BYTES))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplacedFolder {
    by: String,
    folder: String,
    files_unloaded: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaysetData {
    mode: &'static str,
    workspace: ModRef,
    load_order: Vec<ModRef>,
    verdict: &'static str,
    summary: String,
    replace_paths: Listed<ReplacedFolder>,
    missing_references: Vec<MissingKind>,
    notes: Vec<&'static str>,
    duration_ms: u64,
}

fn replaced_folders(analysis: &Analysis) -> Vec<ReplacedFolder> {
    let mut folders: BTreeMap<(usize, String), usize> = BTreeMap::new();
    for hidden in &analysis.workspace.hidden {
        if let Some(Hidden::ReplacePath { by_layer, path }) = hidden {
            *folders.entry((*by_layer, path.to_ascii_lowercase())).or_default() += 1;
        }
    }
    folders
        .into_iter()
        .map(|((layer, folder), files_unloaded)| ReplacedFolder { by: analysis.workspace.layers[layer].name.clone(), folder, files_unloaded })
        .collect()
}

fn check_playset(workspace: &ToolWorkspace, args: &Map<String, Value>) -> Result<PlaysetData, ToolError> {
    let started = Instant::now();
    let mut playset: Vec<ModInput> = resolved_mods(args, "playsetWorkspaces")?;
    let subject = ModInput::of(workspace);
    let limit = arg_u64(args, "limit", 10) as usize;
    if !playset.iter().any(|entry| entry.mod_root == subject.mod_root) {
        playset.push(subject.clone());
    }
    let mut roots: Vec<PathBuf> = subject.dependency_roots.iter().filter(|root| playset.iter().all(|entry| entry.mod_root != **root)).cloned().collect();
    roots.extend(playset.iter().map(|entry| entry.mod_root.clone()));
    let Some(last) = roots.pop() else { return Err(ToolError::new("ENGINE_INVALID_REQUEST", "the playset is empty")) };
    let analysis = read(workspace.game_root.as_deref(), !workspace.dlc_layers.is_empty(), roots, &last)?;
    let missing = missing_references(&analysis);
    let replaced = replaced_folders(&analysis);
    let names = playset.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>().join(", ");
    let (verdict, summary) = if missing.is_empty() {
        ("no_missing_references", format!("No removed references found loading {names}. This does not show that they work together."))
    } else {
        ("missing_references", format!("{} references point at definitions this playset no longer loads ({names}).", missing.len()))
    };
    let build = |limit: usize| PlaysetData {
        mode: "playset",
        workspace: (&subject).into(),
        load_order: playset.iter().map(ModRef::from).collect(),
        verdict,
        summary: clip(&summary, SUMMARY_LIMIT),
        replace_paths: bounded(&replaced, limit),
        missing_references: missing_by_kind(&missing, limit),
        notes: vec![
            "The mods load in this order: a later file at the same path replaces the earlier one, and a replace_path unloads the earlier files of its folder.",
            REFERENCES_NOTE,
            "A reference that no mod of the playset and not the game ever defined is not listed: check the mod alone for that.",
            NOT_PROOF_NOTE,
        ],
        duration_ms: started.elapsed().as_millis() as u64,
    };
    Ok(fit_to_budget(build, limit, COMPAT_DATA_BUDGET_BYTES))
}

/// The override audit of the mod against the game, in the report shape the snapshots read.
fn override_report(mod_root: &Path, game: &str, dependencies: &[String], include_dlc: bool) -> Result<Value, ToolError> {
    let analysis = read(Some(game), include_dlc, dependencies.iter().map(PathBuf::from).collect(), mod_root)?;
    let report = hoi4_engine::report::build(&analysis, None, Severity::Error, &|_| None);
    serde_json::to_value(&report).map_err(|error| ToolError::new("ENGINE_UNAVAILABLE", format!("the engine report cannot be read: {error}")))
}

fn layers(report: &Value) -> &[Value] {
    report["inputs"]["layers"].as_array().map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn mod_ref(workspace: &ToolWorkspace) -> Value {
    json!({ "id": workspace.id, "name": workspace.name })
}

// ---------------------------------------------------------------------------------------------
// Mode patch: snapshots

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotFile {
    layer: String,
    path: String,
    sha256: String,
    size: u64,
    /// The file looks like text (no NUL byte in its start).
    text: bool,
    /// A copy of the file is stored for diffing.
    copied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    build: String,
    sequence: u64,
    /// Files beyond the per-snapshot file limit, not recorded.
    unrecorded: u64,
    files: Vec<SnapshotFile>,
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    fn valid(&self) -> bool {
        self.schema == SNAPSHOT_SCHEMA
            && (1..=64).contains(&utf16_len(&self.build))
            && self.sequence >= 1
            && self.files.len() <= MAX_SNAPSHOT_FILES
            && self.files.iter().all(|file| utf16_len(&file.layer) <= 512 && utf16_len(&file.path) <= 1024 && is_hex(&file.sha256, 64))
    }
}

struct StoredSnapshot {
    manifest: Manifest,
    directory: PathBuf,
    bytes: u64,
}

fn sha256_text(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn directory_key(build: &str) -> String {
    sha256_text(build)[..16].to_owned()
}

/// A vanilla file the mod overrides.
#[derive(Clone, Debug)]
pub struct VanillaFile {
    pub layer: String,
    /// Relative to the layer root, forward slashes.
    pub path: String,
    pub absolute: PathBuf,
}

fn safe_relative(raw: &str) -> Option<String> {
    replace_folder(raw)
}

/// The game and DLC files the mod replaces: the `replaced` side of the check's override entries,
/// and the files the game and DLCs ship directly in the mod's replace_path folders.
pub fn overridden_vanilla_files(report: &Value) -> Vec<VanillaFile> {
    let all = layers(report);
    let vanilla: Vec<&Value> = all.iter().filter(|layer| matches!(text(layer, "kind"), "game" | "dlc")).collect();
    let mut found: Vec<VanillaFile> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    let mut add = |layer: &Value, relative: String| {
        let key = format!("{}\0{relative}", text(layer, "name"));
        if keys.insert(key) {
            let absolute = relative.split('/').fold(PathBuf::from(text(layer, "path")), |path, part| path.join(part));
            found.push(VanillaFile { layer: text(layer, "name").to_owned(), path: relative, absolute });
        }
    };
    for entry in report["overrides"].as_array().into_iter().flatten() {
        for replaced in entry["replaced"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let Some(layer) = vanilla.iter().find(|layer| replaced.starts_with(&format!("{}:", text(layer, "name")))) else { continue };
            if let Some(relative) = safe_relative(&replaced[text(layer, "name").len() + 1..]) {
                add(layer, relative);
            }
        }
    }
    let module = all.iter().rev().find(|layer| text(layer, "kind") == "mod");
    let mut seen: HashSet<String> = HashSet::new();
    for raw in module.and_then(|layer| layer["replace_paths"].as_array()).into_iter().flatten().filter_map(Value::as_str) {
        if !seen.insert(raw.to_owned()) {
            continue;
        }
        let Some(folder) = safe_relative(raw) else { continue };
        for layer in &vanilla {
            let layer_path = PathBuf::from(text(layer, "path"));
            let directory = folder.split('/').fold(layer_path.clone(), |path, part| path.join(part));
            let Ok(real) = canonical(&directory) else { continue };
            if !is_within(&layer_path, &real) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&real) else { continue };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                    add(layer, format!("{folder}/{}", entry.file_name().to_string_lossy()));
                }
            }
        }
    }
    found.sort_by(|left, right| compare_code_units(&left.layer, &right.layer).then_with(|| compare_code_units(&left.path, &right.path)));
    found
}

/// The path of an existing or future descendant with its existing part resolved, like `canonicalPath`.
fn canonical_lenient(path: &Path) -> PathBuf {
    let absolute = normalise(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = absolute.clone();
    loop {
        if let Ok(real) = canonical(&cursor) {
            return suffix.iter().rev().fold(real, |path, part| path.join(part));
        }
        let Some(parent) = cursor.parent().map(Path::to_path_buf) else { return absolute };
        let Some(name) = cursor.file_name().map(std::ffi::OsString::from) else { return absolute };
        suffix.push(name);
        cursor = parent;
    }
}

fn snapshots_root(cache_root: &Path) -> Result<PathBuf, ToolError> {
    let candidate = canonical_lenient(&cache_root.join(SNAPSHOT_FOLDER));
    if !is_within(cache_root, &candidate) {
        return Err(ToolError::new("PATH_GENERATED_ROOT_ESCAPE", "Generated storage path escapes its configured root"));
    }
    Ok(candidate)
}

fn directory_size(directory: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(directory.join("files")) else { return 0 };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
}

/// Every valid snapshot in the cache folder, newest first. A damaged one is ignored.
fn list_snapshots(cache_root: &Path) -> Result<Vec<StoredSnapshot>, ToolError> {
    let root = snapshots_root(cache_root)?;
    let Ok(entries) = std::fs::read_dir(&root) else { return Ok(Vec::new()) };
    let mut snapshots: Vec<StoredSnapshot> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_hex(&name, 16) {
            continue;
        }
        let directory = root.join(&name);
        let Ok(raw) = std::fs::read(directory.join("manifest.json")) else { continue };
        let Ok(manifest) = serde_json::from_slice::<Manifest>(&raw) else { continue };
        if !manifest.valid() || directory_key(&manifest.build) != name {
            continue;
        }
        let bytes = directory_size(&directory);
        snapshots.push(StoredSnapshot { manifest, directory, bytes });
    }
    snapshots.sort_by(|left, right| right.manifest.sequence.cmp(&left.manifest.sequence));
    Ok(snapshots)
}

struct Hashed {
    sha256: String,
    size: u64,
    text: bool,
    content: Option<Vec<u8>>,
}

fn hash_file(file: &Path, max_copied: u64) -> Option<Hashed> {
    let info = std::fs::metadata(file).ok()?;
    if !info.is_file() {
        return None;
    }
    if info.len() <= max_copied {
        let content = std::fs::read(file).ok()?;
        return Some(Hashed {
            sha256: Sha256::digest(&content).iter().map(|byte| format!("{byte:02x}")).collect(),
            size: content.len() as u64,
            text: !content[..content.len().min(TEXT_SNIFF_BYTES)].contains(&0),
            content: Some(content),
        });
    }
    let mut reader = std::fs::File::open(file).ok()?;
    let mut hash = Sha256::new();
    let mut head: Vec<u8> = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        if head.len() < TEXT_SNIFF_BYTES {
            let room = TEXT_SNIFF_BYTES - head.len();
            head.extend_from_slice(&buffer[..read.min(room)]);
        }
    }
    Some(Hashed { sha256: hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect(), size: info.len(), text: !head.contains(&0), content: None })
}

struct Recorded {
    manifest: Manifest,
    bytes: u64,
    pruned: Vec<String>,
}

fn remove_below(root: &Path, directory: &Path) {
    // Only folders inside the snapshot storage are ever removed.
    if directory != root && is_within(root, directory) {
        let _ = std::fs::remove_dir_all(directory);
    }
}

/// Store the snapshot of `build` and prune the oldest beyond three. A snapshot of the same build
/// is replaced; the new one is written beside the others and renamed into place.
fn record_snapshot(cache_root: &Path, build: &str, files: &[VanillaFile], max_copied: u64, max_bytes: u64) -> Result<Recorded, ToolError> {
    let root = snapshots_root(cache_root)?;
    std::fs::create_dir_all(&root).map_err(|error| ToolError::new("INTERNAL_ERROR", format!("cannot create the snapshot folder: {error}")))?;
    let existing = list_snapshots(cache_root)?;
    let sequence = existing.iter().map(|snapshot| snapshot.manifest.sequence).max().unwrap_or(0) + 1;
    let key = directory_key(build);
    let nonce = sha256_text(&format!("{}{:?}", std::process::id(), std::time::SystemTime::now()));
    let staging = root.join(format!(".writing-{key}-{}", &nonce[..12]));
    let io = |error: std::io::Error| ToolError::new("INTERNAL_ERROR", format!("cannot write the snapshot: {error}"));
    std::fs::create_dir_all(staging.join("files")).map_err(io)?;
    let result = (|| -> Result<Recorded, ToolError> {
        let mut recorded: Vec<SnapshotFile> = Vec::new();
        let mut stored: HashSet<String> = HashSet::new();
        let mut copied_bytes = 0u64;
        for file in files.iter().take(MAX_SNAPSHOT_FILES) {
            let Some(hashed) = hash_file(&file.absolute, max_copied) else { continue };
            let mut copied = false;
            if let (true, Some(content)) = (hashed.text, hashed.content.as_ref()) {
                if stored.contains(&hashed.sha256) {
                    copied = true;
                } else if copied_bytes + hashed.size <= max_bytes {
                    std::fs::write(staging.join("files").join(&hashed.sha256), content).map_err(io)?;
                    stored.insert(hashed.sha256.clone());
                    copied_bytes += hashed.size;
                    copied = true;
                }
            }
            recorded.push(SnapshotFile {
                layer: file.layer.clone(),
                path: file.path.clone(),
                sha256: hashed.sha256,
                size: hashed.size,
                text: hashed.text,
                copied,
            });
        }
        let manifest = Manifest {
            schema: SNAPSHOT_SCHEMA.to_owned(),
            build: build.to_owned(),
            sequence,
            unrecorded: files.len().saturating_sub(MAX_SNAPSHOT_FILES) as u64,
            files: recorded,
        };
        std::fs::write(staging.join("manifest.json"), format!("{}\n", serde_json::to_string(&manifest).expect("a manifest serialises"))).map_err(io)?;
        let final_directory = root.join(&key);
        remove_below(&root, &final_directory);
        std::fs::rename(&staging, &final_directory).map_err(io)?;
        let mut pruned = Vec::new();
        for old in list_snapshots(cache_root)?.into_iter().skip(MAX_SNAPSHOTS) {
            remove_below(&root, &old.directory);
            pruned.push(old.manifest.build.clone());
        }
        Ok(Recorded { manifest, bytes: copied_bytes, pruned })
    })();
    if result.is_err() {
        remove_below(&root, &staging);
    }
    result
}

// ---------------------------------------------------------------------------------------------
// Diff

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Same,
    Removed,
    Added,
}

impl LineKind {
    fn mark(self) -> char {
        match self {
            LineKind::Same => ' ',
            LineKind::Removed => '-',
            LineKind::Added => '+',
        }
    }
}

struct Operation {
    kind: LineKind,
    line: String,
}

fn split_lines(input: &str) -> Vec<String> {
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut lines: Vec<String> = body.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Line operations from the older text to the newer; a common prefix and suffix are trimmed first.
fn diff_lines(older: &[String], newer: &[String]) -> Vec<Operation> {
    let mut start = 0;
    while start < older.len() && start < newer.len() && older[start] == newer[start] {
        start += 1;
    }
    let (mut end_old, mut end_new) = (older.len(), newer.len());
    while end_old > start && end_new > start && older[end_old - 1] == newer[end_new - 1] {
        end_old -= 1;
        end_new -= 1;
    }
    let mut operations: Vec<Operation> = older[..start].iter().map(|line| Operation { kind: LineKind::Same, line: line.clone() }).collect();
    let (a, b) = (&older[start..end_old], &newer[start..end_new]);
    if a.len() * b.len() > DIFF_CELL_LIMIT {
        operations.extend(a.iter().map(|line| Operation { kind: LineKind::Removed, line: line.clone() }));
        operations.extend(b.iter().map(|line| Operation { kind: LineKind::Added, line: line.clone() }));
    } else {
        let width = b.len() + 1;
        let mut table = vec![0u32; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                table[i * width + j] = if a[i] == b[j] { table[(i + 1) * width + j + 1] + 1 } else { table[(i + 1) * width + j].max(table[i * width + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                operations.push(Operation { kind: LineKind::Same, line: a[i].clone() });
                i += 1;
                j += 1;
            } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
                operations.push(Operation { kind: LineKind::Removed, line: a[i].clone() });
                i += 1;
            } else {
                operations.push(Operation { kind: LineKind::Added, line: b[j].clone() });
                j += 1;
            }
        }
        operations.extend(a[i..].iter().map(|line| Operation { kind: LineKind::Removed, line: line.clone() }));
        operations.extend(b[j..].iter().map(|line| Operation { kind: LineKind::Added, line: line.clone() }));
    }
    operations.extend(older[end_old..].iter().map(|line| Operation { kind: LineKind::Same, line: line.clone() }));
    operations
}

struct TextChange {
    old_lines: usize,
    new_lines: usize,
    lines_added: usize,
    lines_removed: usize,
    first_hunk: Option<String>,
}

/// Line counts and the first hunk of a unified diff between two texts.
fn describe_text_change(older: &str, newer: &str) -> TextChange {
    let old_lines = split_lines(older);
    let new_lines = split_lines(newer);
    let operations = diff_lines(&old_lines, &new_lines);
    let lines_added = operations.iter().filter(|op| op.kind == LineKind::Added).count();
    let lines_removed = operations.iter().filter(|op| op.kind == LineKind::Removed).count();
    let Some(first) = operations.iter().position(|op| op.kind != LineKind::Same) else {
        return TextChange { old_lines: old_lines.len(), new_lines: new_lines.len(), lines_added, lines_removed, first_hunk: None };
    };
    let begin = first.saturating_sub(HUNK_CONTEXT);
    let mut last_change = first;
    let mut gap = 0;
    for (index, operation) in operations.iter().enumerate().skip(first) {
        if operation.kind == LineKind::Same {
            gap += 1;
            if gap > HUNK_GAP {
                break;
            }
        } else {
            gap = 0;
            last_change = index;
        }
        if index - begin >= HUNK_MAX_LINES {
            last_change = last_change.min(index);
            break;
        }
    }
    let end = operations.len().min(last_change + HUNK_CONTEXT + 1).min(begin + HUNK_MAX_LINES);
    let window = &operations[begin..end];
    let before = &operations[..begin];
    let old_start = before.iter().filter(|op| op.kind != LineKind::Added).count() + 1;
    let new_start = before.iter().filter(|op| op.kind != LineKind::Removed).count() + 1;
    let old_count = window.iter().filter(|op| op.kind != LineKind::Added).count();
    let new_count = window.iter().filter(|op| op.kind != LineKind::Removed).count();
    let clip_line = |line: &str| if utf16_len(line) > HUNK_LINE_CHARS { format!("{}…", truncate_utf16(line, HUNK_LINE_CHARS - 1)) } else { line.to_owned() };
    let body: Vec<String> = window.iter().map(|op| format!("{}{}", op.kind.mark(), clip_line(&op.line))).collect();
    let mut hunk = format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{}", body.join("\n"));
    if utf16_len(&hunk) > HUNK_MAX_CHARS {
        hunk = format!("{}…", truncate_utf16(&hunk, HUNK_MAX_CHARS - 1));
    }
    TextChange { old_lines: old_lines.len(), new_lines: new_lines.len(), lines_added, lines_removed, first_hunk: Some(hunk) }
}

// ---------------------------------------------------------------------------------------------
// Comparison

struct Comparison {
    from: String,
    to: String,
    changed: usize,
    added: usize,
    removed: usize,
    unchanged: usize,
    no_longer_overridden: usize,
    /// Changed, removed and added files, in that order, then by layer and path.
    files: Vec<Map<String, Value>>,
}

fn copy_text(snapshot: &StoredSnapshot, file: &SnapshotFile) -> Option<String> {
    if !file.copied {
        return None;
    }
    std::fs::read(snapshot.directory.join("files").join(&file.sha256)).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn row(file: &SnapshotFile, change: &str, extra: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("path".into(), json!(file.path));
    map.insert("layer".into(), json!(file.layer));
    map.insert("change".into(), json!(change));
    map.insert("binary".into(), json!(!file.text));
    for key in ["oldLines", "newLines", "linesAdded", "linesRemoved", "firstHunk"] {
        map.insert(key.into(), Value::Null);
    }
    for (key, value) in extra {
        map.insert(key.into(), value);
    }
    map
}

/// What changed in the vanilla files between two snapshots. `mod_ships` tells whether the mod
/// still ships a file at a path the older snapshot recorded: only then did vanilla remove it.
fn compare_snapshots(older: &StoredSnapshot, newer: &StoredSnapshot, mod_ships: &dyn Fn(&str) -> bool) -> Comparison {
    let key = |file: &SnapshotFile| format!("{}\0{}", file.layer, file.path);
    let before: std::collections::HashMap<String, &SnapshotFile> = older.manifest.files.iter().map(|file| (key(file), file)).collect();
    let after: std::collections::HashMap<String, &SnapshotFile> = newer.manifest.files.iter().map(|file| (key(file), file)).collect();
    let mut result = Comparison {
        from: older.manifest.build.clone(),
        to: newer.manifest.build.clone(),
        changed: 0,
        added: 0,
        removed: 0,
        unchanged: 0,
        no_longer_overridden: 0,
        files: Vec::new(),
    };
    let mut names: Vec<&String> = before.keys().chain(after.keys()).collect::<BTreeSet<_>>().into_iter().collect();
    names.sort_by(|a, b| compare_code_units(a, b));
    let limit = 400;
    for name in names {
        match (before.get(name), after.get(name)) {
            (Some(old_file), Some(new_file)) => {
                if old_file.sha256 == new_file.sha256 {
                    result.unchanged += 1;
                    continue;
                }
                result.changed += 1;
                if result.files.len() >= limit {
                    continue;
                }
                let (old_text, new_text) = (copy_text(older, old_file), copy_text(newer, new_file));
                let mut extra: Vec<(&str, Value)> = vec![("binary", json!(!(old_file.text && new_file.text)))];
                if let (Some(old_text), Some(new_text)) = (old_text, new_text) {
                    let change = describe_text_change(&old_text, &new_text);
                    extra.extend([
                        ("oldLines", json!(change.old_lines)),
                        ("newLines", json!(change.new_lines)),
                        ("linesAdded", json!(change.lines_added)),
                        ("linesRemoved", json!(change.lines_removed)),
                        ("firstHunk", json!(change.first_hunk)),
                    ]);
                }
                result.files.push(row(new_file, "changed", extra));
            }
            (None, Some(new_file)) => {
                result.added += 1;
                if result.files.len() < limit {
                    let extra = copy_text(newer, new_file).map(|text| vec![("newLines", json!(split_lines(&text).len()))]).unwrap_or_default();
                    result.files.push(row(new_file, "added", extra));
                }
            }
            (Some(old_file), None) => {
                if mod_ships(&old_file.path) {
                    result.removed += 1;
                    if result.files.len() < limit {
                        let extra = copy_text(older, old_file).map(|text| vec![("oldLines", json!(split_lines(&text).len()))]).unwrap_or_default();
                        result.files.push(row(old_file, "removed", extra));
                    }
                } else {
                    result.no_longer_overridden += 1;
                }
            }
            (None, None) => {}
        }
    }
    let order = |file: &Map<String, Value>| match file["change"].as_str() {
        Some("changed") => 0,
        Some("removed") => 1,
        _ => 2,
    };
    result.files.sort_by(|left, right| {
        order(left)
            .cmp(&order(right))
            .then_with(|| compare_code_units(left["layer"].as_str().unwrap_or(""), right["layer"].as_str().unwrap_or("")))
            .then_with(|| compare_code_units(left["path"].as_str().unwrap_or(""), right["path"].as_str().unwrap_or("")))
    });
    result
}

fn snapshot_info(manifest: &Manifest, bytes: u64) -> Value {
    let copied = manifest.files.iter().filter(|file| file.copied).count();
    json!({ "build": manifest.build, "files": manifest.files.len(), "copiedFiles": copied, "uncopiedFiles": manifest.files.len() - copied, "bytes": bytes })
}

fn missing_snapshot(build: &str, stored: &[StoredSnapshot]) -> ToolError {
    let builds: Vec<&String> = stored.iter().map(|snapshot| &snapshot.manifest.build).collect();
    let joined = builds.iter().map(|build| build.as_str()).collect::<Vec<_>>().join(", ");
    ToolError::new(
        "COMPAT_SNAPSHOT_NOT_FOUND",
        format!("No snapshot is stored for game build {build}{}", if builds.is_empty() { String::new() } else { format!("; stored builds: {joined}") }),
    )
    .with("build", build)
    .with("stored", json!(builds))
}

fn check_patch(workspace: &ToolWorkspace, args: &Map<String, Value>) -> Result<Value, ToolError> {
    let started = Instant::now();
    if registration_kind(workspace) != "mod" {
        return Err(ToolError::new("COMPAT_NEEDS_MOD", "compat_check needs a mod workspace"));
    }
    let limit = arg_u64(args, "limit", 10) as usize;
    let cache_root = PathBuf::from(&workspace.cache_root);
    let mod_root = PathBuf::from(&workspace.mod_root);
    let mod_ships = |relative: &str| -> bool {
        let Some(safe) = safe_relative(relative) else { return false };
        let target = safe.split('/').fold(mod_root.clone(), |path, part| path.join(part));
        match canonical(&target) {
            Ok(real) => is_within(&mod_root, &real) && std::fs::metadata(&real).is_ok_and(|metadata| metadata.is_file()),
            Err(_) => false,
        }
    };
    let (from_arg, to_arg) = (arg_str(args, "from"), arg_str(args, "to"));
    let mut installed_build: Option<String> = None;
    let mut recorded: Option<Recorded> = None;
    let mut stored = list_snapshots(&cache_root)?;
    if from_arg.is_none() || to_arg.is_none() {
        let Some(game_root) = workspace.game_root.as_deref() else {
            return Err(ToolError::new("COMPAT_NO_GAME_ROOT", "The workspace has no game root to compare"));
        };
        let report = override_report(&mod_root, game_root, &workspace.dependency_roots, !workspace.dlc_layers.is_empty())?;
        let build = report["inputs"]["game_version"].as_str().unwrap_or("");
        if build.is_empty() {
            return Err(ToolError::new("COMPAT_GAME_BUILD_UNKNOWN", "The engine could not read the installed game build, so no snapshot can be named"));
        }
        installed_build = Some(build.to_owned());
        recorded = Some(record_snapshot(&cache_root, build, &overridden_vanilla_files(&report), MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES)?);
        stored = list_snapshots(&cache_root)?;
    }
    let target = to_arg.map(str::to_owned).or_else(|| installed_build.clone());
    let Some(to) = stored.iter().find(|snapshot| Some(&snapshot.manifest.build) == target.as_ref()) else {
        return Err(missing_snapshot(target.as_deref().unwrap_or(""), &stored));
    };
    let from_snapshot = match from_arg {
        None => stored.iter().find(|snapshot| snapshot.manifest.build != to.manifest.build),
        Some(from) => stored.iter().find(|snapshot| snapshot.manifest.build == from),
    };
    if let (Some(from), None) = (from_arg, from_snapshot) {
        return Err(missing_snapshot(from, &stored));
    }
    if from_snapshot.is_some_and(|from| from.manifest.build == to.manifest.build) {
        return Err(ToolError::new("COMPAT_SNAPSHOT_SAME_BUILD", "from and to name the same game build"));
    }
    let comparison = from_snapshot.map(|from| compare_snapshots(from, to, &mod_ships));
    let workspace_ref = mod_ref(workspace);
    let build = |limit: usize| -> Value {
        let listed: Vec<&Map<String, Value>> = comparison.as_ref().map(|comparison| comparison.files.iter().take(limit).collect()).unwrap_or_default();
        let total = comparison.as_ref().map_or(0, |comparison| comparison.changed + comparison.added + comparison.removed);
        let summary = match &comparison {
            None => format!(
                "Recorded the baseline for game build {}: {} vanilla files the mod overrides. Run again after the next game update to see which overrides the patch made stale.",
                to.manifest.build,
                to.manifest.files.len()
            ),
            Some(comparison) => format!(
                "Between game builds {} and {}: {} overridden files changed, {} were added and {} removed in vanilla, {} are unchanged. A changed file may mean the mod's override is stale.",
                comparison.from, comparison.to, comparison.changed, comparison.added, comparison.removed, comparison.unchanged
            ),
        };
        json!({
            "mode": "patch",
            "workspace": workspace_ref,
            "installedBuild": installed_build,
            "recorded": recorded.as_ref().map(|recorded| snapshot_info(&recorded.manifest, recorded.bytes)),
            "pruned": recorded.as_ref().map(|recorded| recorded.pruned.clone()).unwrap_or_default(),
            "stored": stored.iter().take(8).map(|snapshot| snapshot_info(&snapshot.manifest, snapshot.bytes)).collect::<Vec<_>>(),
            "comparison": comparison.as_ref().map(|comparison| json!({
                "from": comparison.from,
                "to": comparison.to,
                "changed": comparison.changed,
                "added": comparison.added,
                "removed": comparison.removed,
                "unchanged": comparison.unchanged,
                "noLongerOverridden": comparison.no_longer_overridden,
                "omitted": total.saturating_sub(listed.len()),
                "files": listed,
            })),
            "summary": summary,
            "durationMs": started.elapsed().as_millis() as u64,
        })
    };
    Ok(fit_to_budget(build, limit, COMPAT_DATA_BUDGET_BYTES))
}

fn to_value<T: Serialize>(data: T) -> Result<Value, ToolError> {
    serde_json::to_value(data).map_err(|error| ToolError::new("INTERNAL_ERROR", error.to_string()))
}

pub fn compat_check(request: &ToolRequest) -> ToolOutcome {
    let workspace = workspace_of(request)?;
    let args = arguments(request)?;
    let (code, data) = match arg_str(args, "mode") {
        Some("patch") => ("COMPAT_PATCH_CHECKED", check_patch(workspace, args)?),
        Some("playset") => ("COMPAT_PLAYSET_CHECKED", to_value(check_playset(workspace, args)?)?),
        _ => ("COMPAT_MOD_CHECKED", to_value(check_mod(workspace, args)?)?),
    };
    let passed = matches!(data["verdict"].as_str(), Some("no_conflicts" | "no_missing_references"));
    let summary = data["summary"].as_str().unwrap_or("").to_owned();
    let mut result = envelope(&workspace.id, data);
    result.insert("code".into(), json!(code));
    if code != "COMPAT_PATCH_CHECKED" {
        set_check(&mut result, "mod-compatibility", passed, &summary);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hoi4-compat-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        canonical(&root).unwrap()
    }

    fn write(root: &Path, relative: &str, text: &str) {
        let file = relative.split('/').fold(root.to_path_buf(), |path, segment| path.join(segment));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn input(root: &Path, id: &str) -> Value {
        json!({ "id": id, "name": id, "modRoot": root.join(id), "dependencyRoots": [] })
    }

    /// The tool's answer for `id` as the checked mod, with the game in `game/` when there is one.
    fn call(root: &Path, id: &str, arguments: Value) -> Result<Map<String, Value>, ToolError> {
        let mut workspace = json!({
            "id": id, "name": id, "modRoot": root.join(id), "artifactRoot": root.join("artifacts"), "cacheRoot": root.join("cache"),
            "writeEnabled": false, "workspaceIdentity": "i", "ownerIdentity": "o", "registration": { "kind": "mod" }
        });
        if root.join("game").is_dir() {
            workspace["gameRoot"] = json!(root.join("game"));
        }
        compat_check(&serde_json::from_value(json!({ "arguments": arguments, "workspace": workspace })).unwrap())
    }

    /// A parent that replaces the scripted effects and a subject that calls the game's one.
    fn pair(name: &str) -> PathBuf {
        let root = folder(name);
        write(&root, "game/common/scripted_effects/g.txt", "vanilla_effect = { add_stability = 0.1 }\n");
        write(&root, "parent/descriptor.mod", "name=\"parent\"\nreplace_path=\"common/scripted_effects\"\n");
        write(&root, "parent/common/scripted_effects/p.txt", "parent_effect = { add_stability = 0.1 }\n");
        write(&root, "subject/descriptor.mod", "name=\"subject\"\n");
        write(&root, "subject/events/s.txt", "add_namespace = s\ncountry_event = {\n id = s.1\n immediate = { vanilla_effect = yes }\n}\n");
        root
    }

    fn missing_names(kinds: &Value) -> Vec<String> {
        let kinds = kinds.as_array().unwrap();
        kinds.iter().flat_map(|k| k["items"].as_array().unwrap()).map(|i| i["name"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn a_playset_lists_the_scripted_call_a_parent_removes() {
        let root = pair("playset");
        let result = call(&root, "subject", json!({ "mode": "playset", "playsetWorkspaces": [input(&root, "parent")] })).unwrap();
        assert_eq!(result["code"], "COMPAT_PLAYSET_CHECKED");
        assert_eq!(result["validation"]["passed"], false);
        let data = &result["data"];
        assert_eq!(data["verdict"], "missing_references");
        assert_eq!(missing_names(&data["missingReferences"]), ["vanilla_effect"]);
        assert_eq!(data["loadOrder"][1]["id"], "subject");
        assert_eq!(data["replacePaths"]["items"][0]["filesUnloaded"], 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mod_mode_never_answers_no_conflicts_when_the_other_removes_a_call() {
        let root = pair("mods");
        let result = call(&root, "subject", json!({ "mode": "mod", "otherWorkspace": input(&root, "parent") })).unwrap();
        assert_eq!(result["data"]["verdict"], "conflicts");
        for order in result["data"]["loadOrders"].as_array().unwrap() {
            assert_eq!(order["errors"], 1, "{order}");
            assert_eq!(missing_names(&order["missingReferences"]), ["vanilla_effect"]);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_what_involves_both_mods_and_counts_it() {
        let root = folder("both");
        write(&root, "alpha/descriptor.mod", "name=\"alpha\"\n");
        write(&root, "beta/descriptor.mod", "name=\"beta\"\nreplace_path=\"common/ideas\"\n");
        write(&root, "alpha/common/ideas/a.txt", "ideas = { country = { alpha_idea = { } } }\n");
        write(&root, "alpha/events/a.txt", "add_namespace = shared\ncountry_event = { id = shared.1 }\n");
        write(&root, "beta/events/b.txt", "add_namespace = shared\ncountry_event = { id = shared.1 }\n");
        let result = call(&root, "alpha", json!({ "mode": "mod", "otherWorkspace": input(&root, "beta") })).unwrap();
        let data = &result["data"];
        // The second order has beta, the other mod, last.
        let beta_last = &data["loadOrders"][1];
        assert_eq!(beta_last["duplicateDefinitions"]["items"][0]["subject"], "shared.1");
        assert_eq!(beta_last["replacePathDrops"]["items"], json!([{ "folder": "common/ideas", "fileCount": 1, "files": ["a.txt"] }]));
        assert_eq!((beta_last["errors"].as_u64(), beta_last["warnings"].as_u64()), (Some(1), Some(1)));
        assert_eq!(data["lessLoss"]["loadsLast"]["id"], "alpha");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mods_that_share_nothing_are_not_called_compatible() {
        let root = folder("apart");
        write(&root, "alpha/events/a.txt", "add_namespace = a\ncountry_event = { id = a.1 }\n");
        write(&root, "beta/events/b.txt", "add_namespace = b\ncountry_event = { id = b.1 }\n");
        let result = call(&root, "alpha", json!({ "mode": "mod", "otherWorkspace": input(&root, "beta") })).unwrap();
        assert_eq!(result["data"]["verdict"], "no_conflicts");
        assert_eq!(result["data"]["lessLoss"], Value::Null);
        assert!(result["data"]["summary"].as_str().unwrap().contains("does not show"));
        let myself = call(&root, "alpha", json!({ "mode": "mod", "otherWorkspace": input(&root, "alpha") })).unwrap_err();
        assert_eq!(myself.code, "COMPAT_OTHER_IS_SELF");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patch_mode_records_a_baseline_and_reports_what_the_patch_changed() {
        let root = folder("patch");
        write(&root, "game/launcher-settings.json", "{\"rawVersion\":\"1.0\"}");
        write(&root, "game/events/e.txt", "one\ntwo\n");
        write(&root, "mine/events/e.txt", "mine\n");
        let patch = |arguments: Value| call(&root, "mine", arguments);
        let first = patch(json!({ "mode": "patch" })).unwrap();
        assert_eq!(first["code"], "COMPAT_PATCH_CHECKED");
        assert_eq!(first["data"]["recorded"]["files"], 1);
        assert_eq!(first["data"]["comparison"], Value::Null);
        write(&root, "game/launcher-settings.json", "{\"rawVersion\":\"1.1\"}");
        write(&root, "game/events/e.txt", "one\nTWO\nthree\n");
        let second = patch(json!({ "mode": "patch" })).unwrap();
        let comparison = &second["data"]["comparison"];
        assert_eq!((&comparison["from"], &comparison["to"], &comparison["changed"]), (&json!("1.0"), &json!("1.1"), &json!(1)));
        assert_eq!((&comparison["files"][0]["linesAdded"], &comparison["files"][0]["linesRemoved"]), (&json!(2), &json!(1)));
        // Two stored builds are compared without reading the game.
        let stored = patch(json!({ "mode": "patch", "from": "1.0", "to": "1.1" })).unwrap();
        assert_eq!(stored["data"]["installedBuild"], Value::Null);
        assert_eq!(patch(json!({ "mode": "patch", "from": "0.9", "to": "1.1" })).unwrap_err().code, "COMPAT_SNAPSHOT_NOT_FOUND");
        assert_eq!(patch(json!({ "mode": "patch", "from": "1.1", "to": "1.1" })).unwrap_err().code, "COMPAT_SNAPSHOT_SAME_BUILD");
        fs::remove_file(root.join("game").join("launcher-settings.json")).unwrap();
        assert_eq!(patch(json!({ "mode": "patch" })).unwrap_err().code, "COMPAT_GAME_BUILD_UNKNOWN");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lists_the_vanilla_files_a_mod_overrides_and_replaces() {
        let root = folder("vanilla");
        for file in ["game/common/ideas/a.txt", "game/common/ideas/b.txt", "game/events/e.txt", "dlc/common/ideas/d.txt"] {
            write(&root, file, "x\n");
        }
        let report = json!({
            "inputs": { "layers": [
                { "kind": "game", "name": "game", "path": root.join("game"), "replace_paths": [] },
                { "kind": "dlc", "name": "dlc1", "path": root.join("dlc"), "replace_paths": [] },
                { "kind": "mod", "name": "Mine", "path": root, "replace_paths": ["common/ideas"] }
            ] },
            "overrides": [
                { "path": "events/e.txt", "winner": "Mine", "replaced": ["game:events/e.txt"] },
                { "path": "events/o.txt", "winner": "Mine", "replaced": ["Other:events/o.txt", "game:../../escape.txt"] }
            ]
        });
        let files: Vec<String> = overridden_vanilla_files(&report).iter().map(|file| format!("{}:{}", file.layer, file.path)).collect();
        assert_eq!(files, ["dlc1:common/ideas/d.txt", "game:common/ideas/a.txt", "game:common/ideas/b.txt", "game:events/e.txt"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copies_stop_at_the_limits_but_every_hash_is_kept() {
        let root = folder("limits");
        write(&root, "game/big.txt", &"e".repeat(100));
        write(&root, "game/a.txt", "idea = { a = 1 }\n");
        write(&root, "game/b.txt", "b\n");
        let files: Vec<VanillaFile> = ["big.txt", "a.txt", "b.txt"]
            .iter()
            .map(|name| VanillaFile { layer: "game".into(), path: (*name).to_owned(), absolute: root.join("game").join(name) })
            .collect();
        let recorded = record_snapshot(&root.join("cache"), "1.0", &files, 50, 8).unwrap();
        let copied: Vec<bool> = recorded.manifest.files.iter().map(|file| file.copied).collect();
        assert_eq!(copied, [false, false, true]);
        assert!(recorded.manifest.files.iter().all(|file| is_hex(&file.sha256, 64)));
        assert!(recorded.bytes <= 8);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_fourth_snapshot_prunes_the_oldest_and_a_damaged_one_is_ignored() {
        let root = folder("prune");
        write(&root, "game/a.txt", "a\n");
        let files = [VanillaFile { layer: "game".into(), path: "a.txt".into(), absolute: root.join("game").join("a.txt") }];
        let cache = root.join("cache");
        let record = |build: &str| record_snapshot(&cache, build, &files, MAX_COPIED_FILE_BYTES, MAX_SNAPSHOT_BYTES).unwrap();
        for build in ["1.0", "1.1", "1.2"] {
            record(build);
        }
        assert_eq!(record("1.3").pruned, ["1.0"]);
        record("1.3");
        let builds = || list_snapshots(&cache).unwrap().iter().map(|snapshot| snapshot.manifest.build.clone()).collect::<Vec<_>>();
        assert_eq!(builds(), ["1.3", "1.2", "1.1"]);
        let newest = list_snapshots(&cache).unwrap().remove(0);
        fs::write(newest.directory.join("manifest.json"), "{\"schema\":\"other\"}").unwrap();
        assert_eq!(builds(), ["1.2", "1.1"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_diff_describes_the_first_hunk() {
        let change = describe_text_change("a\nb\nc\nd\n", "a\nb\nX\nc\nd\n");
        assert_eq!((change.lines_added, change.lines_removed, change.old_lines, change.new_lines), (1, 0, 4, 5));
        assert_eq!(change.first_hunk.as_deref(), Some("@@ -1,4 +1,5 @@\n a\n b\n+X\n c\n d"));
        assert!(describe_text_change("a\nb\n", "\u{FEFF}a\r\nb\r\n").first_hunk.is_none());
        let big = describe_text_change(&"x\n".repeat(3000), &"y\n".repeat(3000));
        assert_eq!(big.lines_added, 3000);
        assert!(utf16_len(big.first_hunk.as_deref().unwrap()) <= HUNK_MAX_CHARS);
    }

    #[test]
    fn lists_only_plain_files_directly_in_safe_folders() {
        let root = folder("folders");
        for file in ["common/ideas/a.txt", "common/ideas/b.txt", "common/ideas/sub/c.txt"] {
            write(&root, file, "x");
        }
        let folders = ["common/ideas", "common/missing", "../outside", "common\\ideas", "C:/x"].map(String::from);
        assert_eq!(shipped_in_folders(&root, &folders), vec![("common/ideas".to_string(), vec!["a.txt".to_string(), "b.txt".to_string()])]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fits_a_result_to_the_budget_by_listing_less() {
        let fitted = fit_to_budget(|limit| (1000, vec!["x".repeat(500); limit]), 50, 10_000);
        assert_eq!(fitted.0, 1000);
        assert!(!fitted.1.is_empty() && fitted.1.len() < 50);
        assert_eq!(bounded(&[1, 2, 3], 2).omitted, 1);
        assert_eq!(clip(" a \n b ", 10), "a b");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
    }
}
