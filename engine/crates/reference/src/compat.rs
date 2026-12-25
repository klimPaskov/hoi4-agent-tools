//! `hoi4.compat_check` modes `mod` and `playset`.
//!
//! `compat.mods` reads one mod against another in both load orders and keeps what involves both;
//! findings about one mod and the game are not compatibility problems. `compat.playset` reads an
//! ordered list of mods as the game loads them. Both list the references the loaded files still
//! make to definitions that another mod's `replace_path` or same-path file took away.
//!
//! Adapted from `src/hoi4_agent_tools/reference/compat.ts` (commit `1751fb71`). The removed
//! references and the playset mode are new.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_engine::context::{self, Ctx, Walker, is_dynamic};
use hoi4_engine::findings::{Finding, Severity};
use hoi4_engine::index::Kind;
use hoi4_engine::workspace::{Hidden, LayerKind};
use hoi4_engine::{Analysis, Vocabulary, Workspace, WorkspaceOptions, defs};
use hoi4_syntax::{Document, Grammar, LocFile, grammar_for};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// The data of a result stays well under the 32 KiB tool result limit, which also holds the envelope.
const DATA_BUDGET_BYTES: usize = 24_000;
const MESSAGE_LIMIT: usize = 400;
const SUMMARY_LIMIT: usize = 600;
const REPLACE_FILES_SHOWN: usize = 5;
const DROPPED_CODES: [&str; 4] = ["OVERRIDE_DROPS_DEFINITION", "OVERRIDE_DROPS_ON_ACTION_HOOK", "OVERRIDE_BREAKS_REFERENCE", "OVERRIDE_CASE_ONLY_SHADOW"];

pub fn register(registry: &mut Registry) {
    registry.add_fn("compat.mods", |context, request, _| answer(serde_json::from_value(request.clone()), |r| mods(context, r)));
    registry.add_fn("compat.playset", |context, request, _| answer(serde_json::from_value(request.clone()), |r| playset(context, r)));
}

