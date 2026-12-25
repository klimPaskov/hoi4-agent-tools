//! The map plan: every operation of a `hoi4.map_rewrite` request in order, each against the
//! index of the changes before it, with blockers for the operations that fail.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`planMapOperationSteps`,
//! `planMapOperations`, `manifestOperationData`, `mergeBounds`, `reassignOrphanBuildingPositions`,
//! `fillStateBuildingPositions`, `idHoles`, `closeStateIdHoles`, `replaceDelimitedFields`),
//! commit `b55a8aad`. The TypeScript generator yields for cooperative cancellation; the engine
//! plans synchronously and the caller cancels the whole operation.

use std::collections::{BTreeMap, BTreeSet};

use hoi4_core::canonical::{canonical_json, sha256_hex};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::changes::{Changes, ProposedChange, current_index, file_by_display, index_with_proposed_changes, normalize_relative};
use super::source::TableSource;
use crate::landmass::text::number_text;
use crate::model::{MapError, MapIndex, as_id};
use crate::ops::renumber::renumber_states;
use crate::ops::{self, Op, not_ported};
use crate::parse::records::BuildingPositionRecord;

/// `PixelDiffBounds`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedBounds {
    pub min_x: i64,
    pub min_y: i64,
    pub max_x: i64,
    pub max_y: i64,
    pub count: u64,
}

/// `mergeBounds`.
pub fn merge_bounds(left: Option<ChangedBounds>, right: Option<ChangedBounds>) -> Option<ChangedBounds> {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(l), Some(r)) => Some(ChangedBounds {
            min_x: l.min_x.min(r.min_x),
            min_y: l.min_y.min(r.min_y),
            max_x: l.max_x.max(r.max_x),
            max_y: l.max_y.max(r.max_y),
            count: l.count + r.count,
        }),
    }
}

/// `MapOperationBlocker`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub code: String,
    pub message: String,
    pub operation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

/// One operation as the transaction manifest records it.
#[derive(Clone, Debug, Serialize)]
pub struct ManifestOperation {
    pub id: String,
    pub kind: String,
    pub summary: String,
    pub data: Value,
}

/// `MapOperationPlan`.
pub struct MapPlan {
    pub changes: Vec<ProposedChange>,
    pub diagnostics: Vec<Diagnostic>,
    pub blockers: Vec<Blocker>,
    pub allocations: Vec<Value>,
    pub expected_changed_bounds: Option<ChangedBounds>,
    pub final_index: MapIndex,
    pub operations: Vec<ManifestOperation>,
    pub territory: Vec<Value>,
    pub world_outputs: Vec<Value>,
}

/// `manifestOperationData`: an inline geography model is kept as its SHA-256 and size.
pub fn manifest_operation_data(raw: &Value) -> Value {
    let mut data = raw.clone();
    if raw.get("kind").and_then(Value::as_str) == Some("create_world")
        && let Some(geography) = raw.get("geography")
    {
        let canonical = canonical_json(geography);
        data["geography"] = json!({ "sha256": sha256_hex(canonical.as_bytes()), "bytes": canonical.len() });
    }
    data
}

fn map_diagnostic(code: &str, severity: Severity, message: impl Into<String>, operation_id: &str, details: Value) -> Diagnostic {
    let mut d = Diagnostic::new(code, severity, Category::Map, message);
    d.operation_id = Some(operation_id.to_string());
    if let Value::Object(map) = details {
        d.details = Some(map);
    }
    d
}

fn blocker_of(error: MapError, operation_id: &str) -> (Blocker, Diagnostic) {
    let details = match &error.details {
        Value::Object(map) if !map.is_empty() => Some(map.clone()),
        _ => None,
    };
    let blocker = Blocker { code: error.code.clone(), message: error.message.clone(), operation_id: operation_id.to_string(), details: details.clone() };
    let mut diagnostic = Diagnostic::new(error.code, Severity::Blocker, Category::Map, error.message);
    diagnostic.operation_id = Some(operation_id.to_string());
    diagnostic.details = details;
    (blocker, diagnostic)
}

