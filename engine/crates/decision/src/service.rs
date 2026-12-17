//! The read side of the decision service: inventory, inspection and comparison.
//!
//! Ported from `src/hoi4_agent_tools/decision/service.ts` (`scopedInventory`, the request checks of
//! `DecisionAnalyzer.inspect`, the scenario mapping, the `analysis` value of each mode and the
//! counts, samples and outcomes the result is built from), commit `a21e67d8`. What stays in
//! TypeScript: workspace resolution and scanning, the proposed source overlay, the AI weight
//! analysis (`ai.ts`), the report artifact, the result envelope and the diagnostics.
//!
//! The TypeScript passed a `ScanSnapshot` with a symbol index and built an overlay snapshot for a
//! proposal. The engine receives the baseline files, the proposed files (the overlay's snapshot
//! files) and the `revision`, `complete` and `skippedSourceCount` of each, because the scan
//! decides them. Slicing text to a number of UTF-16 units never cuts a surrogate pair in two (a
//! JavaScript slice could), so a name that ends in an astral character is cut one character
//! short.

use hoi4_conditions::corpus::{Corpus, Provider, TextStore};
use hoi4_conditions::shared::Shared;
use hoi4_conditions::model::{Map, Scenario, ScopeBinding};
use hoi4_core::files::{RootKind, ScannedFile};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value, json, to_value};

use crate::comparison::{ScenarioInspection, compare_decision_scenarios, inspect_decision_scenario};
use crate::inventory::{
    CategorySource, DecisionKind, DecisionSource, Field, Inventory, OverrideRecord, SnapshotFacts, TargetCatalog, UnresolvedDefinition, decision_target_catalog,
};
use crate::refusal::Refusal;
use crate::snapshot::Snapshot;
use crate::suggestions::nearest_names;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Inventory,
    Inspect,
    Compare,
}

/// One revision-pinned scan: its files and what the scan decided about them.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInput {
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub revision: String,
    /// `ScanSnapshot.complete`.
    pub complete: bool,
    #[serde(default)]
    pub skipped_source_count: u64,
    pub files: Vec<ScannedFile>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectRequest {
    pub mode: Mode,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub scenarios: Vec<Scenario>,
    pub baseline: SnapshotInput,
    /// The overlay snapshot of `proposedSources`.
    #[serde(default)]
    pub proposed: Option<SnapshotInput>,
    #[serde(default)]
    pub expected_revision: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UnresolvedSample {
    pub id: String,
    pub path: String,
    pub reason: String,
}

/// What the TypeScript result is built from.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectOutput {
    /// The report's `analysis` value.
    pub analysis: Value,
    /// `sourceComplete`: the source evidence alone, before the AI analysis is considered.
    pub source_complete: bool,
    /// `inventory.decisions.length`, `categories.length` and `overrides.length` (of the scoped
    /// inventory in a scoped inventory request).
    pub decisions: usize,
    pub categories: usize,
    pub overrides: usize,
    /// First 64 decision ids of a scoped inventory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_ids_truncated: Option<bool>,
    pub unresolved_definitions: usize,
    /// First eight unresolved definitions, absent when there are none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_sample: Option<Vec<UnresolvedSample>>,
    /// The gate outcome of the first 16 scenarios of an inspection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcomes: Option<Vec<Value>>,
    /// The display paths of the decision's own files for an inspection or comparison. Absent for
    /// an inventory, which lists every scanned file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_scanned: Option<Vec<String>>,
    /// What the AI weight analysis (`ai.ts`) needs to know of the decision in each snapshot: its
    /// kind, display path and whether it has an `ai_will_do`. Absent for an inventory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_subjects: Option<Value>,
}

/// The kind, path and `ai_will_do` presence of decision `id` in a snapshot.
fn ai_subject(snapshot: &Snapshot<'_>, id: &str) -> Value {
    match snapshot.inventory.decisions.iter().find(|source| source.id == id) {
        Some(source) => json!({ "kind": source.kind, "path": source.path, "hasAiWillDo": !source.fields.get(Field::AiWillDo).is_empty() }),
        None => Value::Null,
    }
}

/// `slice(0, units)` on UTF-16 code units, kept on a character boundary.
fn slice_units(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (offset, character) in text.char_indices() {
        count += character.len_utf16();
        if count > units {
            return &text[..offset];
        }
    }
    text
}

