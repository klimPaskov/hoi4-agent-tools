//! State and strategic-region membership edits: `update_state`, `update_states`,
//! `move_state_provinces`, `merge_states` and `move_region_provinces`.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`requireMovePolicy`,
//! `requireMergeStatePolicy`, `samePolicy`, `splitScalar`, `splitMap`, `provincePixelTotal`,
//! `regionMembershipId`, `remapBuildingPositionStates`, `exactNumericMap`, `updateStateAgainst`,
//! `applyUpdateState`, `applyUpdateStates`, `applyMoveStateProvinces`, `addMaps`,
//! `applyMergeStates`, `applyMoveRegions`), commit `b55a8aad`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::tables::building_position_line;
use super::{Op, field_str, int_list, not_ported, req_f64};
use crate::model::{MapError, MapIndex};
use crate::parse::records::{StateRecord, StrategicRegionRecord, derived_state_capital};
use crate::parse::text::{js_number, parse_map_date};
use crate::write::changes::{Changes, file_by_display, removal_content};
use crate::write::source::{Replacement, ScriptSource, TableSource, line_indent};
use crate::write::state::{
    PatchFields, StateData, assignments_of, block_close, block_value, clone_state, commit_region, commit_state, is_level_state_building, unique_sorted,
    unique_strings, utf16_offset, with_top_block,
};

/// `jsRound`: `Math.round`, halves towards positive infinity.
pub fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// `samePolicy`.
pub fn same_policy(actual: Option<&Value>, expected: &[(&str, &str)]) -> bool {
    let Some(Value::Object(object)) = actual else { return false };
    expected.iter().all(|(key, value)| object.get(*key).and_then(Value::as_str) == Some(*value))
}

/// The state with an id (`statesById`, the first one).
pub fn state_by_id(index: &MapIndex, id: i64) -> Option<&StateRecord> {
    index.state(id)
}

/// The region with an id (`regionsById`, the first one).
pub fn region_by_id(index: &MapIndex, id: i64) -> Option<&StrategicRegionRecord> {
    index.regions.iter().find(|r| r.id == id)
}

/// `regionForProvince`: one entry per listing of the province.
pub fn regions_for(index: &MapIndex, province: i64) -> Vec<&StrategicRegionRecord> {
    index.regions.iter().flat_map(|r| r.provinces.iter().filter(move |&&p| p == province).map(move |_| r)).collect()
}

/// `regionMembershipId`.
pub fn region_membership_id(index: &MapIndex, province: i64) -> Result<i64, MapError> {
    let regions = regions_for(index, province);
    if regions.len() != 1 {
        return Err(MapError::plain("MAP_REGION_MEMBERSHIP_AMBIGUOUS", format!("Province {province} must have exactly one strategic region")));
    }
    Ok(regions[0].id)
}

/// `provincePixelTotal`.
pub fn province_pixel_total(index: &MapIndex, provinces: &[i64]) -> f64 {
    provinces.iter().map(|&id| index.raster.as_ref().and_then(|r| r.geometry(id)).map_or(0.0, |g| g.count as f64)).sum()
}

/// `splitScalar` with the proportional policy.
pub fn split_scalar_proportional(total: f64, ratio: f64) -> (f64, f64) {
    let destination = js_round(total * ratio);
    (total - destination, destination)
}

/// `splitMap` with the proportional policy; a level stays whole in both parts.
pub fn split_map_proportional(total: &BTreeMap<String, f64>, ratio: f64, is_level: impl Fn(&str) -> bool) -> (BTreeMap<String, f64>, BTreeMap<String, f64>) {
    let mut source = BTreeMap::new();
    let mut destination = BTreeMap::new();
    for (key, &value) in total {
        if is_level(key) {
            source.insert(key.clone(), value);
            destination.insert(key.clone(), value);
            continue;
        }
        let moved = if value.fract() == 0.0 { js_round(value * ratio) } else { js_round(value * ratio * 100.0) / 100.0 };
        let kept = js_round((value - moved) * 100.0) / 100.0;
        if kept != 0.0 {
            source.insert(key.clone(), kept);
        }
        if moved != 0.0 {
            destination.insert(key.clone(), moved);
        }
    }
    (source, destination)
}

