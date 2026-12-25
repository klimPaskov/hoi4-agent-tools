//! `hoi4.focus_inspect`: the plans, layouts, lint, layout verdict and presentation of the national
//! focus trees or continuous palettes of a workspace.
//!
//! Ported from `inspectFocus` and `filesForInspect` of
//! `src/hoi4_agent_tools/focus/tool-operations.ts`. The answer is the operation result before MCP
//! shaping; the inline-files notice the server would add while shaping is in its diagnostics here.

use std::collections::{BTreeMap, HashMap, HashSet};

use hoi4_artifacts::store::{ArtifactStore, ArtifactWrite, StoreLimits, StoreWorkspace, bounded_source_hash_evidence};
use hoi4_core::canonical::canonical_json;
use hoi4_core::diagnostics::Diagnostic;
use hoi4_core::files::ScannedFile;
use hoi4_core::tool::ToolWorkspace;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::ServiceError;
use crate::importer::{FocusImportOptions, import_continuous_focus_palettes, with_source};
use crate::layout::layout_focus_tree;
use crate::lint::{FocusLintOptions, lint_continuous_focus_palette, lint_focus_tree};
use crate::model::{FocusLayoutOptions, FocusLayoutResult, FocusTreePlan};
use crate::quality::delta::{FocusLayoutSide, describe_layout_delta};
use crate::quality::evaluate_focus_layout_quality;
use crate::quality::tool_output::{
    LayoutQualityDetail, layout_quality_output, layout_validation_check, layout_verdict_diagnostic, without_curved_connector_diagnostics, worst_verdict,
};
use crate::quality::types::QualityNode;
use crate::scenario::inspect_focus_scenario;
use crate::tool::presentation::{Presentation, resolve_focus_presentation};
use crate::tool::sources::FocusSources;
use crate::tool::support::{
    LintIndex, active_continuous_focus_files, active_focus_files, active_sidecar, continuous_palettes, import_focus_file, reference_catalog, sorted_paths,
    validation_from_diagnostics,
};

const INLINE_ENTRIES: usize = 100;
/// `MAX_INLINE_FILES_SCANNED` and `MAX_INLINE_DIAGNOSTICS` of `core/operation-result.ts`.
const INLINE_FILES: usize = 12;
const INLINE_DIAGNOSTICS_WITH_NOTICE: usize = 20;

/// The arguments the server has checked against the tool's input schema.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusInspectArguments {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub relative_path: Option<String>,
    #[serde(default)]
    pub tree_id: Option<String>,
    #[serde(default)]
    pub palette_id: Option<String>,
    #[serde(default)]
    pub previous: Option<FocusLayoutResult>,
    #[serde(default)]
    pub lane_spacing: Option<i64>,
    #[serde(default)]
    pub node_spacing: Option<i64>,
    #[serde(default)]
    pub scenario: Option<ScenarioArgument>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioArgument {
    pub completed_focus_ids: Vec<String>,
}

/// What one call runs with beside the scan.
pub struct FocusInspectContext<'a> {
    pub workspace: &'a ToolWorkspace,
    /// The configured focus folders (`registration.roots.focus`).
    pub focus_roots: &'a [String],
    pub tool_version: &'a str,
    pub artifact_limits: StoreLimits,
}

