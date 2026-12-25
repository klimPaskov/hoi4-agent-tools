//! The `OperationResult` of `hoi4.event_inspect`: counts, completeness, partial reasons and the
//! validation summary of an inspected graph.
//!
//! Adapted from `src/hoi4_agent_tools/event/operations.ts` (`inspectEvents`, `eventGraphCounts`,
//! `eventGraphValidation`, `eventPartialReasons`) and `event/service.ts` (`eventDiagnostics`) at
//! the port branch, and `core/operation-result.ts` (`setInlineFilesScanned`). The server shapes the
//! MCP content from this result; nothing here builds MCP content.

use std::collections::{HashMap, HashSet};

use crate::graph_build::{list, text, text_opt};
use crate::val::{Map, Value, json};

/// `MAX_INLINE_FILES_SCANNED` and `MAX_INLINE_DIAGNOSTICS` of `core/operation-result.ts`.
const MAX_INLINE_FILES_SCANNED: usize = 12;
const MAX_INLINE_DIAGNOSTICS: usize = 20;
/// `EVENT_GRAPH_SNAPSHOT_MAX_BYTES`.
pub const GRAPH_SNAPSHOT_MAX_BYTES: u64 = 134_217_728;

fn is_blocking(diagnostic: &Value) -> bool {
    matches!(text(diagnostic, "severity"), "error" | "blocker")
}

fn diagnostic_key(diagnostic: &Value) -> String {
    let location = diagnostic.get("location").filter(|value| !value.is_null());
    let path = location.map_or("", |location| text(location, "path"));
    let offset = location.and_then(|location| location.get("start")).and_then(|start| start.get("offset")).and_then(Value::as_i64).unwrap_or(-1);
    format!("{}:{path}:{offset}", text(diagnostic, "code"))
}

/// `eventIssueDiagnostic`.
fn issue_diagnostic(issue: &Value) -> Value {
    let mut map = Map::new();
    map.insert("code".into(), Value::from(text(issue, "code")));
    map.insert("severity".into(), Value::from(text(issue, "severity")));
    map.insert("category".into(), Value::from(if text(issue, "classification") == "confirmed_error" { "reference" } else { "design" }));
    map.insert("message".into(), Value::from(text(issue, "message")));
    for key in ["location", "related"] {
        if let Some(value) = issue.get(key).filter(|value| !value.is_null()) {
            map.insert(key.into(), value.clone());
        }
    }
    let mut details = Map::new();
    details.insert("classification".into(), issue.get("classification").cloned().unwrap_or_default());
    details.insert("confidence".into(), issue.get("confidence").cloned().unwrap_or_default());
    details.insert("blockers".into(), issue.get("blockers").cloned().unwrap_or_default());
    if let Some(extra) = issue.get("details").and_then(Value::as_object) {
        for (key, value) in extra.iter() {
            details.insert(key.clone(), value.clone());
        }
    }
    map.insert("details".into(), Value::Object(details));
    Value::Object(map)
}

/// `eventDiagnostics`: the graph's own diagnostics, then its issues as diagnostics (an issue whose
/// code and location a diagnostic already has is left out).
pub fn event_diagnostics(graph: &Value) -> Vec<Value> {
    let existing: HashSet<String> = list(graph, "diagnostics").iter().map(diagnostic_key).collect();
    let mut all: Vec<Value> = list(graph, "diagnostics").to_vec();
    for issue in list(graph, "issues") {
        let diagnostic = issue_diagnostic(issue);
        if !existing.contains(&diagnostic_key(&diagnostic)) {
            all.push(diagnostic);
        }
    }
    all
}

fn statistic(graph: &Value, key: &str) -> u64 {
    graph.get("statistics").and_then(|statistics| statistics.get(key)).and_then(Value::as_u64).unwrap_or(0)
}