/// `planMapOperations`.
pub fn plan_map_operations(base: &MapIndex, operations: &[Value]) -> Result<MapPlan, MapError> {
    let mut changes = Changes::default();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut blockers: Vec<Blocker> = Vec::new();
    let mut allocations: Vec<Value> = Vec::new();
    let mut bounds: Option<ChangedBounds> = None;
    let mut manifest: Vec<ManifestOperation> = Vec::new();
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut parsed: Vec<Op> = Vec::new();
    for raw in operations {
        let op = Op::from_value(raw)?;
        if !ids.insert(op.id.clone()) {
            blockers.push(Blocker {
                code: "MAP_OPERATION_ID_DUPLICATE".into(),
                message: format!("Operation ID {} is duplicated", op.id),
                operation_id: op.id.clone(),
                details: None,
            });
            continue;
        }
        manifest.push(ManifestOperation { id: op.id.clone(), kind: op.kind.clone(), summary: op.summary(), data: manifest_operation_data(raw) });
        let checkpoint = changes.clone();
        let bounds_checkpoint = bounds;
        match ops::apply(base, &mut changes, &op) {
            Ok(outcome) => {
                diagnostics.extend(outcome.diagnostics);
                bounds = merge_bounds(bounds, outcome.bounds);
                allocations.extend(outcome.allocations);
                diagnostics.append(&mut changes.pending_diagnostics);
            }
            Err(error) => {
                changes = checkpoint;
                changes.pending_diagnostics.clear();
                bounds = bounds_checkpoint;
                let (blocker, diagnostic) = blocker_of(error, &op.id);
                blockers.push(blocker);
                diagnostics.push(diagnostic);
            }
        }
        parsed.push(op);
    }
    // A write never leaves a state id without a state (issue 182): close the holes this request made.
    if blockers.is_empty()
        && let Some(last) = operations.last().and_then(|raw| raw.get("id")).and_then(Value::as_str)
    {
        let mut requested: BTreeSet<i64> = BTreeSet::new();
        for raw in operations {
            if let Some(id) = raw.get("stateId").and_then(Value::as_f64) {
                requested.insert(id as i64);
            }
            if raw.get("kind").and_then(Value::as_str) == Some("renumber_map_entity")
                && raw.get("entity").and_then(Value::as_str) == Some("state")
                && let Some(to) = raw.get("toId").and_then(Value::as_f64)
            {
                requested.insert(to as i64);
            }
        }
        let closing = (|| -> Result<Vec<Diagnostic>, MapError> {
            let mut out = reassign_orphan_building_positions(base, &mut changes, last)?;
            out.extend(fill_state_building_positions(base, &mut changes, last)?);
            out.extend(close_state_id_holes(base, &mut changes, last, &requested)?);
            Ok(out)
        })();
        match closing {
            Ok(found) => diagnostics.extend(found),
            Err(error) => {
                let code = if error.code.is_empty() { "MAP_STATE_ID_GAP".to_string() } else { error.code.clone() };
                let details = match &error.details {
                    Value::Object(map) if !map.is_empty() => Some(map.clone()),
                    _ => None,
                };
                blockers.push(Blocker { code: code.clone(), message: error.message.clone(), operation_id: last.to_string(), details });
                let mut diagnostic = Diagnostic::new(code, Severity::Blocker, Category::Map, error.message);
                diagnostic.operation_id = Some(last.to_string());
                diagnostics.push(diagnostic);
            }
        }
    }
    // The tool's own later edits of world outputs must never read as hand edits at the next
    // create_world. The inventory refresh moves with the world packet; until then a workspace
    // that has an inventory is refused rather than left with a stale one.
    if base.files.iter().any(|f| f.root_kind == hoi4_core::files::RootKind::Mod && normalize_relative(&f.relative_path) == WORLD_OUTPUT_MANIFEST)
        && blockers.is_empty()
    {
        let last = operations.last().and_then(|raw| raw.get("id")).and_then(Value::as_str).unwrap_or_default();
        let (blocker, diagnostic) = blocker_of(not_ported("the world output inventory refresh"), last);
        blockers.push(blocker);
        diagnostics.push(diagnostic);
    }
    let finalized = changes.proposed();
    let final_index = index_with_proposed_changes(base, &finalized, &changes.replaced_roots)?;
    Ok(MapPlan {
        changes: finalized,
        diagnostics,
        blockers,
        allocations,
        expected_changed_bounds: bounds,
        final_index,
        operations: manifest,
        territory: Vec::new(),
        world_outputs: Vec::new(),
    })
}

