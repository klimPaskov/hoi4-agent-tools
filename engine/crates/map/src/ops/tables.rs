//! Row edits of the line tables: adjacencies, supply nodes, railways, building, unit and weather
//! positions, and the entity locator position.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`handleSimpleOperation`,
//! `formatAdjacency`, `appendBeforeSentinel`, `deleteLines`, `replaceLine`, `appendLine`,
//! `occurrence`, `buildingPositionLine`, `unitPositionLine`, `weatherPositionLine`,
//! `uniqueConsecutive`, `applyEntityLocator`), commit `b55a8aad`.

use serde_json::Value;

use super::{Op, field_str, req_f64};
use crate::landmass::text::number_text;
use crate::model::{MapError, MapIndex};
use crate::parse::text::{js_number, js_trim};
use crate::write::changes::{Changes, file_by_display, find_active_file};
use crate::write::source::{Replacement, ScriptSource, TableSource};
use crate::write::state::{assignments_of, block_value};

fn table_of_document(index: &MapIndex, document: usize) -> Result<TableSource, MapError> {
    let path = &index.documents[document].path;
    TableSource::of(file_by_display(index, path)?)
}

/// `appendBeforeSentinel`: a row before the first `-1;` terminator row, or at the end.
pub fn append_before_sentinel(table: &TableSource, text: &str) -> Result<Vec<u8>, MapError> {
    let sentinel = table.document.lines.iter().find(|line| {
        let trimmed = js_trim(table.document.line_text(line));
        trimmed.starts_with(&[u16::from(b'-'), u16::from(b'1'), u16::from(b';')])
    });
    let offset = sentinel.map_or(table.text_len(), |line| line.start);
    let prefix = if table.ends_with_break(offset) { "" } else { table.newline };
    table.apply(&[(offset, offset, format!("{prefix}{text}{}", table.newline))])
}

/// `deleteLines`: the rows of the given one-based line numbers, with their line breaks.
pub fn delete_lines(table: &TableSource, line_numbers: &[usize]) -> Result<Vec<u8>, MapError> {
    let ranges: Vec<(usize, usize, String)> =
        table.document.lines.iter().filter(|line| line_numbers.contains(&(line.index + 1))).map(|line| (line.start, line.full_end, String::new())).collect();
    table.apply(&ranges)
}

/// `replaceLine`.
pub fn replace_line(table: &TableSource, line_number: usize, text: &str) -> Result<Vec<u8>, MapError> {
    let line = line_number
        .checked_sub(1)
        .and_then(|at| table.document.lines.get(at))
        .ok_or_else(|| MapError::plain("MAP_POSITION_ROW_MISSING", format!("Map row {line_number} does not exist")))?;
    table.apply(&[(line.start, line.end, text.to_string())])
}

/// `appendLine`.
pub fn append_line(table: &TableSource, text: &str) -> Result<Vec<u8>, MapError> {
    let end = table.text_len();
    let prefix = if table.ends_with_break(end) { "" } else { table.newline };
    table.apply(&[(end, end, format!("{prefix}{text}{}", table.newline))])
}

/// A JavaScript array element in `join`: `undefined` and `null` are empty, numbers print as
/// JavaScript prints them.
fn joined(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Number(n)) => n.as_f64().map_or_else(String::new, js_number),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => other.to_string(),
    }
}

/// A value of a position row: a number through `numberText`, a string as it is.
fn number_or_text(value: Option<&Value>) -> Result<String, MapError> {
    match value {
        Some(Value::Number(n)) => number_text(n.as_f64().unwrap_or(f64::NAN)),
        other => Ok(joined(other)),
    }
}