/// `eventGraphCounts`.
pub fn event_graph_counts(graph: &Value, artifacts: usize) -> Value {
    let diagnostics = event_diagnostics(graph);
    json!({
        "events": statistic(graph, "eventCount"),
        "options": statistic(graph, "optionCount"),
        "entries": statistic(graph, "entryCount"),
        "helpers": statistic(graph, "helperCount"),
        "unresolvedNodes": statistic(graph, "unresolvedNodeCount"),
        "terminals": statistic(graph, "terminalCount"),
        "edges": statistic(graph, "edgeCount"),
        "derivedEdges": statistic(graph, "derivedEdgeCount"),
        "stateAccesses": statistic(graph, "stateAccessCount"),
        "issues": statistic(graph, "issueCount"),
        "diagnostics": diagnostics.len(),
        "blockingDiagnostics": diagnostics.iter().filter(|diagnostic| is_blocking(diagnostic)).count(),
        "skippedSources": graph.get("skippedSourceCount").and_then(Value::as_u64).unwrap_or(0),
        "artifacts": artifacts,
    })
}

fn analysis_mode(graph: &Value) -> &str {
    text_opt(graph, "analysisMode").unwrap_or("full")
}

fn graph_complete(graph: &Value) -> bool {
    graph.get("complete").and_then(Value::as_bool).unwrap_or(false)
}

fn skipped_count(graph: &Value) -> u64 {
    graph.get("skippedSourceCount").and_then(Value::as_u64).unwrap_or(0)
}

/// `eventGraphValidation`. `answer_paths` names the source files a focused trace or path stands
/// on; blocking diagnostics elsewhere are counted apart.
pub fn event_graph_validation(graph: &Value, answer_paths: Option<&HashSet<String>>) -> Value {
    let diagnostics = event_diagnostics(graph);
    let blocking_total = diagnostics.iter().filter(|diagnostic| is_blocking(diagnostic)).count();
    let blocking_here = match answer_paths {
        None => blocking_total,
        Some(paths) => diagnostics
            .iter()
            .filter(|diagnostic| {
                is_blocking(diagnostic) && diagnostic.get("location").filter(|v| !v.is_null()).is_some_and(|location| paths.contains(text(location, "path")))
            })
            .count(),
    };
    let blocking_elsewhere = blocking_total - blocking_here;
    let focused = analysis_mode(graph) == "focused";
    let skipped = skipped_count(graph);
    let boundary_passed = graph_complete(graph) || (focused && skipped == 0);
    let passed = boundary_passed && blocking_here == 0;
    let helper_limit = list(graph, "issues")
        .iter()
        .any(|issue| matches!(text(issue, "code"), "EVENT_HELPER_DEPTH_LIMIT" | "EVENT_HELPER_PROJECTION_LIMIT" | "EVENT_HELPER_STATE_PROJECTION_LIMIT"));
    let message = if blocking_here > 0 {
        format!(
            "{blocking_here} blocking event-chain diagnostics{}; full evidence is linked",
            if answer_paths.is_none() { "" } else { " in the files of this answer" }
        )
    } else if answer_paths.is_some() && blocking_elsewhere > 0 {
        format!("No blocking diagnostics in the files of this answer; {blocking_elsewhere} elsewhere in the workspace are in the linked evidence")
    } else if graph_complete(graph) {
        "The event-chain analysis is complete and has no blocking diagnostics".to_string()
    } else if focused && skipped == 0 {
        "Whole-workspace helper projections and lifecycle passes were deferred; the requested event analysis retains direct source evidence".to_string()
    } else if focused {
        format!("{skipped} event-analysis source(s) were skipped; linked evidence records the partial boundary")
    } else if helper_limit {
        "Helper expansion reached a depth or materialization boundary; helper_expansion mode provides bounded source-linked continuation".to_string()
    } else {
        format!("{skipped} event-analysis source(s) were skipped; full evidence is linked")
    };
    json!({ "passed": passed, "checks": [{ "id": "event-analysis", "passed": passed, "message": message }] })
}