/// `WORLD_OUTPUT_MANIFEST`.
pub const WORLD_OUTPUT_MANIFEST: &str = ".hoi4-agent-world.json";

/// `replaceDelimitedFields`: the given fields of a `;` row replaced, their spacing kept.
pub fn replace_delimited_fields(line: &str, replacements: &BTreeMap<usize, String>) -> Result<String, MapError> {
    let Some(&maximum) = replacements.keys().max() else { return Ok(line.to_string()) };
    let mut parts = String::new();
    let mut start = 0usize;
    for index in 0..=maximum {
        let delimiter = line[start.min(line.len())..].find(';').map(|at| start + at);
        if start > line.len() || (delimiter.is_none() && index < maximum) {
            return Err(MapError::plain("MAP_DELIMITED_FIELD_MISSING", format!("Delimited source row has no field {index}")));
        }
        let end = delimiter.unwrap_or(line.len());
        let field = &line[start..end];
        match replacements.get(&index) {
            None => parts.push_str(field),
            Some(value) => {
                let leading_len = field.len() - field.trim_start().len();
                let trailing_len = field.len() - field.trim_end().len();
                let (leading, trailing) = (&field[..leading_len], &field[field.len() - trailing_len..]);
                parts.push_str(leading);
                parts.push_str(value);
                parts.push_str(trailing);
            }
        }
        match delimiter {
            None => {
                start = line.len();
                break;
            }
            Some(at) => {
                parts.push(';');
                start = at + 1;
            }
        }
    }
    parts.push_str(&line[start.min(line.len())..]);
    Ok(parts)
}

/// `reassignOrphanBuildingPositions`: building positions of a removed state name the state that
/// now holds their province.
fn reassign_orphan_building_positions(base: &MapIndex, changes: &mut Changes, operation_id: &str) -> Result<Vec<Diagnostic>, MapError> {
    let before: BTreeSet<i64> = base.states.iter().map(|s| s.id).collect();
    let index = current_index(base, changes)?;
    let removed = |id: i64| before.contains(&id) && !index.has_state(id);
    let orphans: Vec<&BuildingPositionRecord> = index.building_positions.iter().filter(|r| removed(r.state_id)).collect();
    if orphans.is_empty() {
        return Ok(Vec::new());
    }
    let state_of = |record: &BuildingPositionRecord| -> Option<i64> {
        if let Some(&first) = as_id(record.adjacent_sea_province).and_then(|p| index.states_of(p).first()) {
            return Some(index.states[first].id);
        }
        index.raster.as_ref()?;
        let province = index.province_at(record.x, record.z)?;
        index.states_of(province).first().map(|&i| index.states[i].id)
    };
    let mut unplaced: Vec<Value> = Vec::new();
    let mut moved: Vec<Value> = Vec::new();
    let mut documents: Vec<usize> = Vec::new();
    for record in &orphans {
        if !documents.contains(&record.document) {
            documents.push(record.document);
        }
    }
    for document in documents {
        let file = file_by_display(&index, &index.documents[document].path)?;
        let table = TableSource::of(file)?;
        let mut replacements = Vec::new();
        for record in orphans.iter().filter(|r| r.document == document) {
            let target = state_of(record);
            let line = record.line.checked_sub(1).and_then(|at| table.document.lines.get(at));
            let (Some(target), Some(line)) = (target, line) else {
                unplaced.push(json!({ "line": record.line, "building": record.building, "stateId": record.state_id }));
                continue;
            };
            moved.push(json!({ "line": record.line, "building": record.building, "from": record.state_id, "to": target }));
            let text = String::from_utf16_lossy(table.document.line_text(line));
            let replaced = replace_delimited_fields(&text, &BTreeMap::from([(0, number_text(target as f64)?)]))?;
            replacements.push((line.start, line.end, replaced));
        }
        if !replacements.is_empty() {
            changes.add_text(&file.relative_path, table.apply(&replacements)?, operation_id);
        }
    }
    let mut out = Vec::new();
    if !moved.is_empty() {
        out.push(map_diagnostic(
            "MAP_BUILDING_POSITIONS_REASSIGNED",
            Severity::Info,
            format!("{} building position(s) named a state this write removed; each now names the state that holds its province", moved.len()),
            operation_id,
            json!({ "moves": moved.iter().take(200).collect::<Vec<_>>(), "moveCount": moved.len() }),
        ));
    }
    if !unplaced.is_empty() {
        out.push(map_diagnostic(
            "MAP_BUILDING_POSITION_STATE_MISSING",
            Severity::Warning,
            format!("{} building position(s) name a state this write removed, and no state holds their province; remove or move them", unplaced.len()),
            operation_id,
            json!({ "lines": unplaced.iter().take(200).collect::<Vec<_>>(), "lineCount": unplaced.len() }),
        ));
    }
    Ok(out)
}