fn add_maps(target: &mut BTreeMap<String, f64>, source: &BTreeMap<String, f64>) {
    for (key, value) in source {
        *target.entry(key.clone()).or_insert(0.0) += value;
    }
}

/// `remapBuildingPositionStates`: building positions over moved provinces name the target state.
pub fn remap_building_position_states(
    index: &MapIndex,
    changes: &mut Changes,
    provinces: &BTreeSet<i64>,
    target_state: i64,
    operation_id: &str,
) -> Result<(), MapError> {
    let mut documents: Vec<usize> = Vec::new();
    for record in &index.building_positions {
        if !documents.contains(&record.document) {
            documents.push(record.document);
        }
    }
    for document in documents {
        let file = file_by_display(index, &index.documents[document].path)?;
        let table = TableSource::of(file)?;
        let mut replacements = Vec::new();
        for record in index.building_positions.iter().filter(|r| r.document == document && r.state_id != target_state) {
            let Some(province) = index.province_at(record.x, record.z) else { continue };
            if !provinces.contains(&province) {
                continue;
            }
            let Some(line) = table.document.lines.get(record.line - 1) else { continue };
            let value = json!({
                "stateId": target_state, "building": record.building, "x": record.x, "y": record.y, "z": record.z,
                "rotation": record.rotation, "adjacentSeaProvince": record.adjacent_sea_province,
            });
            replacements.push((line.start, line.end, building_position_line(&value)?));
        }
        if !replacements.is_empty() {
            changes.add_text(&file.relative_path, table.apply(&replacements)?, operation_id);
        }
    }
    Ok(())
}

fn exact_numeric_map(values: &Map<String, Value>, label: &str) -> Result<BTreeMap<String, f64>, MapError> {
    let mut out = BTreeMap::new();
    for (key, value) in values {
        let number = value.as_f64().unwrap_or(f64::NAN);
        if key.is_empty() || !number.is_finite() || number < 0.0 {
            let shown = if key.is_empty() { "<empty>" } else { key };
            return Err(MapError::plain("MAP_STATE_VALUE_INVALID", format!("{label}.{shown} must be nonnegative and finite")));
        }
        out.insert(key.clone(), number);
    }
    Ok(out)
}