/// The validation of a helper expansion (`helperExpansionValidation`).
pub fn helper_expansion_validation(summary: &Value) -> Value {
    let complete = summary.get("complete").and_then(Value::as_bool).unwrap_or(false);
    let number = |key: &str| summary.get(key).and_then(Value::as_u64).unwrap_or(0);
    let source_complete = summary.get("sourceComplete").and_then(Value::as_bool).unwrap_or(false);
    json!({
        "passed": complete,
        "checks": [{
            "id": "helper-expansion-coverage",
            "passed": complete,
            "message": format!(
                "{}/{} roots finished; {} depth stops; source inventory {}; static source coverage only, not runtime validity",
                number("completedRoots"),
                number("totalRoots"),
                number("depthStops"),
                if source_complete { "complete" } else { "partial" }
            ),
        }],
    })
}

/// `eventAnswerComplete`.
pub fn event_answer_complete(graph: &Value, helper_expansion: Option<&Value>, summary: Option<&Value>) -> bool {
    if let Some(expansion) = helper_expansion {
        return expansion.get("complete").and_then(Value::as_bool).unwrap_or(false);
    }
    if graph_complete(graph) {
        return true;
    }
    let Some(summary) = summary else { return false };
    if analysis_mode(graph) != "focused" || skipped_count(graph) != 0 {
        return false;
    }
    match summary.get("trace") {
        Some(trace @ Value::Object(_)) => {
            trace.get("truncated").and_then(Value::as_bool) == Some(false) && trace.get("boundaryNodes").and_then(Value::as_u64) == Some(0)
        }
        _ => summary.get("found").and_then(Value::as_bool) == Some(true) && summary.get("unresolvedAssumptions").and_then(Value::as_u64) == Some(0),
    }
}

/// `answerPaths`: the source files of a focused trace or path, or `None` for any other answer.
pub fn answer_paths(graph: &Value, report: &Value) -> Option<HashSet<String>> {
    if analysis_mode(graph) != "focused" {
        return None;
    }
    let path_of = |node: &Value| -> Option<String> {
        node.get("location")
            .filter(|v| !v.is_null())
            .and_then(|location| text_opt(location, "path"))
            .or_else(|| text_opt(node, "sourcePath"))
            .map(str::to_string)
    };
    let nodes: Vec<&Value> = match report.get("trace").and_then(|trace| trace.get("nodes")).and_then(Value::as_array) {
        Some(nodes) => nodes.iter().collect(),
        None => report.get("explanation")?.get("steps")?.as_array()?.iter().filter_map(|step| step.get("node")).collect(),
    };
    Some(nodes.into_iter().filter_map(path_of).collect())
}

/// `eventPartialReasons`.
pub fn event_partial_reasons(graph: &Value, helper_expansion: Option<&Value>, summary: Option<&Value>) -> Vec<Value> {
    let mut reasons: Vec<(&str, String, Option<Value>)> = Vec::new();
    if helper_expansion.is_some_and(|expansion| expansion.get("complete").and_then(Value::as_bool) == Some(false)) {
        reasons.push((
            "EVENT_HELPER_EXPANSION_INCOMPLETE",
            "Helper expansion stopped at its depth or size limit; continue it with mode helper_expansion from a helper on its boundary".to_string(),
            None,
        ));
    }
    let skipped = skipped_count(graph);
    if skipped > 0 {
        reasons.push((
            "EVENT_SOURCES_SKIPPED",
            format!("{skipped} event source file(s) were skipped as over a size limit, so events they define are missing from this answer"),
            Some(json!({ "skippedSources": skipped })),
        ));
    }
    let trace = summary.and_then(|summary| summary.get("trace")).filter(|trace| trace.is_object());
    let cut = trace.is_some_and(|trace| {
        trace.get("truncated").and_then(Value::as_bool) == Some(true) || trace.get("boundaryNodes").and_then(Value::as_u64).is_some_and(|n| n > 0)
    });
    if cut {
        reasons.push((
            "EVENT_TRACE_TRUNCATED",
            "The trace stopped at its limits and continues beyond its boundary nodes; raise maxDepth or maxNodes, or trace again from a node on the boundary"
                .to_string(),
            None,
        ));
    } else if analysis_mode(graph) == "focused" && skipped == 0 && helper_expansion.is_none() {
        reasons.push((
            "EVENT_FOCUSED_ANALYSIS_DEFERRED",
            "This large workspace defers the workspace-wide helper projections and state links, so callers and state links that exist only inside scripted effects may be missing from this answer".to_string(),
            None,
        ));
    }
    reasons
        .into_iter()
        .map(|(code, message, details)| {
            let mut map = Map::new();
            map.insert("category".into(), Value::from("configuration"));
            map.insert("code".into(), Value::from(code));
            map.insert("severity".into(), Value::from("info"));
            map.insert("message".into(), Value::String(message));
            if let Some(details) = details {
                map.insert("details".into(), details);
            }
            Value::Object(map)
        })
        .collect()
}