/// A refusal of the request: a stable code and a message.
#[derive(Debug)]
struct Refusal(&'static str, String);

fn answer<R, T: Serialize>(request: Result<R, serde_json::Error>, run: impl FnOnce(R) -> Result<T, Refusal>) -> OpResponse {
    let request = match request {
        Ok(request) => request,
        Err(error) => return OpResponse::error("invalid_request", format!("invalid compat request: {error}")),
    };
    match run(request) {
        Ok(data) => match serde_json::to_value(data) {
            Ok(value) => OpResponse::ok(value),
            Err(error) => OpResponse::error("internal", error.to_string()),
        },
        Err(Refusal(code, message)) => OpResponse::error(code, message),
    }
}

#[derive(Debug, Clone, Deserialize)]
struct ModInput {
    id: String,
    name: String,
    root: PathBuf,
    /// The mods this one is configured to load after.
    #[serde(default)]
    dependencies: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModsRequest {
    workspace: ModInput,
    other: ModInput,
    game: Option<PathBuf>,
    #[serde(default)]
    include_dlc: bool,
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaysetRequest {
    workspace: ModInput,
    /// In load order. The workspace mod loads last when it is not listed.
    playset: Vec<ModInput>,
    game: Option<PathBuf>,
    #[serde(default)]
    include_dlc: bool,
    limit: usize,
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

/// Collapses white space and cuts to `limit` UTF-16 units, the length the tool schema counts.
fn clip(text: &str, limit: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.encode_utf16().count() <= limit {
        return single;
    }
    let mut length = 0;
    let mut cut: String = single
        .chars()
        .take_while(|c| {
            length += c.len_utf16();
            length < limit
        })
        .collect();
    cut.push('…');
    cut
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

fn check_root(path: &Path) -> Result<(), Refusal> {
    if path.is_absolute() && path.is_dir() { Ok(()) } else { Err(Refusal("invalid_request", format!("{} is not an existing absolute folder", path.display()))) }
}

/// The game, the mods loaded first and the last mod, read for definitions, duplicates and overrides.
fn read(game: Option<&Path>, include_dlc: bool, dependencies: Vec<PathBuf>, target: &Path) -> Result<Analysis, Refusal> {
    for root in dependencies.iter().map(PathBuf::as_path).chain([target]) {
        check_root(root)?;
    }
    let game = game.filter(|path| path.is_dir()).map(Path::to_path_buf);
    let vocabulary = game.as_deref().map(Vocabulary::from_game).unwrap_or_default();
    let options = WorkspaceOptions { game, include_dlc, dependencies, target: Some(target.to_path_buf()) };
    Ok(Analysis::audit(Workspace::load(&options), vocabulary))
}

fn cancelled(context: &OpContext) -> Result<(), Refusal> {
    if context.is_cancelled() { Err(Refusal("REQUEST_CANCELLED", "The compatibility check was cancelled".into())) } else { Ok(()) }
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

/// Files a mod ships directly in the folders another mod replaces. The folders come from a
/// descriptor, so each is checked to stay inside the mod root, and only plain files count.
fn shipped_in_folders(root: &Path, folders: &[String]) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    let Ok(root) = fs::canonicalize(root) else { return found };
    for raw in folders {
        let folder = raw.replace('\\', "/");
        let folder = folder.trim_matches('/');
        if folder.is_empty() || folder.contains(['\0', ':']) || folder.split('/').any(|s| matches!(s, "" | "." | "..")) {
            continue;
        }
        if !seen.insert(folder.to_lowercase()) {
            continue;
        }
        let Ok(directory) = fs::canonicalize(folder.split('/').fold(root.clone(), |path, segment| path.join(segment))) else { continue };
        if !directory.starts_with(&root) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&directory) else { continue };
        let mut files: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        if !files.is_empty() {
            found.push((folder.to_string(), files));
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
fn load_order(analysis: &Analysis, first: &ModInput, second: &ModInput) -> Result<Order, Refusal> {
    let layers = &analysis.workspace.layers;
    let [.., loaded_first, loaded_second] = layers.as_slice() else {
        return Err(Refusal("COMPAT_ENGINE_LAYERS", "The two mods are not the last two layers".into()));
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
    same_file.sort_by(|a, b| a.path.cmp(&b.path));
    let duplicates = pick_findings(&analysis.findings, |f| f.code == "LINT_DUPLICATE_ACROSS_LAYERS" && f.message.contains(&dependency_marker));
    let dropped =
        pick_findings(&analysis.findings, |f| DROPPED_CODES.contains(&f.code.as_str()) && f.severity != Severity::Info && f.message.contains(&first_marker));
    let replace_drops: Vec<ReplaceDrop> = {
        let mut drops: Vec<ReplaceDrop> = shipped_in_folders(&first.root, &loaded_second.replace_paths)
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
    duration_ms: u128,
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
    for root in &checked.dependencies {
        if *root != before.root && *root != checked.root && !roots.contains(root) {
            roots.push(root.clone());
        }
    }
    roots.push(before.root.clone());
    roots
}

fn mods(context: &OpContext, request: ModsRequest) -> Result<ModData, Refusal> {
    let started = Instant::now();
    let ModsRequest { workspace, other, game, include_dlc, limit } = request;
    // One load order at a time: each holds every file of the game and both mods.
    let order = |checked: &ModInput, before: &ModInput| -> Result<Order, Refusal> {
        cancelled(context)?;
        let analysis = read(game.as_deref(), include_dlc, dependencies_for(checked, before), &checked.root)?;
        load_order(&analysis, before, checked)
    };
    let other_first = order(&workspace, &other)?;
    let workspace_first = order(&other, &workspace)?;
    let (verdict, less_loss, summary) = compare(&other_first, &workspace_first);
    let build = |limit: usize| ModData {
        mode: "mod",
        workspace: (&workspace).into(),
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
        duration_ms: started.elapsed().as_millis(),
    };
    Ok(fit_to_budget(build, limit, DATA_BUDGET_BYTES))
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
    duration_ms: u128,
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

fn playset(context: &OpContext, request: PlaysetRequest) -> Result<PlaysetData, Refusal> {
    let started = Instant::now();
    let PlaysetRequest { workspace, mut playset, game, include_dlc, limit } = request;
    if !playset.iter().any(|entry| entry.root == workspace.root) {
        playset.push(workspace.clone());
    }
    let mut roots: Vec<PathBuf> = workspace.dependencies.iter().filter(|root| playset.iter().all(|entry| entry.root != **root)).cloned().collect();
    roots.extend(playset.iter().map(|entry| entry.root.clone()));
    let Some(last) = roots.pop() else { return Err(Refusal("invalid_request", "the playset is empty".into())) };
    cancelled(context)?;
    let analysis = read(game.as_deref(), include_dlc, roots, &last)?;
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
        workspace: (&workspace).into(),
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
        duration_ms: started.elapsed().as_millis(),
    };
    Ok(fit_to_budget(build, limit, DATA_BUDGET_BYTES))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn folder(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hoi4-compat-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(root: &Path, relative: &str, text: &str) {
        let file = relative.split('/').fold(root.to_path_buf(), |path, segment| path.join(segment));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn input(root: &Path, id: &str) -> Value {
        json!({ "id": id, "name": id, "root": root.join(id) })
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

    fn call(op: &str, body: &Value) -> Value {
        let mut registry = Registry::new();
        register(&mut registry);
        registry.dispatch(op, &OpContext::default(), body, &[]).unwrap().result.unwrap()
    }

    fn missing_names(kinds: &Value) -> Vec<String> {
        let kinds = kinds.as_array().unwrap();
        kinds.iter().flat_map(|k| k["items"].as_array().unwrap()).map(|i| i["name"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn a_playset_lists_the_scripted_call_a_parent_removes() {
        let root = pair("playset");
        let data = call(
            "compat.playset",
            &json!({
                "workspace": input(&root, "subject"),
                "playset": [input(&root, "parent")],
                "game": root.join("game"),
                "limit": 10,
            }),
        );
        assert_eq!(data["verdict"], "missing_references");
        assert_eq!(missing_names(&data["missingReferences"]), ["vanilla_effect"]);
        assert_eq!(data["loadOrder"][1]["id"], "subject");
        assert_eq!(data["replacePaths"]["items"][0]["filesUnloaded"], 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mod_mode_never_answers_no_conflicts_when_the_other_removes_a_call() {
        let root = pair("mods");
        let data = call(
            "compat.mods",
            &json!({
                "workspace": input(&root, "subject"),
                "other": input(&root, "parent"),
                "game": root.join("game"),
                "limit": 10,
            }),
        );
        assert_eq!(data["verdict"], "conflicts");
        for order in data["loadOrders"].as_array().unwrap() {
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
        let data = call("compat.mods", &json!({ "workspace": input(&root, "alpha"), "other": input(&root, "beta"), "limit": 10 }));
        // Alpha loads last first, then beta.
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
        let data = call("compat.mods", &json!({ "workspace": input(&root, "alpha"), "other": input(&root, "beta"), "limit": 10 }));
        assert_eq!(data["verdict"], "no_conflicts");
        assert_eq!(data["lessLoss"], Value::Null);
        assert!(data["summary"].as_str().unwrap().contains("does not show"));
        fs::remove_dir_all(root).unwrap();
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
        assert_eq!(clip("abcdef", 4).chars().count(), 4);
    }
}
