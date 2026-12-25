//! Map operations of `hoi4.map_rewrite` (packet at5-map-write).
//!
//! Each operation applies to the index that holds every earlier change of the request and adds
//! its own changes to the plan ([`crate::write::changes::Changes`]); the plan
//! ([`crate::write::plan`]) runs them in order and turns a failure into a blocker. Ported from
//! `src/hoi4_agent_tools/map/operations.ts`, commit `b55a8aad`; each module names its functions.
//!
//! An operation kind whose port has not landed yet is refused with `MAP_TOOL_PART_NOT_PORTED`
//! (the same code `tool.map_inspect` uses), never planned with guessed behavior.

pub mod create_province;
pub mod localisation;
pub mod merge;
pub mod provinces;
pub mod references;
pub mod renumber;
pub mod split_state;
pub mod states;
pub mod tables;

use serde_json::{Value, json};

use crate::model::{MapError, MapIndex};
use crate::write::changes::Changes;

/// One operation of a request: its id, kind and the raw object as the caller sent it (already
/// checked against the tool's input schema).
#[derive(Clone, Debug)]
pub struct Op {
    pub id: String,
    pub kind: String,
    pub raw: Value,
}

impl Op {
    pub fn from_value(raw: &Value) -> Result<Op, MapError> {
        let id = raw.get("id").and_then(Value::as_str).ok_or_else(|| MapError::plain("MAP_OPERATION_INVALID", "Every map operation needs a string id"))?;
        let kind = raw.get("kind").and_then(Value::as_str).ok_or_else(|| MapError::plain("MAP_OPERATION_INVALID", format!("Operation {id} has no kind")))?;
        Ok(Op { id: id.to_string(), kind: kind.to_string(), raw: raw.clone() })
    }

    /// `operation.summary ?? operation.kind.replaceAll('_', ' ')`.
    pub fn summary(&self) -> String {
        self.raw.get("summary").and_then(Value::as_str).map_or_else(|| self.kind.replace('_', " "), str::to_string)
    }
}

/// The refusal of an operation part whose port has not landed.
pub fn not_ported(part: &str) -> MapError {
    MapError::new("MAP_TOOL_PART_NOT_PORTED", format!("The engine does not plan {part} yet (Agent Tools 5.0.0 port in progress)"), json!({ "part": part }))
}

pub fn field_str(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn field_f64(raw: &Value, key: &str) -> Option<f64> {
    raw.get(key).and_then(Value::as_f64)
}

/// A required number of the operation.
pub fn req_f64(op: &Op, key: &str) -> Result<f64, MapError> {
    field_f64(&op.raw, key).ok_or_else(|| MapError::plain("MAP_OPERATION_INVALID", format!("Operation {} needs a number {key}", op.id)))
}

/// A list of integer ids; a non-integral entry is kept as a value no province has.
pub fn int_list(value: Option<&Value>) -> Vec<i64> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| v.as_f64().filter(|f| f.fract() == 0.0).map_or(i64::MIN, |f| f as i64)).collect())
        .unwrap_or_default()
}

/// What an operation adds to the plan besides its changes.
#[derive(Default)]
pub struct Outcome {
    pub diagnostics: Vec<hoi4_core::diagnostics::Diagnostic>,
    pub bounds: Option<crate::write::plan::ChangedBounds>,
    pub allocations: Vec<Value>,
}