/// The `scenarios` mapping: the shared condition fields, without the probability-only fields
/// (`label`, `prevalence`, `controls`, `globalFlags`, scope pools, uncertainty, correlations and
/// the schedule), which `inspect` never reads.
pub fn condition_scenario(scenario: &Scenario) -> Scenario {
    Scenario {
        id: scenario.id.clone(),
        label: None,
        prevalence: None,
        actor: scenario.actor.clone(),
        date: scenario.date.clone(),
        controls: None,
        state: scenario.state.clone(),
        flags: scenario.flags.clone(),
        global_flags: None,
        event_targets: scenario.event_targets.clone(),
        scopes: scenario.scopes.as_ref().map(|scopes| {
            scopes
                .iter()
                .map(|(key, binding)| {
                    (
                        key.clone(),
                        ScopeBinding {
                            id: binding.id.clone(),
                            scope_type: binding.scope_type,
                            actor: binding.actor.clone(),
                            state: binding.state.clone(),
                            flags: binding.flags.clone(),
                            event_targets: binding.event_targets.clone(),
                            weight: binding.weight.clone(),
                        },
                    )
                })
                .collect::<Map<ScopeBinding>>()
        }),
        scope_pools: None,
        candidate_overrides: scenario.candidate_overrides.clone(),
        uncertain_inputs: None,
        correlations: None,
        schedule: None,
        closed_flags: scenario.closed_flags,
    }
}

/// An inventory narrowed to one category (its decisions) or one decision (#59), as references into
/// the full inventory.
struct View<'i, 'a> {
    decisions: Vec<&'i DecisionSource<'a>>,
    categories: Vec<&'i CategorySource<'a>>,
    overrides: Vec<&'i OverrideRecord>,
    unresolved_definitions: Vec<&'i UnresolvedDefinition>,
    /// `complete` of the full inventory.
    complete: bool,
}

impl<'i, 'a> View<'i, 'a> {
    fn full(inventory: &'i Inventory<'a>) -> Self {
        View {
            decisions: inventory.decisions.iter().collect(),
            categories: inventory.categories.iter().collect(),
            overrides: inventory.overrides.iter().collect(),
            unresolved_definitions: inventory.unresolved_definitions.iter().collect(),
            complete: inventory.complete,
        }
    }
}

fn not_found(message: String, id: &str, suggestions: Vec<String>, complete: bool) -> Refusal {
    let mut details = JsonMap::new();
    details.insert("id".into(), json!(slice_units(id, 256)));
    details.insert("suggestions".into(), json!(suggestions));
    details.insert("scanComplete".into(), json!(complete));
    Refusal::new("DECISION_NOT_FOUND", message).with_details(details)
}

fn not_found_message(subject: &str, id: &str, scan_complete: bool, suggestions: &[String]) -> String {
    format!(
        "No {subject} {} is defined{}{}",
        slice_units(id, 256),
        if scan_complete { "" } else { " in the scanned files (the scan is incomplete)" },
        if suggestions.is_empty() { String::new() } else { format!("; did you mean {}?", suggestions.join(", ")) }
    )
}

/// Distinct names in first-seen order, as the TypeScript `Set` iterates them.
fn distinct<'n>(names: impl IntoIterator<Item = &'n str>) -> Vec<&'n str> {
    let mut seen = std::collections::HashSet::new();
    names.into_iter().filter(|name| seen.insert(*name)).collect()
}