fn tags(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// `updateStateAgainst`: one state update against an index that holds every earlier change.
pub fn update_state_against(index: &MapIndex, changes: &mut Changes, state_id: i64, values: &Value, operation_id: &str) -> Result<(), MapError> {
    let state = state_by_id(index, state_id).ok_or_else(|| MapError::plain("MAP_STATE_NOT_FOUND", format!("State {state_id} does not exist")))?;
    let mut desired = clone_state(state);
    let mut fields = PatchFields::default();
    let get = |key: &str| values.get(key);
    if let Some(capital) = get("capital") {
        let Some(points) = get("victoryPoints") else {
            return Err(MapError::plain(
                "MAP_STATE_CAPITAL_ASSERTION_REQUIRES_VICTORY_POINTS",
                "A derived state-capital assertion requires an exact victoryPoints payload",
            ));
        };
        let parsed: Vec<crate::parse::records::VictoryPoint> = points
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|p| crate::parse::records::VictoryPoint {
                        province_id: p.get("provinceId").and_then(Value::as_f64).unwrap_or(f64::NAN) as i64,
                        value: p.get("value").and_then(Value::as_f64).unwrap_or(f64::NAN),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let derived = derived_state_capital(&parsed);
        if capital.as_f64().map(|c| c as i64) != derived {
            return Err(MapError::new(
                "MAP_STATE_CAPITAL_ASSERTION_MISMATCH",
                "The asserted state capital must be the highest victory point, using the lowest province ID on ties",
                json!({ "asserted": capital, "derived": derived }),
            ));
        }
    }
    if let Some(manpower) = get("manpower") {
        let manpower = manpower.as_f64().unwrap_or(f64::NAN);
        if !manpower.is_finite() || manpower < 0.0 {
            return Err(MapError::plain("MAP_STATE_MANPOWER_INVALID", "State manpower must be nonnegative and finite"));
        }
        desired.manpower = manpower;
        fields.manpower = true;
    }
    if let Some(category) = get("category").and_then(Value::as_str) {
        if category.trim().is_empty() {
            return Err(MapError::plain("MAP_STATE_CATEGORY_INVALID", "State category cannot be empty"));
        }
        desired.category = category.to_string();
        fields.category = true;
    }
    if let Some(Value::Object(resources)) = get("resources") {
        desired.resources = exact_numeric_map(resources, "resources")?;
        fields.resources = true;
    }
    if let Some(owner) = get("owner") {
        desired.owner = owner.as_str().map(str::to_string);
        fields.owner = true;
    }
    if let Some(controller) = get("controller") {
        desired.controller = controller.as_str().map(str::to_string);
        fields.controller = true;
    }
    if let Some(cores) = get("cores") {
        desired.cores = unique_strings(&tags(cores));
        fields.cores = true;
    }
    if let Some(claims) = get("claims") {
        desired.claims = unique_strings(&tags(claims));
        fields.claims = true;
    }
    if let Some(points) = get("victoryPoints") {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for point in points.as_array().into_iter().flatten() {
            let province = point.get("provinceId").and_then(Value::as_f64).unwrap_or(f64::NAN);
            let value = point.get("value").and_then(Value::as_f64).unwrap_or(f64::NAN);
            let id = province as i64;
            if province.fract() != 0.0 || !state.provinces.contains(&id) || seen.contains(&id) || !value.is_finite() || value < 0.0 {
                return Err(MapError::plain("MAP_STATE_VICTORY_POINT_INVALID", "Victory points require unique member provinces and nonnegative finite values"));
            }
            seen.insert(id);
            out.push((id, value));
        }
        desired.victory_points = out;
        fields.victory_points = true;
    }
    if let Some(Value::Object(buildings)) = get("stateBuildings") {
        desired.state_buildings = exact_numeric_map(buildings, "stateBuildings")?;
        fields.buildings = true;
    }
    if let Some(Value::Object(per_province)) = get("provinceBuildings") {
        let mut out = BTreeMap::new();
        for (raw, buildings) in per_province {
            if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
                return Err(MapError::plain("MAP_STATE_BUILDING_PROVINCE_INVALID", format!("Invalid province key {raw}")));
            }
            let province: f64 = raw.parse().unwrap_or(f64::INFINITY);
            let id = province as i64;
            if province > 2_147_483_647.0 || !state.provinces.contains(&id) {
                return Err(MapError::plain("MAP_STATE_BUILDING_PROVINCE_INVALID", format!("Province {} is outside state {}", js_number(province), state.id)));
            }
            let empty = Map::new();
            out.insert(id, exact_numeric_map(buildings.as_object().unwrap_or(&empty), &format!("provinceBuildings.{id}"))?);
        }
        desired.province_buildings = out;
        fields.buildings = true;
    }
    commit_state(index, changes, state, &desired, fields, operation_id, None, false)
}

/// `applyUpdateStates`: every update against one index, all or nothing.
pub fn apply_update_states(index: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    let updates = op.raw.get("updates").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut seen = BTreeSet::new();
    for update in &updates {
        let id = update.get("stateId").and_then(Value::as_f64).unwrap_or(f64::NAN) as i64;
        if !seen.insert(id) {
            return Err(MapError::new(
                "MAP_UPDATE_STATES_DUPLICATE",
                format!("State {id} appears twice in updates; merge its changes into one entry"),
                json!({ "stateId": id }),
            ));
        }
    }
    for update in &updates {
        let id = update.get("stateId").and_then(Value::as_f64).unwrap_or(f64::NAN) as i64;
        update_state_against(index, changes, id, update.get("changes").unwrap_or(&Value::Null), &op.id)?;
    }
    Ok(())
}

const MOVE_FIXED: [(&str, &str); 7] = [
    ("ownership", "retain-in-current-states"),
    ("provinceBuildings", "follow-province"),
    ("victoryPoints", "follow-province"),
    ("ports", "follow-province"),
    ("supplyNodes", "follow-province"),
    ("railways", "follow-province"),
    ("positions", "follow-province"),
];

/// `requireMovePolicy`: (redistribute values, move to the target region).
fn require_move_policy(op: &Op) -> Result<(bool, bool), MapError> {
    let requested = op.raw.get("distribution");
    match requested {
        None => return Ok((true, false)),
        Some(Value::String(s)) if s == "proportional" => return Ok((true, false)),
        _ => {}
    }
    let retain = same_policy(requested, &[("stateValues", "retain-in-current-states")]);
    let proportional = same_policy(requested, &[("stateValues", "proportional-by-land-pixels")]);
    let region = requested.and_then(|d| d.get("strategicRegion")).and_then(Value::as_str);
    if !(retain || proportional) || !same_policy(requested, &MOVE_FIXED) || !matches!(region, Some("require-same" | "move-to-target-region")) {
        return Err(MapError::plain(
            "MAP_STATE_DISTRIBUTION_REQUIRED",
            "A move needs either no distribution (values follow land share) or a complete one with state-value, ownership, building, victory-point, port, network, position, and strategic-region policies",
        ));
    }
    Ok((proportional, region == Some("move-to-target-region")))
}

/// `applyMoveStateProvinces`.
pub fn apply_move_state_provinces(index: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    let (redistribute, move_region) = require_move_policy(op)?;
    let source_id = req_f64(op, "sourceStateId")? as i64;
    let target_id = req_f64(op, "targetStateId")? as i64;
    let (Some(source), Some(target)) = (state_by_id(index, source_id), state_by_id(index, target_id)) else {
        return Err(MapError::plain("MAP_STATE_SELECTION_INVALID", "Source and target must be different existing states"));
    };
    if source.id == target.id {
        return Err(MapError::plain("MAP_STATE_SELECTION_INVALID", "Source and target must be different existing states"));
    }
    let moving = unique_sorted(&int_list(op.raw.get("provinceIds")));
    if moving.is_empty() || moving.iter().any(|id| !source.provinces.contains(id)) {
        return Err(MapError::plain("MAP_STATE_PROVINCE_SELECTION_INVALID", "Every moved province must belong to the source state"));
    }
    if source.provinces.len() == moving.len() {
        return Err(MapError::plain("MAP_STATE_WOULD_BE_EMPTY", "Moving every province would leave the source state empty"));
    }
    let mut source_data = clone_state(source);
    let mut target_data = clone_state(target);
    let moving_set: BTreeSet<i64> = moving.iter().copied().collect();
    if redistribute {
        let source_pixels = province_pixel_total(index, &source.provinces);
        let moved_pixels = province_pixel_total(index, &moving);
        if source_pixels <= 0.0 || moved_pixels <= 0.0 {
            return Err(MapError::plain("MAP_STATE_DISTRIBUTION_GEOMETRY_MISSING", "Proportional state distribution requires province geometry"));
        }
        let ratio = moved_pixels / source_pixels;
        let (kept, moved) = split_scalar_proportional(source.manpower, ratio);
        source_data.manpower = kept;
        target_data.manpower = target.manpower + moved;
        let (kept, moved) = split_map_proportional(&source_data.resources.clone(), ratio, |_| false);
        source_data.resources = kept;
        add_maps(&mut target_data.resources, &moved);
        let is_level = |building: &str| is_level_state_building(index, building);
        let (kept, moved) = split_map_proportional(&source_data.state_buildings.clone(), ratio, is_level);
        source_data.state_buildings = kept;
        for (building, value) in moved {
            let current = target_data.state_buildings.get(&building).copied().unwrap_or(0.0);
            let next = if is_level(&building) { value.max(current) } else { current + value };
            target_data.state_buildings.insert(building, next);
        }
    }
    source_data.provinces.retain(|id| !moving_set.contains(id));
    let mut joined = target_data.provinces.clone();
    joined.extend(&moving);
    target_data.provinces = unique_sorted(&joined);
    let moved_points: Vec<(i64, f64)> = source_data.victory_points.iter().copied().filter(|(p, _)| moving_set.contains(p)).collect();
    source_data.victory_points.retain(|(p, _)| !moving_set.contains(p));
    target_data.victory_points.extend(moved_points);
    for province in &moving {
        if let Some(buildings) = source_data.province_buildings.remove(province) {
            target_data.province_buildings.insert(*province, buildings);
        }
    }
    let target_regions: BTreeSet<i64> = target.provinces.iter().map(|&id| region_membership_id(index, id)).collect::<Result<_, _>>()?;
    let moving_regions: Vec<i64> = {
        let mut seen = Vec::new();
        for &id in &moving {
            let region = region_membership_id(index, id)?;
            if !seen.contains(&region) {
                seen.push(region);
            }
        }
        seen
    };
    if target_regions.len() != 1 {
        return Err(MapError::plain("MAP_TARGET_REGION_AMBIGUOUS", "Target state spans multiple strategic regions"));
    }
    let target_region_id = *target_regions.iter().next().unwrap_or(&0);
    if !move_region && moving_regions.iter().any(|&id| id != target_region_id) {
        return Err(MapError::plain("MAP_STATE_REGION_DISTRIBUTION_CONFLICT", "Moved provinces are not in the target strategic region"));
    }
    let fields =
        PatchFields { provinces: true, victory_points: true, buildings: true, manpower: redistribute, resources: redistribute, ..PatchFields::default() };
    commit_state(index, changes, source, &source_data, fields, &op.id, None, false)?;
    commit_state(index, changes, target, &target_data, fields, &op.id, None, false)?;
    if move_region {
        for &region_id in &moving_regions {
            if region_id == target_region_id {
                continue;
            }
            let region = region_by_id(index, region_id)
                .ok_or_else(|| MapError::plain("MAP_REGION_NOT_FOUND", format!("Strategic region {region_id} does not exist")))?;
            let kept: Vec<i64> = region.provinces.iter().copied().filter(|id| !moving_set.contains(id)).collect();
            commit_region(index, changes, region, &kept, &op.id)?;
        }
        let target_region = region_by_id(index, target_region_id)
            .ok_or_else(|| MapError::plain("MAP_REGION_NOT_FOUND", format!("Strategic region {target_region_id} does not exist")))?;
        let mut provinces = target_region.provinces.clone();
        provinces.extend(&moving);
        commit_region(index, changes, target_region, &unique_sorted(&provinces), &op.id)?;
    }
    remap_building_position_states(index, changes, &moving_set, target.id, &op.id)
}

const MERGE_POLICY: [(&str, &str); 12] = [
    ("stateValues", "sum-into-target"),
    ("ownership", "retain-target"),
    ("controller", "retain-target"),
    ("cores", "union"),
    ("claims", "union"),
    ("victoryPoints", "follow-province"),
    ("provinceBuildings", "follow-province"),
    ("ports", "follow-province"),
    ("supplyNodes", "follow-province"),
    ("railways", "follow-province"),
    ("positions", "follow-province"),
    ("strategicRegion", "require-same"),
];

/// The dated history blocks of a state file: (date key, text, TypeScript offset, sets buildings).
fn dated_blocks(source: &ScriptSource) -> Result<Vec<(String, String, usize, bool)>, MapError> {
    let text = source.text.as_str();
    with_top_block(source, &["state"], |_, block| {
        let mut out = Vec::new();
        let Some(history) = block.child_blocks("history").next() else { return Ok(out) };
        for entry in history.assignments() {
            let Some(dated) = block_value(entry) else { continue };
            if parse_map_date(&entry.key.value).is_none() {
                continue;
            }
            let (start, end) = (entry.key.start as usize, entry.end() as usize);
            out.push((
                entry.key.value.to_string(),
                text[start..end].to_string(),
                utf16_offset(text, start),
                assignments_of(dated, "buildings").next().is_some(),
            ));
        }
        Ok(out)
    })
}

/// `applyMergeStates`.
pub fn apply_merge_states(index: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    if op.raw.get("remapReferences").is_some() {
        return Err(not_ported("merge_states.remapReferences"));
    }
    if let Some(distribution) = op.raw.get("distribution")
        && !same_policy(Some(distribution), &MERGE_POLICY)
    {
        return Err(MapError::plain(
            "MAP_STATE_DISTRIBUTION_REQUIRED",
            "State merge requires a complete explicit value, ownership, port, network, position, and province-data distribution policy",
        ));
    }
    let target_id = req_f64(op, "targetStateId")? as i64;
    let target = state_by_id(index, target_id);
    let source_ids: Vec<i64> = unique_sorted(&int_list(op.raw.get("sourceStateIds"))).into_iter().filter(|&id| id != target_id).collect();
    let sources: Vec<&StateRecord> = source_ids.iter().filter_map(|&id| state_by_id(index, id)).collect();
    let Some(target) = target.filter(|_| !source_ids.is_empty() && sources.len() == source_ids.len()) else {
        return Err(MapError::plain("MAP_STATE_SELECTION_INVALID", "Merge target and source states must exist"));
    };
    let mut carried_history: Vec<String> = Vec::new();
    for source in &sources {
        let file = file_by_display(index, &source.path)?;
        let script = ScriptSource::of(file);
        for (dated_at, text, offset, sets_buildings) in
            dated_blocks(&script).or_else(|e| if e.code == "MAP_SOURCE_BLOCK_MISSING" { Ok(Vec::new()) } else { Err(e) })?
        {
            if sets_buildings {
                return Err(MapError::new(
                    "MAP_DATED_STATE_DISTRIBUTION_UNSUPPORTED",
                    format!(
                        "State {} sets building levels in dated history ({dated_at}), which a merge cannot combine; move its provinces with move_state_provinces or edit that block first",
                        source.id
                    ),
                    json!({ "operationId": op.id, "stateId": source.id, "datedAt": dated_at, "sourcePath": source.path, "sourceOffset": offset }),
                ));
            }
            carried_history.push(text);
        }
    }
    let mut all = target.provinces.clone();
    for source in &sources {
        all.extend(&source.provinces);
    }
    let regions: BTreeSet<i64> = all.iter().map(|&id| region_membership_id(index, id)).collect::<Result<_, _>>()?;
    if regions.len() != 1 {
        return Err(MapError::plain("MAP_STATE_REGION_DISTRIBUTION_CONFLICT", "Merged states must share one strategic region"));
    }
    let mut data = clone_state(target);
    for source in &sources {
        let source_data = clone_state(source);
        data.manpower += source.manpower;
        add_maps(&mut data.resources, &source_data.resources);
        for (building, value) in &source_data.state_buildings {
            let current = data.state_buildings.get(building).copied().unwrap_or(0.0);
            let next = if is_level_state_building(index, building) { current.max(*value) } else { current + value };
            data.state_buildings.insert(building.clone(), next);
        }
        data.provinces.extend(&source.provinces);
        data.cores.extend(source.cores.iter().cloned());
        data.claims.extend(source.claims.iter().cloned());
        data.victory_points.extend(source_data.victory_points.iter().copied());
        for (province, buildings) in source_data.province_buildings {
            data.province_buildings.insert(province, buildings);
        }
    }
    data.provinces = unique_sorted(&data.provinces);
    data.cores = unique_strings(&data.cores);
    data.claims = unique_strings(&data.claims);
    let target_file = file_by_display(index, &target.path)?;
    let target_source = ScriptSource::of(target_file);
    let mut carried: Vec<Replacement> = Vec::new();
    if !carried_history.is_empty() {
        let text = target_source.text.as_str();
        let newline = target_source.newline;
        let insertion = with_top_block(&target_source, &["state"], |_, block| {
            let Some(history) = block.child_blocks("history").next() else { return Ok(None) };
            let Some(close) = block_close(text, history) else { return Ok(None) };
            let indent = line_indent(text, history.start as usize);
            Ok(Some(Replacement::new(close, close, carried_history.iter().map(|b| format!("\t{b}{newline}{indent}")).collect::<String>())))
        })
        .or_else(|e| if e.code == "MAP_SOURCE_BLOCK_MISSING" { Ok(None) } else { Err(e) })?;
        match insertion {
            Some(replacement) => carried.push(replacement),
            None => data.dated_history = carried_history,
        }
    }
    let fields = PatchFields {
        manpower: true,
        resources: true,
        provinces: true,
        cores: true,
        claims: true,
        victory_points: true,
        buildings: true,
        ..PatchFields::default()
    };
    commit_state(index, changes, target, &data, fields, &op.id, (!carried.is_empty()).then_some(carried.as_slice()), false)?;
    for source in &sources {
        let file = file_by_display(index, &source.path)?;
        changes.add(&file.relative_path, removal_content(index, file, &format!("State {} merged into {}", source.id, target.id)), &op.id, "text/plain");
    }
    let moved: BTreeSet<i64> = sources.iter().flat_map(|s| s.provinces.iter().copied()).collect();
    remap_building_position_states(index, changes, &moved, target.id, &op.id)
}

/// `applyMoveRegions`.
pub fn apply_move_regions(index: &MapIndex, changes: &mut Changes, op: &Op) -> Result<(), MapError> {
    if field_str(&op.raw, "distribution").as_deref() != Some("move-membership") {
        return Err(MapError::plain("MAP_REGION_DISTRIBUTION_REQUIRED", "Region move requires explicit move-membership policy"));
    }
    let source = op.raw.get("sourceRegionId").and_then(Value::as_f64).and_then(|id| region_by_id(index, id as i64));
    let target = op.raw.get("targetRegionId").and_then(Value::as_f64).and_then(|id| region_by_id(index, id as i64));
    let ids = unique_sorted(&int_list(op.raw.get("provinceIds")));
    let (Some(source), Some(target)) = (source, target) else {
        return Err(MapError::plain("MAP_REGION_SELECTION_INVALID", "Region source, target, and provinces are invalid"));
    };
    if source.id == target.id || ids.is_empty() || ids.iter().any(|id| !source.provinces.contains(id)) {
        return Err(MapError::plain("MAP_REGION_SELECTION_INVALID", "Region source, target, and provinces are invalid"));
    }
    let selected: BTreeSet<i64> = ids.iter().copied().collect();
    let kept: Vec<i64> = source.provinces.iter().copied().filter(|id| !selected.contains(id)).collect();
    commit_region(index, changes, source, &kept, &op.id)?;
    let mut joined = target.provinces.clone();
    joined.extend(&ids);
    commit_region(index, changes, target, &unique_sorted(&joined), &op.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_and_splits_like_javascript() {
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(0.499_999_999_999_999_94), 0.0);
        assert_eq!(split_scalar_proportional(1000.0, 0.3333), (667.0, 333.0));
        let total = BTreeMap::from([("steel".to_string(), 10.0), ("oil".to_string(), 2.5), ("infrastructure".to_string(), 3.0)]);
        let (kept, moved) = split_map_proportional(&total, 0.5, |k| k == "infrastructure");
        assert_eq!(kept.get("steel"), Some(&5.0));
        assert_eq!((kept.get("oil"), moved.get("oil")), (Some(&1.25), Some(&1.25)));
        assert_eq!((kept.get("infrastructure"), moved.get("infrastructure")), (Some(&3.0), Some(&3.0)));
        assert!(same_policy(Some(&json!({ "a": "x", "b": "y" })), &[("a", "x")]));
        assert!(!same_policy(Some(&json!("x")), &[("a", "x")]));
    }
}
