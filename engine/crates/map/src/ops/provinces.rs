//! `update_province_definition`, `add_normal_adjacency` and `remove_normal_adjacency`.
//!
//! Ported from `src/hoi4_agent_tools/map/operations.ts` (`updateDefinitionValue`,
//! `requireProvinceTypeDistribution`, `provinceTypeDistributionConflict`,
//! `applyUpdateProvinceDefinition`, `provincePixelOffsets`, `assertSelectedPixelBudget`,
//! `definitionLine`, `patchDefinitionLine`, `patchDefinitions`, `applyNormalAdjacency`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::Op;
use super::states::region_membership_id;
use super::tables::delete_lines;
use crate::model::{MapError, MapIndex};
use crate::parse::bmp::{BmpImage, Rgb};
use crate::parse::records::ProvinceDefinition;
use crate::tool::catalog::num;
use crate::tool::inspect::MAP_SELECTED_PIXEL_LIMIT;
use crate::write::changes::{Changes, current_index, file_by_display};
use crate::write::plan::{ChangedBounds, replace_delimited_fields};
use crate::write::source::TableSource;
use crate::write::state::{PatchFields, StateData, clone_state, commit_state, unique_sorted};

const SELECTED_OFFSET_BYTES: u64 = 4;

const DISTRIBUTION_KEYS: [&str; 12] = [
    "adjacencies",
    "buildingPositions",
    "entityLocators",
    "ports",
    "provinceBuildings",
    "railways",
    "stateMembership",
    "stateValues",
    "strategicRegion",
    "supplyNodes",
    "unitPositions",
    "victoryPoints",
];

fn error(code: &str, message: &str, details: Value) -> MapError {
    MapError::new(code, message, details)
}

fn changed_bounds(before: &BmpImage, after: &BmpImage) -> Result<Option<ChangedBounds>, MapError> {
    Ok(before.diff_bounds(after)?.map(|[min_x, min_y, max_x, max_y, count]| ChangedBounds {
        min_x: i64::from(min_x),
        min_y: i64::from(min_y),
        max_x: i64::from(max_x),
        max_y: i64::from(max_y),
        count: u64::from(count),
    }))
}

fn assert_selected_pixel_budget(selected: u64, source: &str) -> Result<(), MapError> {
    if selected <= MAP_SELECTED_PIXEL_LIMIT {
        return Ok(());
    }
    Err(MapError::new(
        "MAP_SELECTED_PIXEL_BUDGET_BLOCKED",
        format!("{source} exceeds the fixed selected-pixel memory budget"),
        json!({
            "source": source,
            "selectedPixels": selected,
            "maximumSelectedPixels": MAP_SELECTED_PIXEL_LIMIT,
            "maximumOffsetBytes": MAP_SELECTED_PIXEL_LIMIT * SELECTED_OFFSET_BYTES,
        }),
    ))
}

