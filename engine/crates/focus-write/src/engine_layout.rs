//! `hoi4.focus_rewrite` with `layoutMode: "engine"` or `placement`: the Rust focus layout engine
//! chooses coordinates, and its `source` entries become the plan's fixed and relative positions, so
//! the ordinary source update writes x, y and relative_position_id. There is no fallback.
//!
//! Ported from `src/hoi4_agent_tools/focus/engine-layout.ts`. The TypeScript code ran the engine as
//! a child process and spoke its JSON protocol. Here the same crate (`hoi4-focus-layout`) is called
//! in process with the same request and response documents.

use std::collections::{HashMap, HashSet};

use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde_json::{Map, Value, json};

use crate::error::ServiceError;
use crate::layout::focus_lane_id;
use crate::model::{FocusLayoutNode, FocusPosition, FocusTreePlan};

pub const FOCUS_LAYOUT_REQUEST_SCHEMA: &str = "hoi4-focus-layout-request/1";

const MOVED_FOCUS_ID_LIMIT: usize = 100;
const BLOCKED_TEXT_LIMIT: usize = 1_200;

#[derive(Clone, Debug, Default)]
pub struct FocusPlacementRequest {
    pub focus_ids: Vec<String>,
    pub anchor_id: Option<String>,
    /// `left`, `right` or `either`.
    pub prefer_side: Option<String>,
    pub allow_shift: Option<bool>,
}

pub struct FocusEngineLayoutInput<'a> {
    pub plan: &'a FocusTreePlan,
    pub placement: Option<&'a FocusPlacementRequest>,
    /// Coordinates the current source gives each existing focus. An `insert` keeps every focus
    /// outside `placement.focusIds` where it is; an automatic focus there takes these coordinates.
    pub current_source_positions: Option<&'a HashMap<String, FocusPosition>>,
    /// Focus ids of the current tree, when one exists.
    pub current_focus_ids: Option<&'a HashSet<String>>,
    /// `authored` or `engine`.
    pub layout_mode: &'a str,
}

pub struct FocusEngineLayoutResult {
    pub plan: FocusTreePlan,
    pub response: Value,
    pub diagnostics: Vec<Diagnostic>,
    /// The `summary` of the tool result: the engine's metrics without its timing.
    pub summary: Value,
}

pub const FOCUS_ENGINE_REMEDY: &str = "The package bundles hoi4-engine for Windows x64, macOS arm64 and Linux x64 and arm64; reinstall it if the bundled binary fails its checksum. Elsewhere, set HOI4_ENGINE to the absolute path of a hoi4-engine binary (cargo build --release -p hoi4-engine-cli in engine/). layoutMode authored and compact do not need it.";

fn placement_error(message: &str, details: Value) -> ServiceError {
    ServiceError::new("FOCUS_PLACEMENT_INVALID", message).with_details(details)
}

fn engine_position(position: &FocusPosition) -> Value {
    match position {
        FocusPosition::Fixed { x, y, .. } => json!({ "mode": "fixed", "x": x, "y": y }),
        FocusPosition::Relative { x, y, relative_to, .. } => json!({ "mode": "relative", "x": x, "y": y, "relativeTo": relative_to }),
        FocusPosition::Auto { preferred_x, preferred_y, .. } => {
            let mut object = Map::new();
            object.insert("mode".into(), json!("auto"));
            if let Some(x) = preferred_x {
                object.insert("preferredX".into(), json!(x));
            }
            if let Some(y) = preferred_y {
                object.insert("preferredY".into(), json!(y));
            }
            Value::Object(object)
        }
    }
}

fn first(ids: Vec<String>, limit: usize) -> Vec<String> {
    ids.into_iter().take(limit).collect()
}