/// The request fields that `inspectEvents` echoes in `data.boundary`.
#[derive(Debug, Default, Clone)]
pub struct BoundaryInput {
    pub direction: Option<String>,
    pub max_depth: Option<u64>,
    pub max_nodes: Option<u64>,
    pub max_edges: Option<u64>,
    pub expand_helpers: Option<bool>,
    pub refresh: Option<bool>,
}

/// Everything `inspectEvents` needs from one inspection.
pub struct Inspected<'a> {
    pub workspace_id: &'a str,
    pub mode: &'a str,
    pub graph: &'a Value,
    pub graph_hash: &'a str,
    pub report: &'a Value,
    pub summary: Option<&'a Value>,
    pub helper_expansion: Option<&'a Value>,
    /// The public links of the stored artifacts, in order.
    pub artifacts: Vec<Value>,
    pub graph_snapshot_omitted: bool,
    pub input: BoundaryInput,
}

/// `setInlineFilesScanned`.
fn set_inline_files_scanned(result: &mut Map, files: &[String], diagnostics: &mut Vec<Value>) {
    let mut ordered: Vec<&String> = files.iter().filter(|file| file.starts_with("mod:")).collect();
    ordered.extend(files.iter().filter(|file| !file.starts_with("mod:")));
    result.insert("filesScanned".into(), Value::Array(ordered.into_iter().take(MAX_INLINE_FILES_SCANNED).map(|file| Value::from(file.as_str())).collect()));
    if files.len() > MAX_INLINE_FILES_SCANNED {
        diagnostics.insert(
            0,
            json!({
                "code": "MCP_INLINE_FILES_TRUNCATED",
                "severity": "info",
                "category": "configuration",
                "message": format!("Inline source inventory is limited to {MAX_INLINE_FILES_SCANNED} paths; use the linked resource for the complete inventory"),
                "details": { "total": files.len(), "returned": MAX_INLINE_FILES_SCANNED },
            }),
        );
        diagnostics.truncate(MAX_INLINE_DIAGNOSTICS);
    }
}