fn province_key(provinces: &[i64]) -> String {
    let mut sorted = provinces.to_vec();
    sorted.sort_unstable();
    sorted.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// `fillStateBuildingPositions`: a state this request created or reshaped gets the building
/// positions of the types every land state had before.
fn fill_state_building_positions(base: &MapIndex, changes: &mut Changes, operation_id: &str) -> Result<Vec<Diagnostic>, MapError> {
    let types_of = |on: &MapIndex| -> BTreeMap<i64, BTreeSet<String>> {
        let mut by_state: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
        for record in &on.building_positions {
            by_state.entry(record.state_id).or_default().insert(record.building.clone());
        }
        by_state
    };
    let base_types = types_of(base);
    let land: Vec<_> = base.states.iter().filter(|s| !s.provinces.is_empty()).collect();
    let Some(first) = land.first() else { return Ok(Vec::new()) };
    // Insertion order of the first state's types, as the TypeScript Set keeps it.
    let mut first_types: Vec<String> = Vec::new();
    for record in base.building_positions.iter().filter(|r| r.state_id == first.id) {
        if !first_types.contains(&record.building) {
            first_types.push(record.building.clone());
        }
    }
    let required: Vec<String> = first_types.into_iter().filter(|b| land.iter().all(|s| base_types.get(&s.id).is_some_and(|t| t.contains(b)))).collect();
    if required.is_empty() {
        return Ok(Vec::new());
    }
    let before: BTreeMap<i64, String> = base.states.iter().map(|s| (s.id, province_key(&s.provinces))).collect();
    let index = current_index(base, changes)?;
    let types = types_of(&index);
    let mut touched: Vec<i64> = index
        .states
        .iter()
        .filter(|s| {
            !s.provinces.is_empty()
                && before.get(&s.id) != Some(&province_key(&s.provinces))
                && required.iter().any(|b| !types.get(&s.id).is_some_and(|t| t.contains(b)))
        })
        .map(|s| s.id)
        .collect();
    touched.sort_unstable();
    if touched.is_empty() {
        return Ok(Vec::new());
    }
    let Some(document) = index.building_positions.first().map(|r| r.document) else { return Ok(Vec::new()) };
    let request = crate::positions::PositionsRequest {
        positions: Some(vec![crate::positions::PositionKind::Buildings]),
        state_ids: Some(touched.clone()),
        mode: Some(crate::positions::PositionsMode::Missing),
        ..crate::positions::PositionsRequest::default()
    };
    let planned = match crate::positions::plan_map_positions(&index, &request) {
        Ok(planned) => planned,
        Err(error) => {
            return Ok(vec![map_diagnostic(
                "MAP_STATE_BUILDING_POSITIONS_UNAVAILABLE",
                Severity::Warning,
                format!(
                    "The building positions of the {} state(s) this request created or reshaped could not be filled in ({}); run regenerate_map_positions with positions [\"buildings\"] and mode \"missing\" for them",
                    touched.len(),
                    error.code
                ),
                operation_id,
                json!({ "reason": error.code, "stateIds": touched.iter().take(200).collect::<Vec<_>>() }),
            )]);
        }
    };
    let relative_path = file_by_display(&index, &index.documents[document].path)?.relative_path.clone();
    let current: Option<Vec<u8>> = match changes.content_of(&relative_path) {
        Some(content) => content.map(<[u8]>::to_vec),
        None => index.files.iter().find(|f| f.shadowed_by.is_none() && f.relative_path == relative_path).map(|f| f.bytes.clone()),
    };
    let Some(current) = current else { return Ok(Vec::new()) };
    let text = String::from_utf8_lossy(&current).into_owned();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let split = |s: &str| -> Vec<String> { s.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).trim().to_string()).collect() };
    let mut existing: BTreeSet<String> = split(&text).into_iter().collect();
    let touched_ids: BTreeSet<i64> = touched.iter().copied().collect();
    let mut added: Vec<String> = Vec::new();
    for file in planned.iter().filter(|f| f.relative_path == relative_path) {
        for trimmed in split(&String::from_utf8_lossy(&file.content)) {
            if trimmed.is_empty() || existing.contains(&trimmed) {
                continue;
            }
            let mut fields = trimmed.split(';');
            let state = fields.next().and_then(|s| s.trim().parse::<f64>().ok());
            let building = fields.next().unwrap_or("");
            if !state.is_some_and(|s| s.fract() == 0.0 && touched_ids.contains(&(s as i64))) || !required.iter().any(|b| b == building) {
                continue;
            }
            existing.insert(trimmed.clone());
            added.push(trimmed);
        }
    }
    if added.is_empty() {
        return Ok(Vec::new());
    }
    let separator = if text.is_empty() || text.ends_with('\n') { "" } else { newline };
    let tail = if text.ends_with('\n') { newline } else { "" };
    changes.add_text(&relative_path, format!("{text}{separator}{}{tail}", added.join(newline)).into_bytes(), operation_id);
    Ok(vec![map_diagnostic(
        "MAP_STATE_BUILDING_POSITIONS_ADDED",
        Severity::Info,
        format!("Added {} missing state building position line(s) for the {} state(s) this request created or reshaped", added.len(), touched.len()),
        operation_id,
        json!({ "lines": added.len(), "states": touched.len(), "stateIds": touched.iter().take(200).collect::<Vec<_>>(), "buildings": required }),
    )])
}