/// `provincePixelOffsets`: the pixel offsets of the provinces, checked against their indexed size.
pub(super) fn province_pixel_offsets(index: &MapIndex, provinces: &BTreeSet<i64>, source: &str) -> Result<Vec<usize>, MapError> {
    let Some(raster) = index.raster.as_ref() else {
        return Err(MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Color change requires a 24-bit province bitmap"));
    };
    let expected: u64 = provinces.iter().map(|&id| raster.geometry(id).map_or(0, |g| g.count)).sum();
    assert_selected_pixel_budget(expected, source)?;
    let offsets: Vec<usize> =
        raster.inner.province_ids.iter().enumerate().filter(|&(_, &id)| provinces.contains(&i64::from(id))).map(|(offset, _)| offset).collect();
    let observed = offsets.len() as u64;
    if observed != expected {
        assert_selected_pixel_budget(observed, source)?;
        let (word, seen) = if observed > expected { ("more", expected + 1) } else { ("fewer", observed) };
        return Err(MapError::new(
            "MAP_RASTER_GEOMETRY_MISMATCH",
            format!("{source} found {word} pixels than the indexed province geometry declared"),
            json!({ "source": source, "expectedPixelCount": expected, "observedPixelCount": seen }),
        ));
    }
    Ok(offsets)
}

fn definition_line_patch(line: &str, source: &ProvinceDefinition, updated: &ProvinceDefinition) -> Result<String, MapError> {
    let mut replacements: BTreeMap<usize, String> = BTreeMap::new();
    if updated.id != source.id {
        replacements.insert(0, updated.id.to_string());
    }
    if updated.color.r != source.color.r {
        replacements.insert(1, updated.color.r.to_string());
    }
    if updated.color.g != source.color.g {
        replacements.insert(2, updated.color.g.to_string());
    }
    if updated.color.b != source.color.b {
        replacements.insert(3, updated.color.b.to_string());
    }
    if updated.kind != source.kind {
        replacements.insert(4, updated.kind.clone());
    }
    if updated.coastal != source.coastal {
        replacements.insert(5, updated.coastal.to_string());
    }
    if updated.terrain != source.terrain {
        replacements.insert(6, updated.terrain.clone());
    }
    if updated.continent != source.continent {
        replacements.insert(7, updated.continent.to_string());
    }
    replace_delimited_fields(line, &replacements)
}

/// `patchDefinitions` for updated (by id) and removed rows: the new `definition.csv` and its path.
pub(super) fn patch_definitions(
    index: &MapIndex,
    updates: &BTreeMap<i64, ProvinceDefinition>,
    removals: &BTreeSet<i64>,
) -> Result<(String, Vec<u8>), MapError> {
    let file = index
        .definition_file
        .map(|at| index.file(at))
        .ok_or_else(|| MapError::plain("MAP_DEFINITION_FILE_MISSING", "Cannot edit provinces without definition.csv"))?;
    let table = TableSource::of(file)?;
    let mut replacements = Vec::new();
    for definition in &index.definitions {
        let missing = || MapError::plain("MAP_DEFINITION_LINE_MISSING", format!("Definition line {} is missing", definition.line));
        let at = definition.line.checked_sub(1).ok_or_else(missing)?;
        let line = table.document.lines.get(at).ok_or_else(missing)?;
        if removals.contains(&definition.id) {
            replacements.push((line.start, line.full_end, String::new()));
            continue;
        }
        let Some(updated) = updates.get(&definition.id) else { continue };
        let text = table.line(at).ok_or_else(missing)?;
        replacements.push((line.start, line.end, definition_line_patch(&text, definition, updated)?));
    }
    Ok((file.relative_path.clone(), table.apply(&replacements)?))
}

/// `updateDefinitionValue`.
fn updated_definition(source: &ProvinceDefinition, changes: &Value) -> ProvinceDefinition {
    let mut updated = source.clone();
    if let Some(color) = changes.get("color") {
        let channel = |key: &str| color[key].as_u64().and_then(|v| u8::try_from(v).ok()).unwrap_or(0);
        updated.color = Rgb { r: channel("r"), g: channel("g"), b: channel("b") };
    }
    if let Some(kind) = changes["type"].as_str() {
        updated.kind = kind.to_string();
    }
    if let Some(coastal) = changes["coastal"].as_bool() {
        updated.coastal = coastal;
    }
    if let Some(terrain) = changes["terrain"].as_str() {
        updated.terrain = terrain.to_string();
    }
    if let Some(continent) = changes["continent"].as_i64() {
        updated.continent = continent;
    }
    updated
}

/// `requireProvinceTypeDistribution`: every dependency policy, and nothing else.
fn require_distribution(operation: &Value) -> Result<&Map<String, Value>, MapError> {
    let Some(object) = operation.get("distribution").and_then(Value::as_object) else {
        return Err(error(
            "MAP_PROVINCE_TYPE_DISTRIBUTION_REQUIRED",
            "Province type migration requires a complete explicit dependency distribution policy",
            json!({ "missing": DISTRIBUTION_KEYS }),
        ));
    };
    let mut actual: Vec<&str> = object.keys().map(String::as_str).collect();
    actual.sort_unstable();
    let missing: Vec<&str> = DISTRIBUTION_KEYS.iter().copied().filter(|key| !actual.contains(key)).collect();
    let unexpected: Vec<&str> = actual.iter().copied().filter(|key| !DISTRIBUTION_KEYS.contains(key)).collect();
    let membership_valid = object.get("stateMembership").and_then(Value::as_object).is_some_and(|value| {
        let method = value.get("method").and_then(Value::as_str);
        if method == Some("retain") {
            return value.len() == 1;
        }
        matches!(method, Some("remove" | "assign"))
            && value.len() == 2
            && value.get("stateId").and_then(Value::as_f64).is_some_and(|id| id.fract() == 0.0 && id > 0.0 && id <= 9_007_199_254_740_991.0)
    });
    let is = |key: &str, allowed: &[&str]| object.get(key).and_then(Value::as_str).is_some_and(|v| allowed.contains(&v));
    let retain_or_remove = ["retain-if-valid", "remove"];
    let literal_valid = is("stateValues", &["retain-in-current-states"])
        && is("strategicRegion", &["retain-membership"])
        && ["victoryPoints", "provinceBuildings", "ports", "supplyNodes", "buildingPositions", "unitPositions"].iter().all(|key| is(key, &retain_or_remove))
        && is("railways", &["retain-if-valid", "remove-containing"])
        && is("entityLocators", &["retain-at-coordinate"])
        && is("adjacencies", &["retain-if-valid", "remove-referencing"]);
    if !missing.is_empty() || !unexpected.is_empty() || !membership_valid || !literal_valid {
        return Err(error(
            "MAP_PROVINCE_TYPE_DISTRIBUTION_REQUIRED",
            "Province type migration requires every dependency policy with no unknown fields",
            json!({ "missing": missing, "unexpected": unexpected, "stateMembershipValid": membership_valid, "literalPoliciesValid": literal_valid }),
        ));
    }
    Ok(object)
}

/// `provinceTypeDistributionConflict`.
fn conflict(source: &ProvinceDefinition, target: &str, field: &str, message: &str, details: Value) -> MapError {
    let mut all = Map::new();
    all.insert("provinceId".into(), json!(source.id));
    all.insert("sourceType".into(), json!(source.kind));
    all.insert("targetType".into(), json!(target));
    all.insert("field".into(), json!(field));
    if let Value::Object(details) = details {
        all.extend(details);
    }
    MapError::new("MAP_PROVINCE_TYPE_DISTRIBUTION_INCONSISTENT", message, Value::Object(all))
}

/// State edits of one operation, by state id.
type StatePatches = BTreeMap<i64, (usize, StateData, PatchFields)>;

fn state_patch<'a>(index: &MapIndex, patches: &'a mut StatePatches, state_id: i64) -> Option<&'a mut (usize, StateData, PatchFields)> {
    let position = index.states.iter().position(|state| state.id == state_id)?;
    Some(patches.entry(state_id).or_insert_with(|| (position, clone_state(&index.states[position]), PatchFields::default())))
}