/// `inspectEvents`: the `OperationResult` of one inspection.
pub fn inspect_result(inspected: &Inspected<'_>) -> Value {
    let Inspected { workspace_id, mode, graph, graph_hash, report, summary, helper_expansion, graph_snapshot_omitted, input, .. } = inspected;
    let counts = event_graph_counts(graph, inspected.artifacts.len());
    let expansion_depth = helper_expansion.and_then(|expansion| expansion.get("maxDepth")).and_then(Value::as_u64);
    let boundary = json!({
        "direction": input.direction.clone().unwrap_or_else(|| "both".to_string()),
        "maxDepth": expansion_depth.or(input.max_depth).unwrap_or(8),
        "maxNodes": if helper_expansion.is_none() { input.max_nodes.unwrap_or(500) } else { 0 },
        "maxEdges": if helper_expansion.is_none() { input.max_edges.unwrap_or(2_000) } else { 0 },
        "expandHelpers": helper_expansion.is_some() || input.expand_helpers.unwrap_or(*mode == "explain_path"),
        "refresh": input.refresh.unwrap_or(*mode == "scan"),
    });
    let mut data = Map::new();
    data.insert("mode".into(), Value::from(*mode));
    data.insert("analysisMode".into(), Value::from(analysis_mode(graph)));
    data.insert("revision".into(), graph.get("revision").cloned().unwrap_or_default());
    data.insert("graphHash".into(), Value::from(*graph_hash));
    data.insert("counts".into(), counts);
    if let Some(expansion) = helper_expansion {
        data.insert("helperExpansion".into(), (*expansion).clone());
    }
    if let Some(summary) = summary {
        data.insert("summary".into(), (*summary).clone());
    }
    data.insert("boundary".into(), boundary);

    let complete = event_answer_complete(graph, *helper_expansion, *summary);
    let mut diagnostics: Vec<Value> = Vec::new();
    if !complete {
        diagnostics.extend(event_partial_reasons(graph, *helper_expansion, *summary));
    }
    let files: Vec<String> = list(graph, "filesScanned").iter().filter_map(|file| file.as_str().map(str::to_string)).collect();
    let mut result = Map::new();
    set_inline_files_scanned(&mut result, &files, &mut diagnostics);
    if *graph_snapshot_omitted {
        diagnostics.push(json!({
            "category": "configuration",
            "code": "EVENT_GRAPH_SNAPSHOT_OMITTED",
            "severity": "info",
            "message": "The workspace graph is too large to retain as a snapshot artifact; the scan report is linked, and comparisons use revisions held by this server",
            "details": { "maximumBytes": GRAPH_SNAPSHOT_MAX_BYTES },
        }));
    }
    let validation = match helper_expansion {
        Some(expansion) => helper_expansion_validation(expansion),
        None => event_graph_validation(graph, answer_paths(graph, report).as_ref()),
    };
    result.insert("status".into(), Value::from("ok"));
    result.insert("code".into(), Value::from(if complete { "EVENT_INSPECTED" } else { "EVENT_INSPECTED_PARTIAL" }));
    result.insert("workspaceId".into(), Value::from(*workspace_id));
    result.insert("proposedFiles".into(), Value::Array(Vec::new()));
    result.insert("changedFiles".into(), Value::Array(Vec::new()));
    result.insert("diagnostics".into(), Value::Array(diagnostics));
    result.insert("artifacts".into(), Value::Array(inspected.artifacts.clone()));
    result.insert("validation".into(), validation);
    result.insert("blockers".into(), Value::Array(Vec::new()));
    result.insert("data".into(), Value::Object(data));
    Value::Object(result)
}