/// The engine request for one tree.
pub fn focus_engine_layout_request(input: &FocusEngineLayoutInput) -> Result<Value, ServiceError> {
    let plan = input.plan;
    let focus_ids: HashSet<&str> = plan.focuses.iter().map(|f| f.id.as_str()).collect();
    let placed: HashSet<&str> = input.placement.map(|p| p.focus_ids.iter().map(String::as_str).collect()).unwrap_or_default();
    if let Some(placement) = input.placement {
        let missing: Vec<String> = placement.focus_ids.iter().filter(|id| !focus_ids.contains(id.as_str())).cloned().collect();
        if !missing.is_empty() {
            return Err(placement_error("placement.focusIds names focuses that are not in the plan", json!({ "focusIds": first(missing, 100) })));
        }
        if input.layout_mode == "authored" {
            if let Some(current) = input.current_focus_ids {
                let existing: Vec<String> = placement.focus_ids.iter().filter(|id| current.contains(id.as_str())).cloned().collect();
                if !existing.is_empty() {
                    return Err(placement_error(
                        "placement in authored layout mode places only focuses the plan adds; use layoutMode engine to move existing focuses",
                        json!({ "focusIds": first(existing, 100) }),
                    ));
                }
            }
        }
        let pinned: Vec<String> = plan.focuses.iter().filter(|f| placed.contains(f.id.as_str()) && f.position.pinned()).map(|f| f.id.clone()).collect();
        if !pinned.is_empty() {
            return Err(placement_error("placement.focusIds names pinned focuses, which keep their coordinates", json!({ "focusIds": first(pinned, 100) })));
        }
    }
    let mut unplaced: Vec<String> = Vec::new();
    let mut focuses: Vec<Value> = Vec::new();
    for focus in &plan.focuses {
        let position = if placed.contains(focus.id.as_str()) {
            match &focus.position {
                FocusPosition::Auto { .. } => engine_position(&focus.position),
                _ => json!({ "mode": "auto" }),
            }
        } else if input.placement.is_some() && matches!(focus.position, FocusPosition::Auto { .. }) {
            match input.current_source_positions.and_then(|map| map.get(&focus.id)) {
                None | Some(FocusPosition::Auto { .. }) => {
                    unplaced.push(focus.id.clone());
                    json!({ "mode": "auto" })
                }
                Some(current) => engine_position(current),
            }
        } else {
            engine_position(&focus.position)
        };
        focuses.push(json!({
            "id": focus.id,
            "prerequisites": focus.prerequisites.groups.iter().map(|g| g.focus_ids.clone()).collect::<Vec<_>>(),
            "mutuallyExclusive": focus.mutually_exclusive,
            "laneId": focus_lane_id(plan, focus),
            "position": position,
            "pinned": focus.position.pinned(),
        }));
    }
    if !unplaced.is_empty() {
        return Err(placement_error(
            "placement keeps every other focus where it is, but these automatic focuses have no coordinates yet; add them to placement.focusIds or give them x and y",
            json!({ "focusIds": first(unplaced, 100) }),
        ));
    }
    let mut request = Map::new();
    request.insert("schema".into(), json!(FOCUS_LAYOUT_REQUEST_SCHEMA));
    request.insert("operation".into(), json!(if input.placement.is_none() { "layout" } else { "insert" }));
    request.insert("treeId".into(), json!(plan.id));
    request.insert(
        "lanes".into(),
        Value::Array(
            plan.lane_groups
                .iter()
                .map(|lane| {
                    let mut object = Map::new();
                    object.insert("id".into(), json!(lane.id));
                    object.insert("order".into(), json!(lane.order));
                    if let Some(minimum) = lane.minimum_x {
                        object.insert("minimumX".into(), json!(minimum));
                    }
                    if let Some(maximum) = lane.maximum_x {
                        object.insert("maximumX".into(), json!(maximum));
                    }
                    Value::Object(object)
                })
                .collect(),
        ),
    );
    request.insert("focuses".into(), Value::Array(focuses));
    if let Some(placement) = input.placement {
        let mut insert = Map::new();
        insert.insert("focusIds".into(), json!(placement.focus_ids));
        if let Some(anchor) = &placement.anchor_id {
            insert.insert("anchorId".into(), json!(anchor));
        }
        if let Some(side) = &placement.prefer_side {
            insert.insert("preferSide".into(), json!(side));
        }
        if let Some(shift) = placement.allow_shift {
            insert.insert("allowShift".into(), json!(shift));
        }
        request.insert("insert".into(), Value::Object(insert));
    }
    Ok(Value::Object(request))
}