/// Rows to drop from the data files, as `(document, line)`.
#[derive(Default)]
struct Removals {
    buildings: BTreeSet<usize>,
    units: BTreeSet<usize>,
    supply: BTreeSet<usize>,
    railways: BTreeSet<usize>,
    adjacencies: BTreeSet<usize>,
}

fn remove_rows(index: &MapIndex, changes: &mut Changes, rows: &[(usize, usize)], operation_id: &str) -> Result<(), MapError> {
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for &(document, line) in rows {
        match groups.iter_mut().find(|group| group.0 == document) {
            Some(group) => group.1.push(line),
            None => groups.push((document, vec![line])),
        }
    }
    for (document, mut lines) in groups {
        lines.sort_unstable();
        lines.dedup();
        let table = TableSource::of(file_by_display(index, &index.documents[document].path)?)?;
        changes.add_text(&table.relative_path, delete_lines(&table, &lines)?, operation_id);
    }
    Ok(())
}

fn is_port_position(building: &str) -> bool {
    building == "naval_base_spawn" || building == "floating_harbor"
}

/// The dependency edits of a province changing between land, sea and lake.
fn migrate_type(
    index: &MapIndex,
    op: &Op,
    source: &ProvinceDefinition,
    updated: &ProvinceDefinition,
    patches: &mut StatePatches,
    removals: &mut Removals,
) -> Result<(), MapError> {
    let policy = require_distribution(&op.raw)?;
    let target = updated.kind.as_str();
    let text = |key: &str| policy.get(key).and_then(Value::as_str).unwrap_or_default();
    let membership = policy.get("stateMembership").cloned().unwrap_or(Value::Null);
    let method = membership["method"].as_str().unwrap_or_default();
    let policy_state = membership["stateId"].as_f64().map(|v| v as i64);
    let source_is_land = source.kind == "land";
    let target_is_land = target == "land";
    let memberships: Vec<i64> = index.states_of(source.id).iter().map(|&at| index.states[at].id).collect();
    let mut sorted_memberships = memberships.clone();
    sorted_memberships.sort_unstable();
    if memberships.len() > 1 {
        return Err(conflict(
            source,
            target,
            "stateMembership",
            "Province type migration cannot resolve multiple source-state memberships",
            json!({ "stateIds": sorted_memberships }),
        ));
    }
    let region_id = region_membership_id(index, source.id)?;
    let mut projected_state: Option<i64> = None;
    if source_is_land && !target_is_land {
        let source_state = memberships.first().copied();
        let exact = source_state.filter(|&id| method == "remove" && policy_state == Some(id));
        let refused = || {
            conflict(
                source,
                target,
                "stateMembership",
                "Land-to-water migration must remove the province from its exact indexed state",
                json!({ "indexedStateId": source_state, "policy": membership }),
            )
        };
        let Some(state_id) = exact else { return Err(refused()) };
        let Some(patch) = state_patch(index, patches, state_id) else { return Err(refused()) };
        patch.1.provinces.retain(|&id| id != source.id);
        if patch.1.provinces.is_empty() || !patch.1.provinces.iter().any(|&id| index.definition(id).is_some_and(|d| d.kind == "land")) {
            return Err(conflict(
                source,
                target,
                "stateMembership",
                "Type migration cannot leave the source state without a land province",
                json!({ "stateId": state_id }),
            ));
        }
        patch.2.provinces = true;
    } else if !source_is_land && target_is_land {
        if !memberships.is_empty() || method != "assign" {
            return Err(conflict(
                source,
                target,
                "stateMembership",
                "Water-to-land migration requires one explicit target state and no existing state membership",
                json!({ "indexedStateIds": sorted_memberships, "policy": membership }),
            ));
        }
        let state_id = policy_state.unwrap_or_default();
        let Some(state) = index.state(state_id) else {
            return Err(conflict(source, target, "stateMembership", "The explicit target state does not exist", json!({ "stateId": policy_state })));
        };
        let mut regions = BTreeSet::new();
        for &id in &state.provinces {
            regions.insert(region_membership_id(index, id)?);
        }
        if regions.len() > 1 || regions.iter().any(|&id| id != region_id) {
            return Err(conflict(
                source,
                target,
                "strategicRegion",
                "The assigned state must remain inside the province strategic region",
                json!({ "stateId": state_id, "provinceRegionId": region_id, "stateRegionIds": regions }),
            ));
        }
        if let Some(patch) = state_patch(index, patches, state_id) {
            let mut provinces = patch.1.provinces.clone();
            provinces.push(source.id);
            patch.1.provinces = unique_sorted(&provinces);
            patch.2.provinces = true;
        }
        projected_state = Some(state_id);
    } else if !memberships.is_empty() || method != "retain" {
        return Err(conflict(
            source,
            target,
            "stateMembership",
            "Water-to-water migration must explicitly retain an empty state membership",
            json!({ "indexedStateIds": sorted_memberships, "policy": membership }),
        ));
    }

    let victory_states: Vec<i64> = index.victory_points_by_province.get(&source.id).map_or_else(Vec::new, |points| points.iter().map(|p| p.state_id).collect());
    if text("victoryPoints") == "retain-if-valid" && victory_states.iter().any(|&id| Some(id) != projected_state) {
        return Err(conflict(
            source,
            target,
            "victoryPoints",
            "Retained victory points would not belong to the projected land state",
            json!({ "stateIds": victory_states }),
        ));
    }
    if text("victoryPoints") == "remove" {
        for &state_id in &victory_states {
            let Some(patch) = state_patch(index, patches, state_id) else { continue };
            patch.1.victory_points.retain(|point| point.0 != source.id);
            patch.2.victory_points = true;
        }
    }

    // The states that list buildings for the province, with the names of those buildings.
    let building_entries: Vec<(i64, Vec<&str>, f64)> = index.province_buildings_by_province.get(&source.id).map_or_else(Vec::new, |states| {
        states
            .iter()
            .map(|&at| {
                let state = &index.states[at];
                let buildings = state.province_buildings.get(&source.id);
                let names = buildings.map_or_else(Vec::new, |b| b.iter().map(|(name, _)| name.as_str()).collect());
                let naval = buildings.and_then(|b| b.iter().find(|(name, _)| name.as_str() == "naval_base")).map_or(0.0, |(_, level)| *level);
                (state.id, names, naval)
            })
            .collect()
    });
    let non_port: Vec<i64> = building_entries.iter().filter(|(_, names, _)| names.iter().any(|&name| name != "naval_base")).map(|(id, _, _)| *id).collect();
    if text("provinceBuildings") == "retain-if-valid" && non_port.iter().any(|&id| Some(id) != projected_state) {
        return Err(conflict(
            source,
            target,
            "provinceBuildings",
            "Retained province buildings would not belong to the projected land state",
            json!({ "stateIds": non_port }),
        ));
    }
    if text("provinceBuildings") == "remove" {
        for &state_id in &non_port {
            let Some(patch) = state_patch(index, patches, state_id) else { continue };
            if let Some(buildings) = patch.1.province_buildings.get_mut(&source.id) {
                buildings.retain(|name, _| name == "naval_base");
                if buildings.is_empty() {
                    patch.1.province_buildings.remove(&source.id);
                }
            }
            patch.2.buildings = true;
        }
    }

    let touches = |x: f64, z: f64, sea: f64| index.province_at(x, z) == Some(source.id) || sea == source.id as f64;
    let port_positions: Vec<usize> = (0..index.building_positions.len())
        .filter(|&at| {
            let p = &index.building_positions[at];
            is_port_position(&p.building) && touches(p.x, p.z, p.adjacent_sea_province)
        })
        .collect();
    // `(state, province)` pairs that hold a naval base a port position serves, in first-seen order.
    let mut port_buildings: Vec<(i64, i64)> = Vec::new();
    let add_port = |list: &mut Vec<(i64, i64)>, pair: (i64, i64)| {
        if !list.contains(&pair) {
            list.push(pair);
        }
    };
    for (state_id, _, naval) in &building_entries {
        if *naval > 0.0 {
            add_port(&mut port_buildings, (*state_id, source.id));
        }
    }
    for &at in &port_positions {
        let position = &index.building_positions[at];
        let Some(province) = index.province_at(position.x, position.z) else { continue };
        let level = index
            .state(position.state_id)
            .and_then(|state| state.province_buildings.get(&province))
            .and_then(|b| b.iter().find(|(name, _)| name.as_str() == "naval_base"))
            .map_or(0.0, |(_, level)| *level);
        if level > 0.0 {
            add_port(&mut port_buildings, (position.state_id, province));
        }
    }
    if text("ports") == "retain-if-valid" {
        for &at in &port_positions {
            let position = &index.building_positions[at];
            let located = index.province_at(position.x, position.z);
            let here = located == Some(source.id);
            let faces = position.adjacent_sea_province == source.id as f64;
            let incompatible = if position.building == "floating_harbor" {
                (here && target != "sea") || (faces && target != "land")
            } else {
                let facing_sea = crate::model::as_id(position.adjacent_sea_province).and_then(|id| index.definition(id)).is_some_and(|d| d.kind == "sea");
                (here && (target != "land" || Some(position.state_id) != projected_state || !updated.coastal || !facing_sea)) || (faces && target != "sea")
            };
            if incompatible {
                return Err(conflict(
                    source,
                    target,
                    "ports",
                    "A retained port placement would no longer identify compatible land and sea provinces",
                    json!({ "stateId": position.state_id, "locatedProvince": located, "adjacentSeaProvince": num(position.adjacent_sea_province) }),
                ));
            }
        }
        for &(state_id, province) in &port_buildings {
            let broken = if province == source.id { target != "land" || Some(state_id) != projected_state || !updated.coastal } else { target != "sea" };
            if broken {
                return Err(conflict(
                    source,
                    target,
                    "ports",
                    "A retained naval base would not have compatible projected province types",
                    json!({ "stateId": state_id, "portProvinceId": province }),
                ));
            }
        }
    } else {
        removals.buildings.extend(port_positions.iter().copied());
        for &(state_id, province) in &port_buildings {
            let Some(patch) = state_patch(index, patches, state_id) else { continue };
            if let Some(buildings) = patch.1.province_buildings.get_mut(&province) {
                buildings.remove("naval_base");
                if buildings.is_empty() {
                    patch.1.province_buildings.remove(&province);
                }
            }
            patch.2.buildings = true;
        }
    }

    let other_positions: Vec<usize> = (0..index.building_positions.len())
        .filter(|&at| {
            let p = &index.building_positions[at];
            !is_port_position(&p.building) && touches(p.x, p.z, p.adjacent_sea_province)
        })
        .collect();
    if text("buildingPositions") == "retain-if-valid" {
        for &at in &other_positions {
            let position = &index.building_positions[at];
            let located = index.province_at(position.x, position.z);
            if (located == Some(source.id) && (target != "land" || Some(position.state_id) != projected_state))
                || (position.adjacent_sea_province == source.id as f64 && target != "sea")
            {
                return Err(conflict(
                    source,
                    target,
                    "buildingPositions",
                    "A retained building position would no longer resolve in a compatible state/province",
                    json!({ "stateId": position.state_id, "locatedProvince": located }),
                ));
            }
        }
    } else {
        removals.buildings.extend(other_positions);
    }

    if text("unitPositions") == "remove" {
        removals.units.extend((0..index.unit_positions.len()).filter(|&at| index.unit_positions[at].province_id == source.id as f64));
    }
    let supply: Vec<usize> = (0..index.supply_nodes.len()).filter(|&at| index.supply_nodes[at].province_id == source.id).collect();
    if text("supplyNodes") == "retain-if-valid" && target != "land" && !supply.is_empty() {
        return Err(conflict(source, target, "supplyNodes", "Supply nodes can only be retained in a stateful land province", json!({ "count": supply.len() })));
    }
    if text("supplyNodes") == "remove" {
        removals.supply.extend(supply);
    }
    let railways: Vec<usize> = (0..index.railways.len()).filter(|&at| index.railways[at].provinces.contains(&source.id)).collect();
    if text("railways") == "retain-if-valid" && target != "land" && !railways.is_empty() {
        return Err(conflict(
            source,
            target,
            "railways",
            "Railway routes can only be retained through a stateful land province",
            json!({ "indexes": railways }),
        ));
    }
    if text("railways") == "remove-containing" {
        removals.railways.extend(railways);
    }

    let id = source.id as f64;
    let adjacencies: Vec<usize> = (0..index.adjacencies.len())
        .filter(|&at| index.adjacencies[at].from == id || index.adjacencies[at].to == id || index.adjacencies[at].through == id)
        .collect();
    if text("adjacencies") == "retain-if-valid" {
        for &at in &adjacencies {
            let adjacency = &index.adjacencies[at];
            let other = if adjacency.from == id { adjacency.to } else { adjacency.from };
            let other_type = crate::model::as_id(other).and_then(|other| index.definition(other)).map(|d| d.kind.as_str());
            let ends_here = adjacency.from == id || adjacency.to == id;
            let incompatible = if adjacency.kind == "sea" {
                (ends_here && other_type != Some(target)) || (adjacency.through == id && target != "sea")
            } else {
                adjacency.kind == "impassable" && ends_here && target != "land"
            };
            if incompatible {
                return Err(conflict(
                    source,
                    target,
                    "adjacencies",
                    "A retained special adjacency would be incompatible with the target province type",
                    json!({ "from": num(adjacency.from), "to": num(adjacency.to), "through": num(adjacency.through), "type": adjacency.kind }),
                ));
            }
        }
    } else {
        removals.adjacencies.extend(adjacencies);
    }
    Ok(())
}