/// `scopedInventory`. Any id that is neither a category nor a decision is not-found with close
/// names, never a whole-workspace inventory.
fn scoped_inventory<'i, 'a>(inventory: &'i Inventory<'a>, id: &str, complete: bool) -> Result<View<'i, 'a>, Refusal> {
    let is_category = inventory.categories.iter().any(|category| category.id == id);
    let decisions: Vec<&DecisionSource<'a>> =
        inventory.decisions.iter().filter(|source| if is_category { source.category == id } else { source.id == id }).collect();
    if !is_category && decisions.is_empty() {
        let names =
            distinct(inventory.categories.iter().map(|category| category.id.as_str()).chain(inventory.decisions.iter().map(|source| source.id.as_str())));
        let suggestions = nearest_names(id, names, None, None);
        return Err(not_found(not_found_message("decision or decision category", id, complete, &suggestions), id, suggestions, complete));
    }
    let mut ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
    ids.insert(id);
    for source in &decisions {
        ids.insert(source.category.as_str());
        ids.insert(source.id.as_str());
    }
    Ok(View {
        categories: inventory.categories.iter().filter(|category| ids.contains(category.id.as_str())).collect(),
        overrides: inventory.overrides.iter().filter(|record| ids.contains(record.id.as_str())).collect(),
        unresolved_definitions: inventory.unresolved_definitions.iter().filter(|entry| ids.contains(entry.id.as_str())).collect(),
        decisions,
        complete: inventory.complete,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DecisionEntry<'v> {
    id: &'v str,
    category: &'v str,
    kind: DecisionKind,
    path: &'v str,
    root_kind: RootKind,
    load_order: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<&'v Value>,
    targeting: TargetCatalog,
    fields: JsonMap<String, Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CategoryEntry<'v> {
    id: &'v str,
    path: &'v str,
    root_kind: RootKind,
    load_order: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<&'v Value>,
}

fn inventory_analysis(view: &View<'_, '_>) -> Value {
    let decisions: Vec<DecisionEntry<'_>> = view
        .decisions
        .iter()
        .map(|source| DecisionEntry {
            id: &source.id,
            category: &source.category,
            kind: source.kind,
            path: &source.path,
            root_kind: source.root_kind,
            load_order: source.load_order,
            location: source.location.as_ref(),
            targeting: decision_target_catalog(source),
            fields: source.fields.counts().into_iter().map(|(name, count)| (name.to_string(), json!(count))).collect(),
        })
        .collect();
    let categories: Vec<CategoryEntry<'_>> = view
        .categories
        .iter()
        .map(|category| CategoryEntry {
            id: &category.id,
            path: &category.path,
            root_kind: category.root_kind,
            load_order: category.load_order,
            location: category.location.as_ref(),
        })
        .collect();
    json!({
        "decisions": to_value(decisions).unwrap_or(Value::Null),
        "categories": to_value(categories).unwrap_or(Value::Null),
        "overrides": to_value(&view.overrides).unwrap_or(Value::Null),
        "unresolvedDefinitions": to_value(&view.unresolved_definitions).unwrap_or(Value::Null),
    })
}

fn inspection_complete(inspection: &Option<ScenarioInspection>) -> bool {
    inspection
        .as_ref()
        .is_some_and(|inspection| inspection.gates.complete && inspection.cost.unresolved.is_empty() && inspection.lifecycle.unresolved.is_empty())
}

fn outcome(scenario_id: &str, inspection: &Option<ScenarioInspection>) -> Value {
    let Some(inspection) = inspection else {
        return json!({ "scenarioId": scenario_id, "found": false });
    };
    let gates = &inspection.gates;
    let mut object = JsonMap::new();
    object.insert("scenarioId".into(), json!(scenario_id));
    object.insert("found".into(), json!(true));
    object.insert("eligible".into(), json!(gates.eligible));
    object.insert("visible".into(), json!(gates.visible));
    object.insert("available".into(), json!(gates.available));
    if !gates.unresolved.is_empty() {
        let findings: Vec<Value> =
            gates.unresolved.iter().take(5).map(|finding| json!({ "code": finding.code, "message": slice_units(&finding.message, 300) })).collect();
        object.insert("unresolved".into(), Value::Array(findings));
    }
    Value::Object(object)
}

fn require_valid(request: &InspectRequest) -> Result<(), Refusal> {
    let before = &request.baseline;
    if let Some(expected) = &request.expected_revision
        && before.revision != *expected
    {
        let mut details = JsonMap::new();
        details.insert("expectedRevision".into(), json!(expected));
        details.insert("observedRevision".into(), json!(before.revision));
        return Err(Refusal::new("DECISION_SOURCE_STALE", "Decision source revision changed since selection").with_details(details));
    }
    if request.mode != Mode::Inventory && request.id.is_none() {
        return Err(Refusal::new("DECISION_ID_REQUIRED", "Decision analysis requires an identifier"));
    }
    if request.mode != Mode::Inventory && request.scenarios.is_empty() {
        return Err(Refusal::new("DECISION_SCENARIOS_REQUIRED", "Decision analysis requires scenarios"));
    }
    if request.mode == Mode::Compare && request.proposed.is_none() {
        return Err(Refusal::new("DECISION_PROPOSAL_REQUIRED", "Decision comparison requires proposed sources"));
    }
    if request.mode != Mode::Compare && request.proposed.is_some() {
        return Err(Refusal::new("DECISION_PROPOSAL_MODE", "Proposed sources require compare mode"));
    }
    Ok(())
}

fn facts(input: &SnapshotInput) -> SnapshotFacts<'_> {
    SnapshotFacts { revision: &input.revision, complete: input.complete, skipped_source_count: input.skipped_source_count }
}

/// The decision paths and their categories' paths: `filesScanned` of an inspection.
fn decision_files(inventory: &Inventory<'_>, id: &str) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    let mut push = |path: &str| {
        if !paths.iter().any(|known| known == path) {
            paths.push(path.to_string());
        }
    };
    for source in inventory.decisions.iter().filter(|source| source.id == id) {
        push(&source.path);
        for category in inventory.categories.iter().filter(|category| category.id == source.category) {
            push(&category.path);
        }
    }
    paths
}