fn publish(
    context: &FocusInspectContext,
    revision: &str,
    content: &Value,
    source_hashes: &BTreeMap<String, String>,
    description: &str,
) -> Result<Value, ServiceError> {
    let evidence = bounded_source_hash_evidence(source_hashes);
    let short = revision.get(..16).unwrap_or(revision);
    let write = ArtifactWrite {
        name: format!("focus-inspect.{short}.json"),
        mime_type: "application/json".to_string(),
        content: format!("{}\n", canonical_json(content)).into_bytes(),
        provenance: json!({
            "kind": "focus-inspect",
            "toolVersion": context.tool_version,
            "schemaVersion": "focus-inspect.v1",
            "sourceHashes": evidence["sourceHashes"],
            "metadata": { "sourceHashInventory": evidence["inventory"] },
        }),
        description: Some(description.to_string()),
    };
    let workspace = StoreWorkspace {
        id: context.workspace.id.clone(),
        artifact_root: context.workspace.artifact_root.clone(),
        workspace_identity: context.workspace.workspace_identity.clone(),
        owner_identity: context.workspace.owner_identity.clone(),
    };
    let refused = |error: hoi4_artifacts::error::StoreError| {
        let mut refusal = ServiceError::new(error.code, error.message);
        refusal.details = error.details;
        refusal
    };
    let store = ArtifactStore::new(context.artifact_limits);
    let (logical, _, created) = store.put_chunked(&workspace, &[write], None).map_err(refused)?;
    if let Err(error) = store.commit(&workspace, &created) {
        let _ = store.release(&workspace, &created);
        return Err(refused(error));
    }
    Ok(logical.first().map_or(Value::Null, |stored| serde_json::to_value(&stored.link).unwrap_or(Value::Null)))
}

/// `filesForInspect`: a call that names a tree but no file reads only the files that define it.
fn files_for_inspect<'a>(sources: &dyn FocusSources, active: Vec<&'a ScannedFile>, arguments: &FocusInspectArguments) -> Vec<&'a ScannedFile> {
    if let Some(relative_path) = &arguments.relative_path {
        return active.into_iter().filter(|file| &file.relative_path == relative_path).collect();
    }
    let Some(tree_id) = &arguments.tree_id else { return active };
    let defining: HashSet<String> = sources.defining_paths("focus_tree", tree_id).into_iter().collect();
    let found: Vec<&ScannedFile> = active.iter().copied().filter(|file| defining.contains(&file.display_path)).collect();
    if found.is_empty() { active } else { found }
}

/// The files mod first, cut to the inline limit, and the diagnostics with the notice the server's
/// shaping puts in front when files were left out.
fn inline_result(files: &[String], diagnostics: &[Diagnostic]) -> (Vec<String>, Vec<Value>) {
    let mut ordered: Vec<&String> = files.iter().filter(|file| file.starts_with("mod:")).collect();
    ordered.extend(files.iter().filter(|file| !file.starts_with("mod:")));
    let inline: Vec<String> = ordered.into_iter().take(INLINE_FILES).cloned().collect();
    let mut shown: Vec<Value> = diagnostics.iter().take(INLINE_ENTRIES).map(|d| json!(d)).collect();
    if files.len() > INLINE_FILES {
        shown.insert(
            0,
            json!({
                "code": "MCP_INLINE_FILES_TRUNCATED",
                "severity": "info",
                "category": "configuration",
                "message": format!("Inline source inventory is limited to {INLINE_FILES} paths; use the linked resource for the complete inventory"),
                "details": { "total": files.len(), "returned": INLINE_FILES },
            }),
        );
        shown.truncate(INLINE_DIAGNOSTICS_WITH_NOTICE);
    }
    (inline, shown)
}

fn service_result(context: &FocusInspectContext, data: Value, files: &[String], diagnostics: &[Diagnostic], artifact: Value, validation: Value) -> Value {
    let (files_scanned, diagnostics) = inline_result(files, diagnostics);
    json!({
        "status": "ok",
        "code": "FOCUS_INSPECTED",
        "workspaceId": context.workspace.id,
        "filesScanned": files_scanned,
        "proposedFiles": [],
        "changedFiles": [],
        "diagnostics": diagnostics,
        "artifacts": [artifact],
        "validation": validation,
        "blockers": [],
        "data": data,
    })
}