/// `applyUpdateProvinceDefinition`.
pub fn apply_update_province_definition(base: &MapIndex, changes: &mut Changes, op: &Op) -> Result<Option<ChangedBounds>, MapError> {
    let index = current_index(base, changes)?;
    let province = op.raw["provinceId"].as_i64().unwrap_or(-1);
    let Some(source) = index.definition(province) else {
        return Err(MapError::plain("MAP_PROVINCE_NOT_FOUND", format!("Province {province} does not exist")));
    };
    let updated = updated_definition(source, &op.raw["changes"]);
    let type_changed = updated.kind != source.kind;
    if !type_changed && op.raw.get("distribution").is_some() {
        return Err(error(
            "MAP_PROVINCE_TYPE_DISTRIBUTION_UNEXPECTED",
            "A province type distribution policy is only valid when the type actually changes",
            json!({ "provinceId": source.id, "type": source.kind }),
        ));
    }
    let supported = ["land", "sea", "lake"];
    let target = updated.kind.as_str();
    if type_changed {
        if !supported.contains(&target) {
            return Err(error("MAP_PROVINCE_TYPE_INVALID", "Province type must be land, sea, or lake", json!({ "provinceId": source.id, "type": target })));
        }
        if !supported.contains(&source.kind.as_str()) {
            return Err(conflict(source, target, "type", "Cannot migrate from an unsupported source province type", json!({})));
        }
        let terrain = updated.terrain.as_str();
        let refused = match target {
            "sea" if terrain != "ocean" || updated.continent != 0 => Some("Sea migration requires ocean terrain and continent zero"),
            "lake" if terrain != "lakes" || updated.continent != 0 => Some("Lake migration requires lakes terrain and continent zero"),
            "land" if updated.continent == 0 || terrain == "ocean" || terrain == "lakes" => {
                Some("Land migration requires a nonzero continent and non-water terrain")
            }
            _ => None,
        };
        if let Some(message) = refused {
            return Err(conflict(source, target, "definition", message, json!({ "terrain": terrain, "continent": updated.continent })));
        }
    }

    let mut patches = StatePatches::new();
    let mut removals = Removals::default();
    if type_changed {
        migrate_type(&index, op, source, &updated, &mut patches, &mut removals)?;
    }

    let color_changed = updated.color != source.color;
    if color_changed {
        let collision = index.definitions_across_roots.iter().find(|d| d.id != source.id && d.color == updated.color);
        if updated.color.packed() == 0 || collision.is_some() {
            let code = if collision.is_some() && index.definition_by_color(updated.color.packed()).is_none() {
                "MAP_DEPENDENCY_PROVINCE_COLOR_CONFLICT"
            } else {
                "MAP_PROVINCE_COLOR_DUPLICATE"
            };
            let details = collision.map_or_else(|| json!({}), |d| json!({ "source": index.documents[d.document].path }));
            return Err(MapError::new(code, format!("Province color {} is invalid or already used", updated.color.key()), details));
        }
    }
    for (position, data, fields) in patches.values() {
        commit_state(&index, changes, &index.states[*position], data, *fields, &op.id, None, false)?;
    }
    let buildings: Vec<(usize, usize)> =
        removals.buildings.iter().map(|&at| (index.building_positions[at].document, index.building_positions[at].line)).collect();
    let units: Vec<(usize, usize)> = removals.units.iter().map(|&at| (index.unit_positions[at].document, index.unit_positions[at].line)).collect();
    let supply: Vec<(usize, usize)> = removals.supply.iter().map(|&at| (index.supply_nodes[at].document, index.supply_nodes[at].line)).collect();
    let railways: Vec<(usize, usize)> = removals.railways.iter().map(|&at| (index.railways[at].document, index.railways[at].line)).collect();
    let adjacencies: Vec<(usize, usize)> = removals.adjacencies.iter().map(|&at| (index.adjacencies[at].document, index.adjacencies[at].line)).collect();
    for rows in [buildings, units, supply, railways, adjacencies] {
        remove_rows(&index, changes, &rows, &op.id)?;
    }
    let (path, bytes) = patch_definitions(&index, &BTreeMap::from([(source.id, updated.clone())]), &BTreeSet::new())?;
    changes.add_text(&path, bytes, &op.id);
    if !color_changed {
        return Ok(None);
    }
    let missing = || MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Color change requires a 24-bit province bitmap");
    let bitmap = index.province_bitmap.as_ref().filter(|b| b.bits_per_pixel == 24 && index.raster.is_some()).ok_or_else(missing)?;
    let offsets = province_pixel_offsets(&index, &BTreeSet::from([source.id]), "Province color update")?;
    let next = bitmap.with_rgb_changes(offsets.into_iter().map(|offset| (offset, updated.color)))?;
    let file =
        index.province_bitmap_file.map(|at| index.file(at)).ok_or_else(|| MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Province bitmap file is missing"))?;
    changes.add(&file.relative_path, Some(next.encode()?), &op.id, "image/bmp");
    changed_bounds(bitmap, &next)
}

/// `applyNormalAdjacency`: `add_normal_adjacency` and `remove_normal_adjacency` by exact pixel
/// transfers.
pub fn apply_normal_adjacency(base: &MapIndex, changes: &mut Changes, op: &Op) -> Result<Option<ChangedBounds>, MapError> {
    let index = current_index(base, changes)?;
    let (Some(bitmap), Some(raster)) = (index.province_bitmap.as_ref().filter(|b| b.bits_per_pixel == 24), index.raster.as_ref()) else {
        return Err(MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Normal adjacency edits require an active 24-bit provinces bitmap"));
    };
    let from = op.raw["from"].as_i64().unwrap_or(-1);
    let to = op.raw["to"].as_i64().unwrap_or(-1);
    let ends = json!({ "from": from, "to": to });
    if from == to || index.definition(from).is_none() || index.definition(to).is_none() {
        return Err(error("MAP_NORMAL_ADJACENCY_PROVINCE_INVALID", "Normal adjacency endpoints must be different existing provinces", ends));
    }
    let adding = op.kind == "add_normal_adjacency";
    let exists = raster.adjacent(from, to);
    if adding && exists {
        return Err(error("MAP_NORMAL_ADJACENCY_ALREADY_EXISTS", "Requested normal adjacency already exists in the active province raster", ends));
    }
    if !adding && !exists {
        return Err(error("MAP_NORMAL_ADJACENCY_NOT_FOUND", "Requested normal adjacency does not exist in the active province raster", ends));
    }
    let geometry_required = |message: &str| MapError::plain("MAP_NORMAL_ADJACENCY_GEOMETRY_REQUIRED", message);
    let transfers = op.raw["pixelTransfers"].as_array().filter(|t| !t.is_empty());
    let Some(transfers) = transfers else {
        return Err(geometry_required("Normal adjacency edits require one or more exact pixel transfers"));
    };
    assert_selected_pixel_budget(transfers.len() as u64, "Normal adjacency pixel transfers")?;
    let (width, height) = (i64::from(raster.width()), i64::from(raster.height()));
    let mut seen = BTreeSet::new();
    let mut writes: Vec<(usize, Rgb)> = Vec::with_capacity(transfers.len());
    for transfer in transfers {
        let integer = |key: &str| transfer[key].as_f64().filter(|v| v.fract() == 0.0).map(|v| v as i64);
        let (x, y) = (integer("x"), integer("y"));
        let inside = x.zip(y).filter(|&(x, y)| x >= 0 && y >= 0 && x < width && y < height);
        let Some((x, y)) = inside else {
            return Err(error(
                "MAP_GEOMETRY_OUT_OF_BOUNDS",
                "Normal adjacency pixel transfer is outside the active province raster",
                json!({ "x": transfer["x"], "y": transfer["y"] }),
            ));
        };
        let offset = (y * width + x) as usize;
        if !seen.insert(offset) {
            return Err(error(
                "MAP_NORMAL_ADJACENCY_TRANSFER_DUPLICATE",
                "Normal adjacency pixel transfers must have unique coordinates",
                json!({ "x": x, "y": y }),
            ));
        }
        let source = integer("sourceProvinceId").unwrap_or(-1);
        let target = integer("targetProvinceId").unwrap_or(-1);
        if source == target || index.definition(source).is_none() || index.definition(target).is_none() {
            return Err(error(
                "MAP_NORMAL_ADJACENCY_TRANSFER_PROVINCE_INVALID",
                "Normal adjacency transfer source and target must be different existing provinces",
                transfer.clone(),
            ));
        }
        let with = |key: &str, value: Value| {
            let mut details = transfer.clone();
            details[key] = value;
            details
        };
        if ![from, to].contains(&source) && ![from, to].contains(&target) {
            let mut details = with("from", json!(from));
            details["to"] = json!(to);
            return Err(error(
                "MAP_NORMAL_ADJACENCY_TRANSFER_UNRELATED",
                "Every normal adjacency transfer must involve at least one requested endpoint",
                details,
            ));
        }
        let observed = i64::from(raster.id_at(offset));
        if observed != source {
            return Err(error(
                "MAP_NORMAL_ADJACENCY_TRANSFER_SOURCE_MISMATCH",
                "Normal adjacency transfer source does not match the active province raster",
                with("observedProvinceId", json!(observed)),
            ));
        }
        let Some(definition) = index.definition(target) else {
            return Err(MapError::plain("MAP_NORMAL_ADJACENCY_TRANSFER_PROVINCE_INVALID", "Normal adjacency transfer target province does not exist"));
        };
        writes.push((offset, definition.color));
    }
    let next = bitmap.with_rgb_changes(writes)?;
    let bounds = changed_bounds(bitmap, &next)?.ok_or_else(|| geometry_required("Normal adjacency pixel transfers do not change the province raster"))?;
    let file =
        index.province_bitmap_file.map(|at| index.file(at)).ok_or_else(|| MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Province bitmap file is missing"))?;
    changes.add(&file.relative_path, Some(next.encode()?), &op.id, "image/bmp");
    let proposed = current_index(base, changes)?;
    let actual = proposed.raster.as_ref().is_some_and(|r| r.adjacent(from, to));
    if actual != adding {
        return Err(error(
            "MAP_NORMAL_ADJACENCY_RESULT_MISMATCH",
            "Exact pixel transfers did not produce the requested normal adjacency result",
            json!({ "from": from, "to": to, "expectedAfter": adding, "actualAfter": actual, "changedPixels": bounds.count }),
        ));
    }
    Ok(Some(bounds))
}