/// The read side of `DecisionAnalyzer.inspect`.
pub fn inspect(request: &InspectRequest) -> Result<InspectOutput, Refusal> {
    inspect_with(request, None)
}

/// [`inspect`] with the texts and documents of the files kept by `shared` between requests.
pub fn inspect_with(request: &InspectRequest, shared: Option<&Shared<'_>>) -> Result<InspectOutput, Refusal> {
    require_valid(request)?;
    let provider: Option<&dyn Provider<'_>> = shared.map(|shared| shared as &dyn Provider<'_>);
    let before_store = TextStore::new(request.baseline.files.clone());
    let before_corpus = Corpus::with_provider(&before_store, provider);
    let before = Snapshot::build(&facts(&request.baseline), &before_corpus)?;
    let id = request.id.as_deref();
    let full = View::full(&before.inventory);
    let view = match (request.mode, id) {
        (Mode::Inventory, Some(id)) => scoped_inventory(&before.inventory, id, request.baseline.complete)?,
        _ => full,
    };
    if request.mode == Mode::Inspect
        && let Some(id) = id
        && !before.inventory.decisions.iter().any(|source| source.id == id)
    {
        let suggestions = nearest_names(id, distinct(before.inventory.decisions.iter().map(|source| source.id.as_str())), None, None);
        return Err(not_found(not_found_message("decision", id, request.baseline.complete, &suggestions), id, suggestions, request.baseline.complete));
    }
    let scenarios: Vec<Scenario> = request.scenarios.iter().map(condition_scenario).collect();

    let mut proposed_subject = Value::Null;
    let (analysis, source_complete, outcomes) = match request.mode {
        Mode::Inventory => (inventory_analysis(&view), view.complete, None),
        Mode::Compare => {
            let proposed =
                request.proposed.as_ref().ok_or_else(|| Refusal::new("DECISION_PROPOSAL_REQUIRED", "Decision comparison requires proposed sources"))?;
            if request.baseline.workspace_id != proposed.workspace_id && request.baseline.workspace_id.is_some() && proposed.workspace_id.is_some() {
                return Err(Refusal::new("DECISION_REQUEST_INVALID", "Decision comparison crosses workspace boundaries"));
            }
            let after_store = TextStore::new(proposed.files.clone());
            let after_corpus = Corpus::with_provider(&after_store, provider);
            let after = Snapshot::build(&facts(proposed), &after_corpus)?;
            proposed_subject = ai_subject(&after, id.unwrap_or_default());
            let comparison = compare_decision_scenarios(&before, &after, id.unwrap_or_default(), &scenarios)?;
            let complete = comparison.complete;
            (to_value(&comparison).unwrap_or(Value::Null), complete, None)
        }
        Mode::Inspect => {
            let id = id.unwrap_or_default();
            let inspections: Vec<(String, Option<ScenarioInspection>)> =
                scenarios.iter().map(|scenario| (scenario.id.clone(), inspect_decision_scenario(&before, id, scenario))).collect();
            let complete = before.inventory.complete && inspections.iter().all(|(_, inspection)| inspection_complete(inspection));
            let outcomes: Vec<Value> = inspections.iter().take(16).map(|(scenario_id, inspection)| outcome(scenario_id, inspection)).collect();
            let analysis = Value::Array(
                inspections
                    .iter()
                    .map(|(scenario_id, inspection)| json!({ "scenarioId": scenario_id, "inspection": to_value(inspection).unwrap_or(Value::Null) }))
                    .collect(),
            );
            (analysis, complete, Some(outcomes))
        }
    };

    let scoped_ids = request.mode == Mode::Inventory && id.is_some();
    let unresolved_sample = if view.unresolved_definitions.is_empty() {
        None
    } else {
        Some(
            view.unresolved_definitions
                .iter()
                .take(8)
                .map(|entry| UnresolvedSample { id: entry.id.clone(), path: entry.path.clone(), reason: entry.reason.clone() })
                .collect(),
        )
    };
    Ok(InspectOutput {
        analysis,
        source_complete,
        decisions: view.decisions.len(),
        categories: view.categories.len(),
        overrides: view.overrides.len(),
        decision_ids: scoped_ids.then(|| view.decisions.iter().take(64).map(|source| source.id.clone()).collect()),
        decision_ids_truncated: scoped_ids.then_some(view.decisions.len() > 64),
        unresolved_definitions: view.unresolved_definitions.len(),
        unresolved_sample,
        outcomes,
        files_scanned: (request.mode != Mode::Inventory).then(|| decision_files(&before.inventory, id.unwrap_or_default())),
        ai_subjects: (request.mode != Mode::Inventory)
            .then(|| json!({ "baseline": ai_subject(&before, id.unwrap_or_default()), "proposed": proposed_subject })),
    })
}