/// A map of event-node ids to their source paths, used by callers that name a node's file.
pub fn node_source_paths(graph: &Value) -> HashMap<String, String> {
    list(graph, "nodes").iter().filter_map(|node| Some((text(node, "id").to_string(), text_opt(node, "sourcePath")?.to_string()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(complete: bool, mode: &str, skipped: u64) -> Value {
        json!({
            "analysisMode": mode, "complete": complete, "revision": "rev", "skippedSourceCount": skipped,
            "filesScanned": ["game:events/a.txt", "mod:events/b.txt"],
            "statistics": { "eventCount": 2, "optionCount": 3, "entryCount": 0, "helperCount": 1, "unresolvedNodeCount": 0, "terminalCount": 0, "edgeCount": 4, "derivedEdgeCount": 1, "stateAccessCount": 2, "issueCount": 1 },
            "issues": [{ "code": "EVENT_X", "severity": "error", "classification": "confirmed_error", "confidence": "high", "message": "m", "blockers": [], "details": { "name": "f" },
                "location": { "path": "mod:events/b.txt", "start": { "offset": 5, "line": 1, "column": 1 }, "end": { "offset": 9, "line": 1, "column": 5 } } }],
            "diagnostics": [],
        })
    }

    #[test]
    fn counts_come_from_the_statistics_and_the_issue_diagnostics() {
        let counts = event_graph_counts(&graph(true, "full", 0), 2);
        assert_eq!(counts["events"], Value::from(2));
        assert_eq!(counts["diagnostics"], Value::from(1));
        assert_eq!(counts["blockingDiagnostics"], Value::from(1));
        assert_eq!(counts["artifacts"], Value::from(2));
    }

    #[test]
    fn an_issue_the_graph_already_reports_is_not_counted_twice() {
        let mut graph = graph(true, "full", 0);
        let diagnostic = issue_diagnostic(&graph["issues"][0]);
        graph["diagnostics"] = Value::Array(vec![diagnostic]);
        assert_eq!(event_diagnostics(&graph).len(), 1);
    }

    #[test]
    fn a_complete_graph_answers_inspected_and_a_blocking_issue_fails_validation() {
        let result = inspect_result(&Inspected {
            workspace_id: "w",
            mode: "lint",
            graph: &graph(true, "full", 0),
            graph_hash: "h",
            report: &json!({}),
            summary: None,
            helper_expansion: None,
            artifacts: Vec::new(),
            graph_snapshot_omitted: false,
            input: BoundaryInput::default(),
        });
        assert_eq!(result["code"], Value::from("EVENT_INSPECTED"));
        assert_eq!(result["validation"]["passed"], Value::from(false));
        assert_eq!(result["filesScanned"][0], Value::from("mod:events/b.txt"));
        assert_eq!(result["data"]["boundary"]["maxDepth"], Value::from(8));
        assert_eq!(result["data"]["boundary"]["refresh"], Value::from(false));
    }

    #[test]
    fn a_focused_answer_without_a_complete_trace_is_partial_with_a_reason() {
        let graph = graph(false, "focused", 0);
        let summary = json!({ "trace": { "truncated": true, "boundaryNodes": 2 } });
        assert!(!event_answer_complete(&graph, None, Some(&summary)));
        let reasons = event_partial_reasons(&graph, None, Some(&summary));
        assert_eq!(reasons.len(), 1);
        assert_eq!(reasons[0]["code"], Value::from("EVENT_TRACE_TRUNCATED"));
        let finished = json!({ "trace": { "truncated": false, "boundaryNodes": 0 } });
        assert!(event_answer_complete(&graph, None, Some(&finished)));
        let deferred = event_partial_reasons(&graph, None, None);
        assert_eq!(deferred[0]["code"], Value::from("EVENT_FOCUSED_ANALYSIS_DEFERRED"));
    }

    #[test]
    fn skipped_sources_are_a_partial_reason_with_their_count() {
        let reasons = event_partial_reasons(&graph(false, "full", 3), None, None);
        assert_eq!(reasons[0]["code"], Value::from("EVENT_SOURCES_SKIPPED"));
        assert_eq!(reasons[0]["details"]["skippedSources"], Value::from(3));
    }

    #[test]
    fn the_files_of_a_focused_answer_scope_the_blocking_count() {
        let graph = graph(false, "focused", 0);
        let elsewhere: HashSet<String> = ["mod:events/other.txt".to_string()].into_iter().collect();
        let validation = event_graph_validation(&graph, Some(&elsewhere));
        assert_eq!(validation["passed"], Value::from(true));
        let here: HashSet<String> = ["mod:events/b.txt".to_string()].into_iter().collect();
        assert_eq!(event_graph_validation(&graph, Some(&here))["passed"], Value::from(false));
    }

    #[test]
    fn more_than_twelve_files_truncate_the_inline_list_and_say_so() {
        let mut graph = graph(true, "full", 0);
        graph["filesScanned"] = Value::Array((0..30).map(|n| Value::from(format!("mod:events/{n:02}.txt"))).collect());
        let result = inspect_result(&Inspected {
            workspace_id: "w",
            mode: "roots",
            graph: &graph,
            graph_hash: "h",
            report: &json!({}),
            summary: None,
            helper_expansion: None,
            artifacts: Vec::new(),
            graph_snapshot_omitted: false,
            input: BoundaryInput::default(),
        });
        assert_eq!(result["filesScanned"].as_array().map(Vec::len), Some(12));
        assert_eq!(result["diagnostics"][0]["code"], Value::from("MCP_INLINE_FILES_TRUNCATED"));
    }
}