/// `idHoles`: the ids missing from 1 up to the highest.
pub fn id_holes(ids: impl IntoIterator<Item = i64>) -> Vec<i64> {
    let present: BTreeSet<i64> = ids.into_iter().collect();
    let highest = present.iter().copied().max().unwrap_or(0).max(0);
    (1..highest).filter(|id| !present.contains(id)).collect()
}

fn joined_ids(ids: &[i64], limit: usize) -> String {
    let shown: Vec<String> = ids.iter().take(limit).map(i64::to_string).collect();
    format!("{}{}", shown.join(", "), if ids.len() > limit { ", ..." } else { "" })
}

/// `closeStateIdHoles`: the highest states move into the holes a write makes, with their
/// references.
fn close_state_id_holes(base: &MapIndex, changes: &mut Changes, operation_id: &str, requested: &BTreeSet<i64>) -> Result<Vec<Diagnostic>, MapError> {
    let before: Vec<i64> = base.states.iter().map(|s| s.id).collect();
    let index = current_index(base, changes)?;
    let after: Vec<i64> = index.states.iter().map(|s| s.id).collect();
    let union: BTreeSet<i64> = before.iter().chain(after.iter()).copied().collect();
    if before.len() == after.len() && union.len() == before.len() {
        return Ok(Vec::new());
    }
    let existing: BTreeSet<i64> = id_holes(before.iter().copied()).into_iter().collect();
    let holes = id_holes(after.iter().copied());
    let created: Vec<i64> = holes.iter().copied().filter(|id| !existing.contains(id)).collect();
    let mut movable: Vec<i64> = after.iter().copied().filter(|id| !requested.contains(id)).collect();
    movable.sort_unstable_by(|a, b| b.cmp(a));
    let mut mapping: Vec<(i64, i64)> = Vec::new();
    let mut out = Vec::new();
    for &hole in &created {
        let Some(&highest) = movable.first() else { break };
        if highest < hole {
            break;
        }
        movable.remove(0);
        mapping.push((highest, hole));
    }
    if !mapping.is_empty() {
        if let Err(cause) = renumber_states(base, changes, &index, &mapping, operation_id, true, true) {
            let names: Vec<String> = created.iter().map(i64::to_string).collect();
            return Err(MapError::new(
                "MAP_STATE_ID_GAP",
                format!(
                    "The write would leave state ids {} without a state, which crashes the game, and moving the highest states into them failed: {}",
                    names.join(", "),
                    cause.message
                ),
                json!({ "holes": created, "cause": cause.code }),
            ));
        }
        out.push(map_diagnostic(
            "MAP_STATE_IDS_COMPACTED",
            Severity::Info,
            format!(
                "The write left {} state id(s) without a state; the highest states moved into them, with their references and localisation, so every id from 1 to the highest exists",
                mapping.len()
            ),
            operation_id,
            json!({
                "moves": mapping.iter().take(500).map(|&(from, to)| json!({ "from": from, "to": to })).collect::<Vec<_>>(),
                "moveCount": mapping.len(),
            }),
        ));
    }
    let remaining = if mapping.is_empty() { holes } else { id_holes(current_index(base, changes)?.states.iter().map(|s| s.id)) };
    let unclosed: Vec<i64> = remaining.iter().copied().filter(|id| !existing.contains(id)).collect();
    if !unclosed.is_empty() {
        return Err(MapError::new(
            "MAP_STATE_ID_GAP",
            format!(
                "The write would leave state ids {} without a state, which crashes the game; name the next free id instead, or renumber the states into the gap in the same request",
                joined_ids(&unclosed, 50)
            ),
            json!({ "holes": unclosed.iter().take(500).collect::<Vec<_>>(), "holeCount": unclosed.len() }),
        ));
    }
    if !remaining.is_empty() {
        out.push(map_diagnostic(
            "MAP_STATE_ID_GAP",
            Severity::Warning,
            format!(
                "State ids {} have no state; the game needs every id from 1 to the highest. Close each with renumber_map_entity (entity state, the highest id into the hole)",
                joined_ids(&remaining, 50)
            ),
            operation_id,
            json!({ "holes": remaining.iter().take(500).collect::<Vec<_>>(), "holeCount": remaining.len() }),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_delimited_fields_and_keeps_spacing() {
        let replaced = replace_delimited_fields(" 12 ;arms;1;2", &BTreeMap::from([(0, "7".to_string())])).unwrap();
        assert_eq!(replaced, " 7 ;arms;1;2");
        assert_eq!(replace_delimited_fields("1;2", &BTreeMap::from([(3, "x".to_string())])).unwrap_err().code, "MAP_DELIMITED_FIELD_MISSING");
        assert_eq!(replace_delimited_fields("1;2", &BTreeMap::from([(1, "x".to_string())])).unwrap(), "1;x");
    }

    #[test]
    fn finds_id_holes() {
        assert_eq!(id_holes([1, 4, 2]), [3]);
        assert!(id_holes([]).is_empty());
        let merged = merge_bounds(
            Some(ChangedBounds { min_x: 1, min_y: 2, max_x: 3, max_y: 4, count: 5 }),
            Some(ChangedBounds { min_x: 0, min_y: 3, max_x: 9, max_y: 4, count: 1 }),
        );
        assert_eq!(merged, Some(ChangedBounds { min_x: 0, min_y: 2, max_x: 9, max_y: 4, count: 6 }));
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    use hoi4_core::files::{RootKind, ScannedFile};

    fn file(relative: &str, text: &str, root: RootKind, load_order: u32) -> ScannedFile {
        let bytes = text.as_bytes().to_vec();
        let prefix = if root == RootKind::Mod { "mod" } else { "game" };
        ScannedFile {
            absolute_path: String::new(),
            display_path: format!("{prefix}:{relative}"),
            relative_path: relative.into(),
            root_kind: root,
            load_order,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: sha256_hex(&bytes),
            bytes,
            shadowed_by: None,
        }
    }

    fn index() -> MapIndex {
        let files = vec![
            file(
                "map/definition.csv",
                "0;0;0;0;land;false;unknown;0\n1;10;0;0;land;false;plains;1\n2;20;0;0;land;false;plains;1\n3;30;0;0;land;false;plains;1\n",
                RootKind::Game,
                0,
            ),
            file("map/supply_nodes.txt", "1 1\n", RootKind::Game, 0),
            file("map/strategicregions/1.txt", "strategic_region = {\n\tid = 1\n\tprovinces = { 1 2 3 }\n}\n", RootKind::Game, 0),
            file(
                "history/states/1.txt",
                "state = {\n\tid = 1\n\tname = \"STATE_1\"\n\tmanpower = 100\n\tstate_category = town\n\tprovinces = { 1 2 }\n\thistory = {\n\t\towner = AAA\n\t}\n}\n",
                RootKind::Mod,
                1,
            ),
            file(
                "history/states/2.txt",
                "state = {\n\tid = 2\n\tname = \"STATE_2\"\n\tmanpower = 50\n\tstate_category = town\n\tprovinces = { 3 }\n\thistory = {\n\t\towner = BBB\n\t\tadd_core_of = BBB\n\t}\n}\n",
                RootKind::Mod,
                1,
            ),
        ];
        MapIndex::build(files, crate::model::SourceRoots::default()).unwrap()
    }

    fn content<'a>(plan: &'a MapPlan, path: &str) -> Option<&'a str> {
        plan.changes.iter().find(|c| c.relative_path == path).and_then(|c| c.content.as_deref()).map(|b| std::str::from_utf8(b).unwrap())
    }

    #[test]
    fn plans_a_state_update_and_a_supply_node() {
        let base = index();
        let plan = plan_map_operations(
            &base,
            &[
                json!({ "id": "a", "kind": "update_state", "stateId": 1, "changes": { "manpower": 250, "owner": "CCC" } }),
                json!({ "id": "b", "kind": "add_supply_node", "level": 1, "provinceId": 2 }),
            ],
        )
        .unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert_eq!(
            content(&plan, "history/states/1.txt").unwrap(),
            "state = {\n\tid = 1\n\tname = \"STATE_1\"\n\tmanpower = 250\n\tstate_category = town\n\tprovinces = { 1 2 }\n\thistory = {\n\t\towner = CCC\n\t}\n}\n"
        );
        assert_eq!(content(&plan, "map/supply_nodes.txt").unwrap(), "1 1\n1 2\n");
        assert_eq!(plan.operations[0].summary, "update state");
        assert_eq!(plan.final_index.state(1).unwrap().manpower, 250.0);
    }

    #[test]
    fn rolls_back_a_failed_operation_and_reports_duplicates_and_unported_parts() {
        let base = index();
        let plan = plan_map_operations(
            &base,
            &[
                json!({ "id": "a", "kind": "update_state", "stateId": 9, "changes": {} }),
                json!({ "id": "a", "kind": "update_state", "stateId": 1, "changes": {} }),
                json!({ "id": "c", "kind": "assign_territory" }),
            ],
        )
        .unwrap();
        let codes: Vec<&str> = plan.blockers.iter().map(|b| b.code.as_str()).collect();
        assert_eq!(codes, ["MAP_STATE_NOT_FOUND", "MAP_OPERATION_ID_DUPLICATE", "MAP_TOOL_PART_NOT_PORTED"]);
        assert!(plan.changes.is_empty());
    }

    #[test]
    fn merges_states_and_closes_the_hole_it_would_leave() {
        let base = index();
        // Merging state 2 into 1 removes id 2, the highest, so no hole is left.
        let plan = plan_map_operations(&base, &[json!({ "id": "m", "kind": "merge_states", "sourceStateIds": [2], "targetStateId": 1 })]).unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        let merged = content(&plan, "history/states/1.txt").unwrap();
        assert!(merged.contains("manpower = 150") && merged.contains("add_core_of = BBB") && merged.contains("\t\t1 2 3\n"), "{merged}");
        assert!(plan.changes.iter().any(|c| c.relative_path == "history/states/2.txt" && c.content.is_none()));
        // Merging state 1 into 2 leaves id 1 empty below id 2: the highest state moves into it.
        let plan = plan_map_operations(&base, &[json!({ "id": "m", "kind": "merge_states", "sourceStateIds": [1], "targetStateId": 2 })]).unwrap();
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(plan.diagnostics.iter().any(|d| d.code == "MAP_STATE_IDS_COMPACTED"));
        assert_eq!(plan.final_index.states.iter().map(|s| s.id).collect::<Vec<_>>(), [1]);
    }
}