fn engine_severity(text: &str) -> Severity {
    match text {
        "info" => Severity::Info,
        "warning" => Severity::Warning,
        "blocker" => Severity::Blocker,
        _ => Severity::Error,
    }
}

/// Engine diagnostics as tool diagnostics; their codes already carry the FOCUS_ENGINE_ prefix.
pub fn focus_engine_diagnostics(response: &Value) -> Vec<Diagnostic> {
    response["diagnostics"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    let mut diagnostic = Diagnostic::new(
                        entry["code"].as_str().unwrap_or_default(),
                        engine_severity(entry["severity"].as_str().unwrap_or("error")),
                        Category::Layout,
                        entry["message"].as_str().unwrap_or_default(),
                    );
                    let mut details = entry["details"].as_object().cloned().unwrap_or_default();
                    let ids: Vec<Value> = entry["focusIds"].as_array().map(|a| a.iter().take(100).cloned().collect()).unwrap_or_default();
                    details.insert("focusIds".into(), Value::Array(ids));
                    diagnostic.details = Some(details);
                    diagnostic
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The plan with the engine's coordinates: `source` entries become fixed or relative positions.
pub fn apply_focus_engine_source(plan: &FocusTreePlan, response: &Value) -> Result<FocusTreePlan, ServiceError> {
    let mut source: HashMap<&str, &Value> = HashMap::new();
    if let Some(entries) = response["source"].as_array() {
        for entry in entries {
            if let Some(id) = entry["id"].as_str() {
                source.insert(id, entry);
            }
        }
    }
    let mut next = plan.clone();
    for focus in &mut next.focuses {
        let Some(entry) = source.get(focus.id.as_str()) else {
            return Err(ServiceError::new("FOCUS_ENGINE_LAYOUT_MISMATCH", format!("The focus layout engine returned no position for {}", focus.id))
                .with_details(json!({ "focusId": focus.id })));
        };
        let pinned = focus.position.pinned();
        let x = entry["x"].as_i64().unwrap_or(0);
        let y = entry["y"].as_i64().unwrap_or(0);
        focus.position = match entry["relativeTo"].as_str() {
            None => FocusPosition::Fixed { x, y, pinned },
            Some(relative_to) => FocusPosition::Relative { x, y, relative_to: relative_to.to_string(), pinned },
        };
    }
    Ok(next)
}

/// Refuse when the layout that will be written differs from the engine's nodes.
pub fn assert_focus_engine_layout_written(response: &Value, nodes: &[FocusLayoutNode]) -> Result<(), ServiceError> {
    let written: HashMap<&str, &FocusLayoutNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let engine_nodes = response["nodes"].as_array().cloned().unwrap_or_default();
    let differing: Vec<String> = engine_nodes
        .iter()
        .filter(|node| {
            let id = node["id"].as_str().unwrap_or_default();
            match written.get(id) {
                Some(actual) => Some(actual.x) != node["x"].as_i64() || Some(actual.y) != node["y"].as_i64(),
                None => true,
            }
        })
        .map(|node| node["id"].as_str().unwrap_or_default().to_string())
        .collect();
    if !differing.is_empty() || written.len() != engine_nodes.len() {
        return Err(ServiceError::new(
            "FOCUS_ENGINE_LAYOUT_MISMATCH",
            "The coordinates prepared for the source differ from the focus layout engine result; nothing was written",
        )
        .with_details(json!({ "focusIds": first(differing, 100) })));
    }
    Ok(())
}

/// The refusal text carries the engine's reasons and needsRoom, because a failed rewrite reports
/// only its code and message to the agent.
fn blocked_message(response: &Value, diagnostics: &[Diagnostic]) -> String {
    let reasons: Vec<String> = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .take(3)
        .map(|d| {
            let ids: Vec<String> = d
                .details
                .as_ref()
                .and_then(|m| m.get("focusIds"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            format!(
                "{}: {}{}",
                d.code,
                d.message,
                if ids.is_empty() { String::new() } else { format!(" ({})", ids.iter().take(8).cloned().collect::<Vec<_>>().join(", ")) }
            )
        })
        .collect();
    let needs_room = response.get("needsRoom").filter(|v| !v.is_null());
    let mut parts: Vec<String> = vec![if needs_room.is_none() {
        "The focus layout engine cannot place the tree without breaking a layout rule. Nothing was written.".into()
    } else {
        "There is no free place for the new focuses. Nothing was written. Set placement.allowShift to apply the shift in needsRoom, or move the listed focuses yourself.".into()
    }];
    parts.extend(reasons);
    if let Some(room) = needs_room {
        parts.push(format!("needsRoom: {room}"));
    }
    let text = parts.join(" ");
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= BLOCKED_TEXT_LIMIT { text } else { format!("{}…", String::from_utf16_lossy(&units[..BLOCKED_TEXT_LIMIT])) }
}

/// Run the engine for one tree. Refuses (never falls back) when the engine refuses.
pub fn layout_focus_tree_with_engine(input: &FocusEngineLayoutInput) -> Result<FocusEngineLayoutResult, ServiceError> {
    let request = focus_engine_layout_request(input)?;
    let text = serde_json::to_string(&request)
        .map_err(|e| ServiceError::new("FOCUS_ENGINE_REQUEST_INVALID", format!("The focus layout engine refused the tree: {e}")))?;
    let response = match hoi4_focus_layout::respond(&text) {
        Ok(response) => serde_json::to_value(&response)
            .map_err(|e| ServiceError::new("FOCUS_ENGINE_REQUEST_INVALID", format!("The focus layout engine refused the tree: {e}")))?,
        Err(invalid) => {
            let value = invalid.to_json();
            let message = value["error"]["message"].as_str().unwrap_or(&invalid.message).to_string();
            return Err(ServiceError::new("FOCUS_ENGINE_REQUEST_INVALID", format!("The focus layout engine refused the tree: {message}"))
                .with_details(json!({ "engineCode": invalid.code, "message": message })));
        }
    };
    let diagnostics = focus_engine_diagnostics(&response);
    if response["status"] == "blocked" || response["metrics"].is_null() {
        let mut details = Map::new();
        details.insert("operation".into(), response["operation"].clone());
        if let Some(room) = response.get("needsRoom").filter(|v| !v.is_null()) {
            details.insert("needsRoom".into(), room.clone());
        }
        details.insert(
            "diagnostics".into(),
            Value::Array(
                diagnostics.iter().take(20).map(|d| json!({ "code": d.code, "severity": d.severity, "message": d.message, "details": d.details })).collect(),
            ),
        );
        details.insert("hashes".into(), response["hashes"].clone());
        return Err(ServiceError::new("FOCUS_ENGINE_BLOCKED", blocked_message(&response, &diagnostics)).with_details(Value::Object(details)));
    }
    let mut metrics = response["metrics"].as_object().cloned().unwrap_or_default();
    metrics.remove("durationMicros");
    let moved: Vec<String> = response["nodes"]
        .as_array()
        .map(|nodes| nodes.iter().filter(|n| n["moved"] == true).map(|n| n["id"].as_str().unwrap_or_default().to_string()).collect())
        .unwrap_or_default();
    let mut summary = Map::new();
    summary.insert("operation".into(), response["operation"].clone());
    summary.insert("status".into(), json!("ok"));
    summary.insert("hashes".into(), response["hashes"].clone());
    summary.insert("metrics".into(), Value::Object(metrics));
    summary.insert("movedFocusIds".into(), json!(moved.iter().take(MOVED_FOCUS_ID_LIMIT).collect::<Vec<_>>()));
    summary.insert("movedFocusCount".into(), json!(moved.len()));
    if let Some(shifted) = response.get("shifted").filter(|v| !v.is_null()) {
        if shifted.as_array().is_none_or(|a| !a.is_empty()) {
            summary.insert("shifted".into(), shifted.clone());
        }
    }
    // The engine runs in process, so its binary has no separate source.
    summary.insert("binarySource".into(), json!("package"));
    let plan = apply_focus_engine_source(input.plan, &response)?;
    Ok(FocusEngineLayoutResult { plan, response, diagnostics, summary: Value::Object(summary) })
}
