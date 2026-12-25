//! `tool.impact_inspect`: the revision-pinned cross-system impact graph, its comparison with
//! proposed sources, the scenario suite references and the linked report.
//!
//! Ported from `src/hoi4_agent_tools/impact/service.ts` (`ImpactAnalyzer.inspect`), commit
//! `ef3d2215`.

use std::collections::{BTreeSet, HashSet};

use hoi4_core::canonical::{canonical_json, hash_canonical};
use hoi4_core::ops::{OpContext, OpResponse, Registry};
use hoi4_core::tool::ToolWorkspace;
use hoi4_engine::symbol_index::SymbolKind;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::artifact::{Report, analysis_source_evidence, publish_report};
use crate::graph::{Graph, Query, Selector, compare_impact_graphs, inspect_impact_graph};
use crate::overlay::{ProposedSourceEdit, build_overlay};
use crate::snapshot::Snapshot;
use crate::suggestions::nearest_names;
use crate::suites::{inspect_impact_scenario_suites, selector_key_of};
use crate::wire::{Outcome, ServiceError, ServiceResult, answer, read_call, slice_units};

pub const TOOL_VERSION: &str = "4.21.0";

#[derive(Deserialize)]
struct SelectorArgument {
    kind: String,
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Arguments {
    #[serde(default)]
    symbols: Vec<SelectorArgument>,
    #[serde(default)]
    changed_files: Vec<String>,
    #[serde(default)]
    scenario_suites: Vec<String>,
    #[serde(default)]
    proposed_sources: Option<Vec<ProposedSourceEdit>>,
    #[serde(default)]
    max_nodes: Option<usize>,
    #[serde(default)]
    max_edges: Option<usize>,
    #[serde(default)]
    max_depth: Option<usize>,
    #[serde(default)]
    expected_revision: Option<String>,
}

pub fn tool_version(workspace: &ToolWorkspace) -> String {
    workspace.extra.get("toolVersion").and_then(Value::as_str).unwrap_or(TOOL_VERSION).to_string()
}

fn selectors(arguments: &[SelectorArgument]) -> Outcome<Vec<Selector>> {
    arguments
        .iter()
        .map(|selector| {
            SymbolKind::parse(&selector.kind)
                .map(|kind| Selector { kind, id: selector.id.clone() })
                .ok_or_else(|| ServiceError::new("invalid_request", format!("unknown symbol kind {}", selector.kind)))
        })
        .collect()
}

fn query_value(query: &Query) -> Value {
    let mut value = serde_json::Map::new();
    value.insert("symbols".into(), Value::Array(query.symbols.iter().map(|selector| json!({ "kind": selector.kind.as_str(), "id": selector.id })).collect()));
    value.insert("changedFiles".into(), json!(query.changed_files));
    if let Some(nodes) = query.max_nodes {
        value.insert("maxNodes".into(), json!(nodes));
    }
    if let Some(edges) = query.max_edges {
        value.insert("maxEdges".into(), json!(edges));
    }
    if let Some(depth) = query.max_depth {
        value.insert("maxDepth".into(), json!(depth));
    }
    Value::Object(value)
}

/// The selectors, as the TypeScript service has them (`input.symbols`).
fn inspect(request: &Value) -> Outcome<ServiceResult> {
    let call = read_call::<Arguments>(request)?;
    let (arguments, workspace) = (call.arguments, call.workspace);
    let symbols = selectors(&arguments.symbols)?;
    let selected: HashSet<(SymbolKind, &str)> = symbols.iter().map(|selector| (selector.kind, selector.id.as_str())).collect();
    let keep = |kind: SymbolKind, id: &str| selected.contains(&(kind, id));
    let before = Snapshot::scan(&workspace, &keep)?;
    if let Some(expected) = &arguments.expected_revision
        && &before.revision != expected
    {
        return Err(ServiceError::new("IMPACT_SOURCE_STALE", "Impact source revision changed since selection")
            .with("expectedRevision", expected.as_str())
            .with("observedRevision", before.revision.as_str()));
    }
    let overlay = match &arguments.proposed_sources {
        None => None,
        Some(edits) => Some(build_overlay(&before, &workspace, edits, &keep)?),
    };
    let mut available: HashSet<&str> = before.files.iter().map(|file| file.display_path.as_str()).collect();
    if let Some(overlay) = &overlay {
        available.extend(overlay.snapshot.files.iter().map(|file| file.display_path.as_str()));
        available.extend(overlay.changes.iter().map(|change| change.path.as_str()));
    }
    for file in &arguments.changed_files {
        if !available.contains(file.as_str()) {
            return Err(ServiceError::new("IMPACT_SOURCE_UNKNOWN", "Changed file is not in the authorized source inventory or proposed overlay")
                .with("file", file.as_str()));
        }
    }
    // A symbol that nothing defines or names would answer an empty graph; say so instead (#59).
    let mut indexes = vec![&before.index];
    if let Some(overlay) = &overlay {
        indexes.push(&overlay.snapshot.index);
    }
    let unknown: Vec<&Selector> = symbols
        .iter()
        .filter(|selector| {
            !indexes.iter().any(|index| {
                index.find(selector.kind, &selector.id).is_some()
                    || index.references.iter().any(|reference| reference.to_kind == selector.kind && reference.to == selector.id)
            })
        })
        .collect();
    if !unknown.is_empty() {
        let described: Vec<(&Selector, Vec<String>)> = unknown
            .iter()
            .map(|selector| {
                let candidates: BTreeSet<&str> = before.index.find_all(selector.kind, None).map(|symbol| symbol.id.as_str()).collect();
                // The TypeScript set keeps insertion order, which only breaks ties already ordered by name.
                (*selector, nearest_names(&selector.id, candidates, None, None))
            })
            .collect();
        let message = described
            .iter()
            .map(|(selector, suggestions)| {
                let hint = if suggestions.is_empty() { String::new() } else { format!(" (did you mean {}?)", suggestions.join(", ")) };
                format!("{} {}{hint}", selector.kind.as_str(), selector.id)
            })
            .collect::<Vec<_>>()
            .join("; ");
        let incomplete = if before.complete { "" } else { " in the scanned files (the scan is incomplete)" };
        let listed: Vec<Value> = described
            .iter()
            .map(|(selector, suggestions)| json!({ "kind": selector.kind.as_str(), "id": slice_units(&selector.id, 256), "suggestions": suggestions }))
            .collect();
        return Err(ServiceError::new("IMPACT_SYMBOL_NOT_FOUND", format!("Nothing defines or uses {message}{incomplete}"))
            .with("symbols", Value::Array(listed))
            .with("scanComplete", before.complete));
    }
    let query = Query {
        symbols: symbols.clone(),
        changed_files: if arguments.changed_files.is_empty() {
            overlay.as_ref().map(|overlay| overlay.changes.iter().map(|change| change.path.clone()).collect()).unwrap_or_default()
        } else {
            arguments.changed_files.clone()
        },
        max_nodes: arguments.max_nodes,
        max_edges: arguments.max_edges,
        max_depth: arguments.max_depth,
    };
    let comparison = match &overlay {
        None => None,
        Some(overlay) => Some(compare_impact_graphs(&before, &overlay.snapshot, &query)?),
    };
    let inspected: Option<Graph> = if comparison.is_none() { Some(inspect_impact_graph(&before, &query)?) } else { None };
    let graph: &Graph = match (&comparison, &inspected) {
        (Some(comparison), _) => &comparison.after,
        (None, Some(graph)) => graph,
        (None, None) => unreachable!("one of the graphs exists"),
    };
    // The graph the scenario suites are matched against: the before and after consumers together.
    let after_snapshot: &Snapshot = overlay.as_ref().map(|overlay| &overlay.snapshot).unwrap_or(&before);
    let mut relevant_symbols: HashSet<String> = symbols.iter().map(|selector| selector_key_of(selector.kind, &selector.id)).collect();
    let mut relevant_files: HashSet<String> = graph.affected_files.iter().cloned().collect();
    let mut suite_affected: Vec<String> = Vec::new();
    if let Some(comparison) = &comparison {
        for edge in comparison.before.direct_consumers.iter().chain(&comparison.before.transitive_consumers) {
            let selector = edge.source_selector(&before);
            relevant_symbols.insert(selector_key_of(selector.kind, &selector.id));
        }
        relevant_files.extend(comparison.before.affected_files.iter().cloned());
        suite_affected.extend(comparison.before.affected_files.iter().cloned());
    }
    for edge in graph.direct_consumers.iter().chain(&graph.transitive_consumers) {
        let selector = edge.source_selector(after_snapshot);
        relevant_symbols.insert(selector_key_of(selector.kind, &selector.id));
    }
    suite_affected.extend(graph.affected_files.iter().cloned());
    let mut seen_affected: HashSet<String> = HashSet::new();
    suite_affected.retain(|file| seen_affected.insert(file.clone()));
    let scenario_suites = inspect_impact_scenario_suites(&workspace, &arguments.scenario_suites, &relevant_symbols, &relevant_files)?;
    let analysis_complete = match &comparison {
        Some(comparison) => comparison.complete,
        None => graph.complete,
    };
    let complete = analysis_complete && scenario_suites.complete;
    let analysis_value = match &comparison {
        Some(comparison) => comparison.to_value(&before, after_snapshot),
        None => graph.to_value(&before),
    };
    let mode = if overlay.is_none() { "inspect" } else { "compare" };
    let mut report = serde_json::Map::new();
    report.insert("schemaVersion".into(), json!("impact-analysis.v1"));
    report.insert("mode".into(), json!(mode));
    report.insert("query".into(), query_value(&query));
    if let Some(overlay) = &overlay {
        report.insert("proposedChanges".into(), Value::Array(overlay.changes.iter().map(|change| change.to_value()).collect()));
    }
    report.insert("analysis".into(), analysis_value);
    report.insert("scenarioSuites".into(), scenario_suites.to_value());
    let report = Value::Object(report);
    let report_hash = hash_canonical(&report);
    let evidence = analysis_source_evidence(&before, overlay.as_ref().map(|overlay| &overlay.snapshot), &scenario_suites.source_hashes);
    let link = publish_report(
        &workspace,
        &tool_version(&workspace),
        &Report {
            name: format!("impact-{}.json", &report_hash[..24]),
            content: format!("{}\n", canonical_json(&report)),
            kind: "impact-analysis",
            schema_version: "impact-analysis.v1",
            description: "Revision-pinned cross-system impact graph and source evidence",
            evidence: &evidence,
            before_revision: &before.revision,
            after_revision: overlay.as_ref().map(|overlay| overlay.snapshot.revision.as_str()),
            metadata: None,
        },
    )?;
    let mut data = serde_json::Map::new();
    data.insert("mode".into(), json!(mode));
    data.insert("sourceRevision".into(), json!(before.revision));
    if let Some(overlay) = &overlay {
        data.insert("proposedRevision".into(), json!(overlay.snapshot.revision));
    }
    data.insert("reportHash".into(), json!(report_hash));
    data.insert("complete".into(), json!(complete));
    data.insert("definitions".into(), json!(graph.definitions.len()));
    data.insert("directConsumers".into(), json!(graph.direct_consumers.len()));
    data.insert("transitiveConsumers".into(), json!(graph.transitive_consumers.len()));
    data.insert("affectedFiles".into(), json!(graph.affected_files.len()));
    data.insert("affectedFilePaths".into(), json!(graph.affected_files.iter().take(64).collect::<Vec<_>>()));
    data.insert("cycles".into(), json!(graph.cycles.len()));
    data.insert("scenarioSuites".into(), json!(scenario_suites.scanned_suites));
    data.insert("affectedCases".into(), json!(scenario_suites.matches.len()));
    data.insert("unresolved".into(), json!(graph.unresolved.len() + graph.dynamic_references.len() + scenario_suites.unresolved.len()));
    if let Some(comparison) = &comparison {
        data.insert("addedConsumers".into(), json!(comparison.added_consumers.len()));
        data.insert("removedConsumers".into(), json!(comparison.removed_consumers.len()));
    }
    let mut result = ServiceResult::empty(&workspace.id, Value::Object(data));
    result.code = if complete { "IMPACT_ANALYZED" } else { "IMPACT_ANALYZED_PARTIAL" }.to_string();
    result.artifacts = vec![link];
    result.proposed_files = overlay.as_ref().map(|overlay| overlay.changes.iter().take(64).map(|change| change.path.clone()).collect()).unwrap_or_default();
    // The seed files and the files of the consumers, not the first files of the workspace (#66).
    let mut inline: Vec<String> = Vec::new();
    let mut inline_seen: HashSet<String> = HashSet::new();
    for file in query.changed_files.iter().chain(&suite_affected) {
        if inline_seen.insert(file.clone()) {
            inline.push(file.clone());
        }
    }
    result.set_inline_files_scanned(&inline);
    result.validation = json!({
        "passed": complete,
        "checks": [{
            "id": "impact-coverage",
            "passed": complete,
            "message": if complete {
                "Selected impact graph is complete under the declared bounds"
            } else {
                "Impact graph has source, dynamic-reference, or traversal boundaries; inspect the linked report"
            },
        }],
    });
    Ok(result)
}

pub fn register(registry: &mut Registry) {
    registry.add_fn("tool.impact_inspect", |_: &OpContext, request, _| -> OpResponse { answer(inspect(request)) });
}