fn numbers(value: Option<&Value>) -> Result<String, MapError> {
    match value {
        Some(Value::Number(n)) => number_text(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => Ok(s.clone()),
        _ => number_text(f64::NAN),
    }
}

/// `formatAdjacency`.
pub fn format_adjacency(adjacency: &Value) -> Result<String, MapError> {
    let get = |key: &str| adjacency.get(key);
    Ok([
        joined(get("from")),
        joined(get("to")),
        joined(get("type")),
        joined(get("through")),
        numbers(get("startX"))?,
        numbers(get("startY"))?,
        numbers(get("stopX"))?,
        numbers(get("stopY"))?,
        joined(get("rule")),
        joined(get("comment")),
    ]
    .join(";"))
}

/// `buildingPositionLine`.
pub fn building_position_line(value: &Value) -> Result<String, MapError> {
    let parts = ["stateId", "building", "x", "y", "z", "rotation", "adjacentSeaProvince"]
        .iter()
        .map(|key| number_or_text(value.get(*key)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(parts.join(";"))
}

fn unit_position_line(value: &Value) -> Result<String, MapError> {
    let parts = ["provinceId", "type", "x", "y", "z", "rotation", "offset"].iter().map(|key| numbers(value.get(*key))).collect::<Result<Vec<_>, _>>()?;
    Ok(parts.join(";"))
}

fn weather_position_line(value: &Value) -> Result<String, MapError> {
    let mut parts = ["strategicRegionId", "x", "y", "z"].iter().map(|key| numbers(value.get(*key))).collect::<Result<Vec<_>, _>>()?;
    parts.push(joined(value.get("size")));
    Ok(parts.join(";"))
}

fn unique_consecutive(values: &[f64]) -> Vec<f64> {
    let mut out: Vec<f64> = Vec::new();
    for &value in values {
        if out.last() != Some(&value) {
            out.push(value);
        }
    }
    out
}

fn occurrence_index(op: &Op) -> Result<usize, MapError> {
    let selected = op.raw.get("match").and_then(|m| m.get("occurrence")).and_then(Value::as_f64).unwrap_or(0.0);
    Ok(if selected >= 0.0 && selected.fract() == 0.0 { selected as usize } else { usize::MAX })
}

fn match_field<'a>(op: &'a Op, key: &str) -> Option<&'a Value> {
    op.raw.get("match").and_then(|m| m.get(key))
}

/// `handleSimpleOperation`.
pub fn apply_table_operation(index: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    let id = op.id.as_str();
    match op.kind.as_str() {
        "add_adjacency" => {
            let file = index
                .adjacency_file
                .map(|f| index.file(f))
                .ok_or_else(|| MapError::plain("MAP_ADJACENCY_FILE_MISSING", "The default.map adjacency file is missing"))?;
            let table = TableSource::of(file)?;
            let row = format_adjacency(op.raw.get("adjacency").unwrap_or(&Value::Null))?;
            changes.add_text(&file.relative_path, append_before_sentinel(&table, &row)?, id);
        }
        "remove_adjacency" => {
            let (from, to) = (req_f64(op, "from")?, req_f64(op, "to")?);
            let kind = field_str(&op.raw, "type");
            let matching: Vec<_> = index
                .adjacencies
                .iter()
                .filter(|a| ((a.from == from && a.to == to) || (a.from == to && a.to == from)) && kind.as_ref().is_none_or(|k| &a.kind == k))
                .collect();
            let first = matching.first().ok_or_else(|| MapError::plain("MAP_ADJACENCY_NOT_FOUND", "No matching adjacency exists"))?;
            let table = table_of_document(index, first.document)?;
            let lines: Vec<usize> = matching.iter().filter(|a| a.document == first.document).map(|a| a.line).collect();
            changes.add_text(&table.relative_path, delete_lines(&table, &lines)?, id);
        }
        "add_supply_node" => {
            let file = index
                .supply_node_file
                .map(|f| index.file(f))
                .ok_or_else(|| MapError::plain("MAP_SUPPLY_NODE_FILE_MISSING", "The default.map supply-node file is missing"))?;
            let table = TableSource::of(file)?;
            let row = format!("{} {}", joined(op.raw.get("level")), joined(op.raw.get("provinceId")));
            changes.add_text(&file.relative_path, append_line(&table, &row)?, id);
        }
        "remove_supply_node" => {
            let province = req_f64(op, "provinceId")?;
            let matching: Vec<_> = index.supply_nodes.iter().filter(|n| n.province_id as f64 == province).collect();
            let first = matching.first().ok_or_else(|| MapError::plain("MAP_SUPPLY_NODE_NOT_FOUND", "No matching supply node exists"))?;
            let table = table_of_document(index, first.document)?;
            let lines: Vec<usize> = matching.iter().filter(|n| n.document == first.document).map(|n| n.line).collect();
            changes.add_text(&table.relative_path, delete_lines(&table, &lines)?, id);
        }
        "add_railway" => {
            let file = index
                .railway_file
                .map(|f| index.file(f))
                .ok_or_else(|| MapError::plain("MAP_RAILWAY_FILE_MISSING", "The default.map railway file is missing"))?;
            let table = TableSource::of(file)?;
            let provinces: Vec<f64> =
                op.raw.get("provinces").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
            let provinces = unique_consecutive(&provinces);
            let list: Vec<String> = provinces.iter().map(|p| js_number(*p)).collect();
            let row = format!("{} {} {}", joined(op.raw.get("level")), provinces.len(), list.join(" "));
            changes.add_text(&file.relative_path, append_line(&table, &row)?, id);
        }
        "remove_railway" => {
            let at = req_f64(op, "index")?;
            let railway = (at >= 0.0 && at.fract() == 0.0)
                .then(|| index.railways.get(at as usize))
                .flatten()
                .ok_or_else(|| MapError::plain("MAP_RAILWAY_NOT_FOUND", format!("Railway index {} does not exist", js_number(at))))?;
            let table = table_of_document(index, railway.document)?;
            changes.add_text(&table.relative_path, delete_lines(&table, &[railway.line])?, id);
        }
        "upsert_building_position" | "remove_building_position" => {
            let state = match_field(op, "stateId").and_then(Value::as_f64);
            let building = match_field(op, "building").and_then(Value::as_str);
            let record = index
                .building_positions
                .iter()
                .filter(|r| Some(r.state_id as f64) == state && Some(r.building.as_str()) == building)
                .nth(occurrence_index(op)?);
            let table = match record {
                Some(r) => table_of_document(index, r.document)?,
                None => TableSource::of(find_active_file(index, "map/buildings.txt")?)?,
            };
            let content = match (op.kind.as_str(), record) {
                ("remove_building_position", None) => return Err(MapError::plain("MAP_BUILDING_POSITION_NOT_FOUND", "Building position does not exist")),
                ("remove_building_position", Some(r)) => delete_lines(&table, &[r.line])?,
                (_, None) => append_line(&table, &building_position_line(op.raw.get("value").unwrap_or(&Value::Null))?)?,
                (_, Some(r)) => replace_line(&table, r.line, &building_position_line(op.raw.get("value").unwrap_or(&Value::Null))?)?,
            };
            changes.add_text(&table.relative_path, content, id);
        }
        "upsert_unit_position" | "remove_unit_position" => {
            let province = match_field(op, "provinceId").and_then(Value::as_f64);
            let kind = match_field(op, "type").and_then(Value::as_f64);
            let record = index.unit_positions.iter().filter(|r| Some(r.province_id) == province && Some(r.kind) == kind).nth(occurrence_index(op)?);
            let table = match record {
                Some(r) => table_of_document(index, r.document)?,
                None => TableSource::of(find_active_file(index, "map/unitstacks.txt")?)?,
            };
            let content = match (op.kind.as_str(), record) {
                ("remove_unit_position", None) => return Err(MapError::plain("MAP_UNIT_POSITION_NOT_FOUND", "Unit position does not exist")),
                ("remove_unit_position", Some(r)) => delete_lines(&table, &[r.line])?,
                (_, None) => append_line(&table, &unit_position_line(op.raw.get("value").unwrap_or(&Value::Null))?)?,
                (_, Some(r)) => replace_line(&table, r.line, &unit_position_line(op.raw.get("value").unwrap_or(&Value::Null))?)?,
            };
            changes.add_text(&table.relative_path, content, id);
        }
        "upsert_weather_position" | "remove_weather_position" => {
            let region = match_field(op, "strategicRegionId").and_then(Value::as_f64);
            let size = match_field(op, "size").and_then(Value::as_str);
            let record = index
                .weather_positions
                .iter()
                .filter(|r| Some(r.strategic_region_id as f64) == region && Some(r.size.as_str()) == size)
                .nth(occurrence_index(op)?);
            let table = match record {
                Some(r) => table_of_document(index, r.document)?,
                None => TableSource::of(find_active_file(index, "map/weatherpositions.txt")?)?,
            };
            let content = match (op.kind.as_str(), record) {
                ("remove_weather_position", None) => return Err(MapError::plain("MAP_WEATHER_POSITION_NOT_FOUND", "Weather position does not exist")),
                ("remove_weather_position", Some(r)) => delete_lines(&table, &[r.line])?,
                (_, None) => append_line(&table, &weather_position_line(op.raw.get("value").unwrap_or(&Value::Null))?)?,
                (_, Some(r)) => replace_line(&table, r.line, &weather_position_line(op.raw.get("value").unwrap_or(&Value::Null))?)?,
            };
            changes.add_text(&table.relative_path, content, id);
        }
        other => return Err(MapError::plain("MAP_OPERATION_FAILED", format!("{other} is not a table operation"))),
    }
    Ok(())
}

/// `applyEntityLocator`: the position of one locator, every other byte of its file kept.
pub fn apply_entity_locator(index: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    let entity = field_str(&op.raw, "entity").unwrap_or_default();
    let name = field_str(&op.raw, "name").unwrap_or_default();
    let matching: Vec<_> = index.entity_locators.iter().filter(|l| l.entity == entity && l.name == name).collect();
    if matching.len() != 1 {
        return Err(MapError::plain("MAP_ENTITY_LOCATOR_AMBIGUOUS", format!("Entity locator {entity}:{name} must resolve exactly once")));
    }
    let position: Vec<f64> =
        op.raw.get("position").and_then(Value::as_array).map(|a| a.iter().map(|v| v.as_f64().unwrap_or(f64::NAN)).collect()).unwrap_or_default();
    let rendered = format!("{{ {} }}", position.iter().map(|v| number_text(*v)).collect::<Result<Vec<_>, _>>()?.join(" "));
    let file = file_by_display(index, &matching[0].path)?;
    let source = ScriptSource::of(file);
    let document = hoi4_engine::symbol_index::reader::parse_clausewitz(&source.text, source.bytes.len(), false);
    let mut span = None;
    'search: for entity_assignment in assignments_of(&document.root, "entity") {
        let Some(entity_block) = block_value(entity_assignment) else { continue };
        if entity_block.first_scalar("name").map(|s| s.value.as_ref()) != Some(entity.as_str()) {
            continue;
        }
        for locator in assignments_of(entity_block, "locator") {
            let Some(locator_block) = block_value(locator) else { continue };
            if locator_block.first_scalar("name").map(|s| s.value.as_ref()) != Some(name.as_str()) || locator_block.child_blocks("position").next().is_none() {
                continue;
            }
            let assignment = assignments_of(locator_block, "position")
                .next()
                .ok_or_else(|| MapError::plain("MAP_ENTITY_LOCATOR_MALFORMED", "Entity locator position assignment is missing"))?;
            let value_start = match &assignment.value {
                hoi4_engine::symbol_index::reader::Value::Scalar(s) => s.start,
                hoi4_engine::symbol_index::reader::Value::Block(b) => b.start,
            };
            span = Some((value_start as usize, assignment.end() as usize));
            break 'search;
        }
    }
    let (start, end) = span.ok_or_else(|| MapError::plain("MAP_ENTITY_LOCATOR_MALFORMED", "Entity locator position assignment is missing"))?;
    let bytes = source.apply(&[Replacement::new(start, end, rendered)])?;
    changes.add_text(&file.relative_path, bytes, &op.id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoi4_core::files::{RootKind, ScannedFile};

    fn table(text: &str) -> TableSource {
        let bytes = text.as_bytes().to_vec();
        TableSource::of(&ScannedFile {
            absolute_path: String::new(),
            display_path: "mod:map/adjacencies.csv".into(),
            relative_path: "map/adjacencies.csv".into(),
            root_kind: RootKind::Mod,
            load_order: 1,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: String::new(),
            bytes,
            shadowed_by: None,
        })
        .unwrap()
    }

    #[test]
    fn appends_before_the_terminator_and_at_the_end() {
        let t = table("From;To\r\n1;2\r\n -1;-1;\r\n");
        assert_eq!(append_before_sentinel(&t, "3;4").unwrap(), b"From;To\r\n1;2\r\n3;4\r\n -1;-1;\r\n");
        let t = table("1 2");
        assert_eq!(append_line(&t, "3 4").unwrap(), b"1 2\n3 4\n");
        assert_eq!(delete_lines(&table("a\nb\nc\n"), &[2]).unwrap(), b"a\nc\n");
        assert_eq!(replace_line(&table("a\nb\n"), 2, "x").unwrap(), b"a\nx\n");
        assert_eq!(replace_line(&table("a\n"), 3, "x").unwrap_err().code, "MAP_POSITION_ROW_MISSING");
    }

    #[test]
    fn formats_rows_like_the_typescript() {
        let adjacency = serde_json::json!({ "from": 1, "to": 2, "type": "sea", "through": 3, "startX": 1.5, "startY": -1, "stopX": 0.1234567, "stopY": -1, "rule": "", "comment": "x" });
        assert_eq!(format_adjacency(&adjacency).unwrap(), "1;2;sea;3;1.5;-1;0.123457;-1;;x");
        let building = serde_json::json!({ "stateId": 5, "building": "arms_factory", "x": 1.25, "y": 2, "z": 3, "rotation": 0, "adjacentSeaProvince": 0 });
        assert_eq!(building_position_line(&building).unwrap(), "5;arms_factory;1.25;2;3;0;0");
        assert_eq!(unique_consecutive(&[1.0, 1.0, 2.0, 1.0]), [1.0, 2.0, 1.0]);
    }
}