fn inspect_continuous(sources: &dyn FocusSources, arguments: &FocusInspectArguments, context: &FocusInspectContext) -> Result<Value, ServiceError> {
    let selected: Vec<&ScannedFile> = active_continuous_focus_files(sources)
        .into_iter()
        .filter(|file| arguments.relative_path.as_ref().is_none_or(|path| &file.relative_path == path))
        .collect();
    if selected.is_empty() {
        return Err(ServiceError::new("CONTINUOUS_FOCUS_SOURCE_NOT_FOUND", "No active continuous focus source matched the request"));
    }
    let mut diagnostics = Vec::new();
    let mut palettes = Vec::new();
    for file in &selected {
        let imported = with_source(&file.bytes, &file.display_path, import_continuous_focus_palettes);
        palettes.extend(imported.continuous_focus_palettes);
        diagnostics.extend(imported.diagnostics);
    }
    palettes.retain(|palette| arguments.palette_id.as_ref().is_none_or(|id| &palette.id == id));
    if palettes.is_empty() {
        let message = match &arguments.palette_id {
            None => "The selected source contains no continuous focus palette".to_string(),
            Some(id) => format!("Continuous focus palette was not found: {id}"),
        };
        return Err(ServiceError::new("CONTINUOUS_FOCUS_PALETTE_NOT_FOUND", message));
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for palette in &palettes {
        let findings = lint_continuous_focus_palette(palette);
        counts.insert(palette.id.clone(), findings.len());
        diagnostics.extend(findings);
    }
    let presentation = resolve_focus_presentation(sources, &[], &palettes);
    diagnostics.extend(presentation.diagnostics.iter().cloned());
    let mut hashes: BTreeMap<String, String> = selected.iter().map(|file| (file.display_path.clone(), file.sha256.clone())).collect();
    hashes.extend(presentation.source_hashes.clone());
    let revision = sources.revision();
    let content = json!({
        "schemaVersion": 1,
        "mode": "continuous",
        "revision": revision,
        "continuousFocusPalettes": palettes,
        "presentation": presentation.evidence(),
        "sourceHashes": hashes,
        "diagnostics": diagnostics,
    });
    let artifact = publish(context, revision, &content, &hashes, "Continuous focus plans and diagnostics")?;
    let summaries: Vec<Value> = palettes
        .iter()
        .take(INLINE_ENTRIES)
        .map(|palette| {
            json!({
                "id": palette.id,
                "sourcePath": palette.provenance.source_path,
                "focusCount": palette.focuses.len(),
                "diagnosticCount": counts.get(&palette.id).copied().unwrap_or(0),
            })
        })
        .collect();
    let data = json!({
        "mode": "continuous",
        "revision": revision,
        "treeCount": 0,
        "paletteCount": palettes.len(),
        "trees": [],
        "palettes": summaries,
    });
    let files = sorted_paths(selected.iter().map(|file| file.display_path.clone()).chain(presentation.files_scanned.iter().cloned()));
    let (passed, check) = validation_from_diagnostics(&diagnostics);
    Ok(service_result(context, data, &files, &diagnostics, artifact, json!({ "passed": passed, "checks": [check] })))
}

/// One tree with what the call found out about it.
struct Inspected {
    plan: usize,
    layout: FocusLayoutResult,
    diagnostic_count: usize,
    quality: crate::quality::scorecard::QualityReport,
    delta: Option<Value>,
    scenario: Option<Value>,
}

fn quality_nodes(layout: &FocusLayoutResult) -> Vec<QualityNode> {
    layout.nodes.iter().map(|node| QualityNode { id: node.id.clone(), x: node.x, y: node.y }).collect()
}

fn tree_summary(plan: &FocusTreePlan, inspected: &Inspected, presentation: &Presentation, detail: LayoutQualityDetail) -> Value {
    let mut tree = Map::new();
    tree.insert("id".into(), json!(plan.id));
    tree.insert("sourcePath".into(), json!(plan.provenance.source_path));
    tree.insert("focusCount".into(), json!(plan.focuses.len()));
    tree.insert("branchCount".into(), json!(plan.branch_groups.len()));
    tree.insert("continuousPaletteCount".into(), json!(plan.continuous_focus_palette_ids.len()));
    tree.insert("continuousFocusCount".into(), json!(plan.continuous_focus_ids.len()));
    tree.insert("continuousFocusPosition".into(), json!(plan.continuous_focus_position));
    tree.insert("continuousFocusPaletteIds".into(), json!(plan.continuous_focus_palette_ids.iter().take(INLINE_ENTRIES).collect::<Vec<_>>()));
    tree.insert("resolvedTitleCount".into(), json!(plan.focuses.iter().filter(|focus| presentation.titled.contains(&focus.id)).count()));
    tree.insert("layoutHash".into(), json!(inspected.layout.layout_hash));
    tree.insert("layoutDecisionCount".into(), json!(inspected.layout.decisions.len()));
    tree.insert("layoutMetrics".into(), json!(inspected.layout.metrics));
    tree.insert("layoutQuality".into(), layout_quality_output(&inspected.quality, detail));
    if let Some(delta) = &inspected.delta {
        tree.insert("layoutDelta".into(), delta.clone());
    }
    tree.insert("diagnosticCount".into(), json!(inspected.diagnostic_count));
    if let Some(scenario) = &inspected.scenario {
        let mut summary = scenario["counts"].as_object().cloned().unwrap_or_default();
        summary.insert("choiceConflictCount".into(), json!(scenario["mutualExclusionConflicts"].as_array().map_or(0, Vec::len)));
        tree.insert("scenarioSummary".into(), Value::Object(summary));
    }
    Value::Object(tree)
}

fn inspect_national(sources: &dyn FocusSources, arguments: &FocusInspectArguments, context: &FocusInspectContext) -> Result<Value, ServiceError> {
    let selected = files_for_inspect(sources, active_focus_files(sources, context.focus_roots), arguments);
    if selected.is_empty() {
        return Err(ServiceError::new("FOCUS_SOURCE_NOT_FOUND", "No active focus source matched the request"));
    }
    let sidecars = selected.iter().map(|file| active_sidecar(sources, file)).collect::<Result<Vec<_>, _>>()?;
    let (palettes, mut diagnostics) = continuous_palettes(sources);
    let catalog = reference_catalog(sources);
    let options = FocusImportOptions { references: Some(&catalog), native_effects: sources.documented_effects() };
    let mut plans: Vec<FocusTreePlan> = Vec::new();
    for (file, sidecar) in selected.iter().zip(&sidecars) {
        let imported = import_focus_file(file, sidecar.as_ref(), &palettes, &options);
        plans.extend(imported.plans);
        diagnostics.extend(imported.diagnostics);
    }
    plans.retain(|plan| arguments.tree_id.as_ref().is_none_or(|id| &plan.id == id));
    if plans.is_empty() {
        let message = match &arguments.tree_id {
            None => "The selected source contains no national focus tree".to_string(),
            Some(id) => format!("Focus tree was not found: {id}"),
        };
        return Err(ServiceError::new("FOCUS_TREE_NOT_FOUND", message));
    }
    let index = LintIndex(sources);
    let mut inspected: Vec<Inspected> = Vec::with_capacity(plans.len());
    for (position, plan) in plans.iter().enumerate() {
        let layout_options = FocusLayoutOptions {
            previous: arguments.previous.clone(),
            lane_spacing: arguments.lane_spacing,
            node_spacing: arguments.node_spacing,
            aggressive_aesthetic_repair: false,
        };
        let layout = layout_focus_tree(plan, &layout_options)?;
        let lint_options = FocusLintOptions { index: Some(&index), layout: Some(&layout), references: Some(&catalog), ..Default::default() };
        let findings = lint_focus_tree(plan, &lint_options)?;
        let diagnostic_count = without_curved_connector_diagnostics(&findings).len();
        diagnostics.extend(findings);
        let nodes = quality_nodes(&layout);
        let quality = evaluate_focus_layout_quality(&plan.id, &plan.focuses, &plan.branch_groups, &nodes, None).report;
        let delta = arguments.previous.as_ref().map(|previous| {
            let before_nodes = quality_nodes(previous);
            let before = evaluate_focus_layout_quality(&plan.id, &plan.focuses, &plan.branch_groups, &before_nodes, None).report;
            describe_layout_delta(
                Some(&FocusLayoutSide { focuses: &plan.focuses, nodes: &before_nodes, report: &before }),
                &FocusLayoutSide { focuses: &plan.focuses, nodes: &nodes, report: &quality },
            )
            .to_json()
        });
        let scenario = match &arguments.scenario {
            Some(scenario) => Some(inspect_focus_scenario(plan, &scenario.completed_focus_ids)?),
            None => None,
        };
        inspected.push(Inspected { plan: position, layout, diagnostic_count, quality, delta, scenario });
    }
    let presentation = resolve_focus_presentation(sources, &plans, &palettes);
    diagnostics.extend(presentation.diagnostics.iter().cloned());

    let continuous = active_continuous_focus_files(sources);
    let source_files: Vec<&ScannedFile> =
        selected.iter().copied().chain(sidecars.iter().flatten().map(|sidecar| sidecar.file)).chain(continuous.iter().copied()).collect();
    let mut hashes: BTreeMap<String, String> = source_files.iter().map(|file| (file.display_path.clone(), file.sha256.clone())).collect();
    hashes.extend(presentation.source_hashes.clone());
    let revision = sources.revision();
    let layouts: Vec<Value> = inspected
        .iter()
        .map(|entry| {
            let mut record = Map::new();
            record.insert("treeId".into(), json!(plans[entry.plan].id));
            record.insert("layout".into(), json!(entry.layout));
            record.insert("diagnosticCount".into(), json!(entry.diagnostic_count));
            record.insert("layoutQuality".into(), entry.quality.to_json());
            if let Some(delta) = &entry.delta {
                record.insert("layoutDelta".into(), delta.clone());
            }
            if let Some(scenario) = &entry.scenario {
                record.insert("scenario".into(), scenario.clone());
            }
            Value::Object(record)
        })
        .collect();
    let content = json!({
        "schemaVersion": 1,
        "revision": revision,
        "plans": plans,
        "layouts": layouts,
        "continuousFocusPalettes": palettes,
        "presentation": presentation.evidence(),
        "sourceHashes": hashes,
        "diagnostics": diagnostics,
    });
    let artifact = publish(context, revision, &content, &hashes, "Focus plans, diagnostics, and stable layout decisions")?;

    let detail = match inspected.len() {
        1 => LayoutQualityDetail::Full,
        2..=4 => LayoutQualityDetail::Compact,
        _ => LayoutQualityDetail::Minimal,
    };
    let verdicts: Vec<&'static str> = inspected.iter().map(|entry| entry.quality.verdict).collect();
    let trees: Vec<Value> = inspected.iter().take(INLINE_ENTRIES).map(|entry| tree_summary(&plans[entry.plan], entry, &presentation, detail)).collect();
    let data = json!({
        "mode": "national",
        "revision": revision,
        "treeCount": plans.len(),
        "paletteCount": palettes.len(),
        "layoutVerdict": worst_verdict(&verdicts),
        "trees": trees,
        "palettes": [],
    });
    let files = sorted_paths(source_files.iter().map(|file| file.display_path.clone()).chain(presentation.files_scanned.iter().cloned()));
    // The verdicts come first: the inline list is capped, and a verdict must never be cut off.
    let mut reported: Vec<Diagnostic> = inspected
        .iter()
        .filter_map(|entry| {
            let plan = &plans[entry.plan];
            layout_verdict_diagnostic(&plan.id, &entry.quality, plan.source_location.clone())
        })
        .collect();
    reported.extend(without_curved_connector_diagnostics(&diagnostics));
    let (passed, check) = validation_from_diagnostics(&reported);
    let entries: Vec<(&str, &crate::quality::scorecard::QualityReport)> =
        inspected.iter().map(|entry| (plans[entry.plan].id.as_str(), &entry.quality)).collect();
    let validation = json!({ "passed": passed, "checks": [check, layout_validation_check(&entries)] });
    Ok(service_result(context, data, &files, &reported, artifact, validation))
}

/// Inspects the workspace the scan was made of.
pub fn inspect_focus(sources: &dyn FocusSources, arguments: &FocusInspectArguments, context: &FocusInspectContext) -> Result<Value, ServiceError> {
    if arguments.mode.as_deref() == Some("continuous") {
        inspect_continuous(sources, arguments, context)
    } else {
        inspect_national(sources, arguments, context)
    }
}