/// Applies one operation to `base` with the request's earlier `changes`.
pub fn apply(base: &MapIndex, changes: &mut Changes, op: &Op) -> Result<Outcome, MapError> {
    use crate::write::changes::current_index;
    let mut outcome = Outcome::default();
    match op.kind.as_str() {
        "split_state" | "create_state" => {
            let index = current_index(base, changes)?;
            split_state::apply_split_state(&index, changes, &mut outcome.allocations, op)?;
        }
        "update_state" => {
            let index = current_index(base, changes)?;
            let state = req_f64(op, "stateId")? as i64;
            states::update_state_against(&index, changes, state, op.raw.get("changes").unwrap_or(&Value::Null), &op.id)?;
        }
        "update_states" => {
            let index = current_index(base, changes)?;
            states::apply_update_states(&index, changes, op)?;
        }
        "move_state_provinces" => {
            let index = current_index(base, changes)?;
            states::apply_move_state_provinces(&index, changes, op)?;
        }
        "merge_states" => {
            let index = current_index(base, changes)?;
            states::apply_merge_states(&index, changes, op)?;
        }
        "move_region_provinces" => {
            let index = current_index(base, changes)?;
            states::apply_move_regions(&index, changes, op)?;
        }
        "update_entity_locator" => {
            let index = current_index(base, changes)?;
            tables::apply_entity_locator(&index, changes, op)?;
        }
        "add_adjacency"
        | "remove_adjacency"
        | "add_supply_node"
        | "remove_supply_node"
        | "add_railway"
        | "remove_railway"
        | "upsert_building_position"
        | "remove_building_position"
        | "upsert_unit_position"
        | "remove_unit_position"
        | "upsert_weather_position"
        | "remove_weather_position" => {
            let index = current_index(base, changes)?;
            tables::apply_table_operation(&index, changes, op)?;
        }
        "regenerate_map_positions" => {
            let index = current_index(base, changes)?;
            let request: crate::positions::PositionsRequest = serde_json::from_value(op.raw.clone())
                .map_err(|e| MapError::plain("MAP_OPERATION_INVALID", format!("invalid regenerate_map_positions: {e}")))?;
            for file in crate::positions::plan_map_positions(&index, &request)? {
                changes.add_text(&file.relative_path, file.content, &op.id);
            }
        }
        "rebuild_supply" => {
            let index = current_index(base, changes)?;
            let state_ids = op.raw.get("stateIds").map(|v| int_list(Some(v)));
            let mode = match field_str(&op.raw, "mode").as_deref() {
                None => None,
                Some("connect") => Some(crate::supply::SupplyMode::Connect),
                Some("replace") => Some(crate::supply::SupplyMode::Replace),
                Some(other) => return Err(MapError::plain("MAP_OPERATION_INVALID", format!("unknown rebuild_supply mode {other}"))),
            };
            let request = crate::supply::SupplyRequest {
                state_ids: state_ids.as_deref(),
                mode,
                railway_level: field_f64(&op.raw, "railwayLevel"),
                capital_railway_level: field_f64(&op.raw, "capitalRailwayLevel"),
                ..crate::supply::SupplyRequest::default()
            };
            for file in crate::supply::plan_supply_rebuild(&index, &request)? {
                changes.add_text(&file.relative_path, file.content, &op.id);
            }
        }
        "update_province_definition" => {
            outcome.bounds = provinces::apply_update_province_definition(base, changes, op)?;
        }
        "add_normal_adjacency" | "remove_normal_adjacency" => {
            outcome.bounds = provinces::apply_normal_adjacency(base, changes, op)?;
        }
        "remap_map_references" => {
            references::apply_remap_map_references(base, changes, op)?;
        }
        "merge_provinces" | "remove_province" => {
            outcome.bounds = merge::apply_merge_provinces(base, changes, op)?;
        }
        "renumber_map_entity" => {
            renumber::apply_renumber_map_entity(base, changes, op)?;
        }
        "split_province" | "create_province" => {
            outcome.bounds = create_province::apply_split_province(base, changes, &mut outcome.allocations, op)?;
        }
        "create_world" | "add_landmass" | "record_world_outputs" | "assign_territory" | "repartition_states" => {
            return Err(not_ported(&op.kind));
        }
        other => return Err(MapError::new("MAP_OPERATION_INVALID", format!("Unknown map operation kind {other}"), json!({ "kind": other }))),
    }
    Ok(outcome)
}
