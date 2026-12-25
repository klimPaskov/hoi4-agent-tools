//! The searchable map catalog, catalog search and coordinate lookup.
//!
//! Ported from `src/hoi4_agent_tools/map/catalog.ts` (`buildMapCatalog`, `searchMapCatalog`,
//! `lookupMapCoordinate`) at commit `b55a8aad`. Every list keeps the TypeScript order, and every
//! number the TypeScript float arithmetic, so the catalog artifact is byte-equal.

use std::collections::{BTreeSet, HashMap};

use hoi4_core::canonical::compare_code_units;
use serde_json::{Map, Value, json};

use crate::model::{LocalisationRecord, MapIndex, OrderedMap};

/// A JSON number as JavaScript writes it: integral values without a fraction.
pub fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        if value == 0.0 {
            return json!(0);
        }
        return json!(value as i64);
    }
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `localisedValues`: the values of one key, by language, load order, path and line.
fn localised_values(index: &MapIndex, entries: &[&LocalisationRecord]) -> Vec<Value> {
    let mut sorted: Vec<&&LocalisationRecord> = entries.iter().collect();
    sorted.sort_by(|a, b| {
        let (fa, fb) = (index.file(a.file), index.file(b.file));
        compare_code_units(&a.language, &b.language)
            .then(fa.load_order.cmp(&fb.load_order))
            .then_with(|| compare_code_units(&fa.display_path, &fb.display_path))
            .then(a.line.cmp(&b.line))
    });
    sorted.iter().map(|e| json!({ "language": e.language, "value": e.value, "sourcePath": index.file(e.file).display_path, "line": e.line })).collect()
}

/// `resolvedName`: the first key with values, named by its last English value.
fn resolved_name(index: &MapIndex, by_key: &HashMap<&str, Vec<&LocalisationRecord>>, keys: &[String], fallback: &str) -> Value {
    for key in keys {
        let values = localised_values(index, by_key.get(key.as_str()).map_or(&[][..], Vec::as_slice));
        if values.is_empty() {
            continue;
        }
        let english = values.iter().rev().find(|v| v["language"] == "l_english");
        let display = english.or(values.last()).map_or_else(|| json!(fallback), |v| v["value"].clone());
        return json!({ "key": key, "displayName": display, "values": values });
    }
    let key = keys.first().cloned().unwrap_or_else(|| fallback.to_string());
    json!({ "key": key, "displayName": fallback, "values": [] })
}

/// `aggregateGeometry`: the pixel-weighted geometry of provinces, or null without pixels.
pub fn aggregate_geometry(index: &MapIndex, province_ids: &[i64]) -> Value {
    let Some(raster) = index.raster.as_ref() else { return Value::Null };
    let geometries: Vec<_> = province_ids.iter().filter_map(|&id| raster.geometry(id)).collect();
    if geometries.is_empty() {
        return Value::Null;
    }
    let pixel_count: f64 = geometries.iter().fold(0.0, |total, g| total + g.count as f64);
    if pixel_count <= 0.0 {
        return Value::Null;
    }
    let center_x = geometries.iter().fold(0.0, |total, g| total + (g.sum_x as f64 / g.count as f64) * g.count as f64) / pixel_count;
    let center_y = geometries.iter().fold(0.0, |total, g| total + (g.sum_y as f64 / g.count as f64) * g.count as f64) / pixel_count;
    json!({
        "pixelCount": num(pixel_count),
        "minX": geometries.iter().map(|g| g.min_x).min(),
        "minY": geometries.iter().map(|g| g.min_y).min(),
        "maxX": geometries.iter().map(|g| g.max_x).max(),
        "maxY": geometries.iter().map(|g| g.max_y).max(),
        "centerX": num(center_x),
        "centerY": num(center_y),
        "mapX": num(center_x),
        "mapZ": num(f64::from(raster.height()) - 1.0 - center_y),
    })
}

/// One province's geometry as the TypeScript `ProvinceGeometry` (`id` first).
pub fn province_geometry(index: &MapIndex, id: i64) -> Value {
    match index.raster.as_ref().and_then(|r| r.geometry(id)) {
        None => Value::Null,
        Some(g) => json!({
            "id": g.id,
            "pixelCount": g.count,
            "minX": g.min_x,
            "minY": g.min_y,
            "maxX": g.max_x,
            "maxY": g.max_y,
            "centerX": num(g.sum_x as f64 / g.count as f64),
            "centerY": num(g.sum_y as f64 / g.count as f64),
        }),
    }
}

/// `sortedObject`.
fn sorted_object(values: &OrderedMap<String, f64>) -> Value {
    let mut entries: Vec<(&String, &f64)> = values.iter().collect();
    entries.sort_by(|a, b| compare_code_units(a.0, b.0));
    let mut object = Map::new();
    for (key, value) in entries {
        object.insert(key.clone(), num(*value));
    }
    Value::Object(object)
}

/// `Object.fromEntries` of a map in its insertion order.
pub fn object_in_order(values: &OrderedMap<String, f64>) -> Value {
    let mut object = Map::new();
    for (key, value) in values.iter() {
        object.insert(key.clone(), num(*value));
    }
    Value::Object(object)
}

fn sorted_unique(values: impl IntoIterator<Item = i64>) -> Vec<i64> {
    values.into_iter().collect::<BTreeSet<_>>().into_iter().collect()
}

/// `buildMapCatalog`.
pub fn build_catalog(index: &MapIndex) -> Value {
    let raster = index.raster.as_ref();
    let mut by_key: HashMap<&str, Vec<&LocalisationRecord>> = HashMap::new();
    for entry in &index.localisation_entries {
        by_key.entry(entry.key.as_str()).or_default().push(entry);
    }
    let mut port_by_province = HashMap::new();
    for port in &index.ports {
        port_by_province.insert(port.province_id, port);
    }
    let mut supply_levels: HashMap<i64, Vec<i64>> = HashMap::new();
    for node in &index.supply_nodes {
        supply_levels.entry(node.province_id).or_default().push(node.level);
    }
    let mut building_positions: HashMap<i64, Vec<usize>> = HashMap::new();
    for (ordinal, position) in index.building_positions.iter().enumerate() {
        if let Some(province) = index.province_at(position.x, position.z) {
            building_positions.entry(province).or_default().push(ordinal);
        }
    }
    // Unit positions name their province by number, which may be fractional or negative.
    let mut unit_positions: HashMap<u64, Vec<usize>> = HashMap::new();
    for (ordinal, position) in index.unit_positions.iter().enumerate() {
        unit_positions.entry(position.province_id.to_bits()).or_default().push(ordinal);
    }
    let mut railway_ordinals: HashMap<i64, Vec<usize>> = HashMap::new();
    for (ordinal, railway) in index.railways.iter().enumerate() {
        let mut seen = BTreeSet::new();
        for &province in &railway.provinces {
            if seen.insert(province) {
                railway_ordinals.entry(province).or_default().push(ordinal);
            }
        }
    }
    let mut adjacency_ordinals: HashMap<u64, Vec<usize>> = HashMap::new();
    for (ordinal, adjacency) in index.adjacencies.iter().enumerate() {
        // `new Set([from, to, through])`, without the negative placeholders; -0 equals 0.
        let mut seen: Vec<f64> = Vec::new();
        for province in [adjacency.from, adjacency.to, adjacency.through] {
            let key = if province == 0.0 { 0.0 } else { province };
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            if key < 0.0 {
                continue;
            }
            adjacency_ordinals.entry(key.to_bits()).or_default().push(ordinal);
        }
    }

    let mut definitions: Vec<_> = index.definitions.iter().collect();
    definitions.sort_by_key(|d| d.id);
    let provinces: Vec<Value> = definitions
        .iter()
        .map(|definition| {
            let id = definition.id;
            let port = port_by_province.get(&id);
            let mut neighbours: Vec<i64> = raster.and_then(|r| r.neighbours(id)).map(|n| n.iter().copied().collect()).unwrap_or_default();
            neighbours.sort_unstable();
            json!({
                "kind": "province",
                "id": id,
                "name": resolved_name(index, &by_key, &[format!("PROV{id}"), format!("VICTORY_POINTS_{id}")], &format!("Province {id}")),
                "definition": {
                    "color": { "r": definition.color.r, "g": definition.color.g, "b": definition.color.b },
                    "type": definition.kind,
                    "coastal": definition.coastal,
                    "terrain": definition.terrain,
                    "continent": definition.continent,
                    "sourcePath": index.documents[definition.document].path,
                    "line": definition.line,
                },
                "geometry": aggregate_geometry(index, &[id]),
                "stateIds": index.states_of(id).iter().map(|&s| index.states[s].id).collect::<Vec<_>>(),
                "regionIds": index.regions_of(id).iter().map(|&r| index.regions[r].id).collect::<Vec<_>>(),
                "neighborProvinceIds": neighbours,
                "victoryPoints": index.victory_points_by_province.get(&id).map_or_else(Vec::new, |points| points.iter().map(|p| json!({ "stateId": p.state_id, "value": num(p.value) })).collect()),
                "provinceBuildings": index.province_buildings_by_province.get(&id).map_or_else(Vec::new, |states| states.iter().map(|&s| {
                    let state = &index.states[s];
                    json!({ "stateId": state.id, "buildings": state.province_buildings.get(&id).map_or_else(|| json!({}), sorted_object) })
                }).collect()),
                "port": port.map_or(Value::Null, |port| json!({
                    "stateId": port.state_id,
                    "level": num(port.level),
                    "coastal": port.coastal,
                    "adjacentSeaProvinceIds": port.adjacent_sea_province_ids.iter().map(|&v| num(v)).collect::<Vec<_>>(),
                })),
                "supplyNodeLevels": supply_levels.get(&id).cloned().unwrap_or_default(),
                "railwayOrdinals": railway_ordinals.get(&id).cloned().unwrap_or_default(),
                "specialAdjacencyOrdinals": adjacency_ordinals.get(&(id as f64).to_bits()).cloned().unwrap_or_default(),
                "buildingPositionOrdinals": building_positions.get(&id).cloned().unwrap_or_default(),
                "unitPositionOrdinals": unit_positions.get(&(id as f64).to_bits()).cloned().unwrap_or_default(),
            })
        })
        .collect();

    let mut state_order: Vec<usize> = (0..index.states.len()).collect();
    state_order.sort_by_key(|&s| index.states[s].id);
    let states: Vec<Value> = state_order
        .iter()
        .map(|&s| {
            let state = &index.states[s];
            let mut cores = state.cores.clone();
            cores.sort_by(|a, b| compare_code_units(a, b));
            let mut claims = state.claims.clone();
            claims.sort_by(|a, b| compare_code_units(a, b));
            let mut points: Vec<_> = state.victory_points.iter().collect();
            points.sort_by(|a, b| a.province_id.cmp(&b.province_id).then(a.value.total_cmp(&b.value)));
            let mut province_buildings: Vec<(&i64, &OrderedMap<String, f64>)> = state.province_buildings.iter().collect();
            province_buildings.sort_by_key(|(id, _)| **id);
            let mut buildings = Map::new();
            for (province, values) in province_buildings {
                buildings.insert(province.to_string(), sorted_object(values));
            }
            json!({
                "kind": "state",
                "id": state.id,
                "name": resolved_name(index, &by_key, std::slice::from_ref(&state.name), &state.name),
                "geometry": aggregate_geometry(index, &state.provinces),
                "capital": state.capital,
                "manpower": num(state.manpower),
                "category": state.category,
                "provinceIds": sorted_list(&state.provinces),
                "regionIds": sorted_unique(state.provinces.iter().flat_map(|&p| index.regions_of(p).iter().map(|&r| index.regions[r].id))),
                "resources": sorted_object(&state.resources),
                "owner": state.owner,
                "controller": state.controller,
                "cores": cores,
                "claims": claims,
                "victoryPoints": points.iter().map(|p| json!({ "provinceId": p.province_id, "value": num(p.value) })).collect::<Vec<_>>(),
                "stateBuildings": sorted_object(&state.state_buildings),
                "provinceBuildings": Value::Object(buildings),
                "sourcePath": state.path,
                "sourceLine": state.location.start.line,
            })
        })
        .collect();

    let mut region_order: Vec<usize> = (0..index.regions.len()).collect();
    region_order.sort_by_key(|&r| index.regions[r].id);
    let regions: Vec<Value> = region_order
        .iter()
        .map(|&r| {
            let region = &index.regions[r];
            json!({
                "kind": "strategic-region",
                "id": region.id,
                "name": resolved_name(index, &by_key, std::slice::from_ref(&region.name), &region.name),
                "geometry": aggregate_geometry(index, &region.provinces),
                "provinceIds": sorted_list(&region.provinces),
                "stateIds": sorted_unique(region.provinces.iter().flat_map(|&p| index.states_of(p).iter().map(|&s| index.states[s].id))),
                "navalTerrain": region.naval_terrain,
                "sourcePath": region.path,
                "sourceLine": region.location.start.line,
            })
        })
        .collect();

    let mut normal: Vec<(i64, i64)> = Vec::new();
    if let Some(raster) = raster {
        for (from, neighbours) in &raster.inner.adjacency {
            let mut seen = BTreeSet::new();
            for &to in neighbours {
                if *from < to && seen.insert(to) {
                    normal.push((*from, to));
                }
            }
        }
    }
    normal.sort_unstable();

    let mut victory_points: Vec<(i64, i64, f64)> =
        index.victory_points_by_province.iter().flat_map(|(_, points)| points.iter().map(|p| (p.state_id, p.province_id, p.value))).collect();
    victory_points.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.total_cmp(&b.2)));
    let mut locators: Vec<_> = index.entity_locators.iter().collect();
    locators.sort_by(|a, b| compare_code_units(&a.entity, &b.entity).then_with(|| compare_code_units(&a.name, &b.name)));
    let doc = |id: usize| index.documents[id].path.clone();
    let (width, height) = raster.map_or((0, 0), |r| (r.width(), r.height()));
    json!({
        "schemaVersion": 2,
        "dimensions": { "width": width, "height": height },
        "coordinateSystems": {
            "pixel": { "origin": "top-left", "xDirection": "right", "yDirection": "down" },
            "map": { "origin": "bottom-left", "xDirection": "right", "zDirection": "up" },
        },
        "counts": {
            "provinces": provinces.len(),
            "states": states.len(),
            "strategicRegions": regions.len(),
            "normalAdjacencies": normal.len(),
            "specialAdjacencies": index.adjacencies.len(),
            "supplyNodes": index.supply_nodes.len(),
            "railways": index.railways.len(),
            "ports": index.ports.len(),
            "victoryPoints": victory_points.len(),
            "buildingPositions": index.building_positions.len(),
            "unitPositions": index.unit_positions.len(),
            "weatherPositions": index.weather_positions.len(),
            "entityLocators": index.entity_locators.len(),
        },
        "provinces": provinces,
        "states": states,
        "strategicRegions": regions,
        "normalAdjacencies": normal.iter().map(|(from, to)| json!({ "from": from, "to": to })).collect::<Vec<_>>(),
        "specialAdjacencies": index.adjacencies.iter().enumerate().map(|(ordinal, a)| json!({
            "ordinal": ordinal,
            "from": num(a.from),
            "to": num(a.to),
            "type": a.kind,
            "through": num(a.through),
            "startX": num(a.start_x),
            "startY": num(a.start_y),
            "stopX": num(a.stop_x),
            "stopY": num(a.stop_y),
            "rule": a.rule,
            "comment": a.comment,
            "sourcePath": doc(a.document),
            "line": a.line,
        })).collect::<Vec<_>>(),
        "supplyNodes": index.supply_nodes.iter().enumerate().map(|(ordinal, n)| json!({
            "ordinal": ordinal, "level": n.level, "provinceId": n.province_id, "sourcePath": doc(n.document), "line": n.line,
        })).collect::<Vec<_>>(),
        "railways": index.railways.iter().enumerate().map(|(ordinal, r)| json!({
            "ordinal": ordinal, "level": r.level, "declaredCount": r.declared_count, "provinceIds": r.provinces, "sourcePath": doc(r.document), "line": r.line,
        })).collect::<Vec<_>>(),
        "ports": index.ports.iter().map(|p| json!({
            "stateId": p.state_id,
            "provinceId": p.province_id,
            "level": num(p.level),
            "coastal": p.coastal,
            "adjacentSeaProvinceIds": p.adjacent_sea_province_ids.iter().map(|&v| num(v)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "victoryPoints": victory_points.iter().map(|(state, province, value)| json!({ "stateId": state, "provinceId": province, "value": num(*value) })).collect::<Vec<_>>(),
        "buildingPositions": index.building_positions.iter().enumerate().map(|(ordinal, p)| json!({
            "ordinal": ordinal,
            "stateId": p.state_id,
            "building": p.building,
            "x": num(p.x), "y": num(p.y), "z": num(p.z),
            "rotation": num(p.rotation),
            "adjacentSeaProvince": num(p.adjacent_sea_province),
            "sourcePath": doc(p.document),
            "line": p.line,
        })).collect::<Vec<_>>(),
        "unitPositions": index.unit_positions.iter().enumerate().map(|(ordinal, p)| json!({
            "ordinal": ordinal,
            "provinceId": num(p.province_id),
            "type": num(p.kind),
            "x": num(p.x), "y": num(p.y), "z": num(p.z),
            "rotation": num(p.rotation),
            "offset": num(p.offset),
            "sourcePath": doc(p.document),
            "line": p.line,
        })).collect::<Vec<_>>(),
        "weatherPositions": index.weather_positions.iter().enumerate().map(|(ordinal, p)| json!({
            "ordinal": ordinal,
            "strategicRegionId": p.strategic_region_id,
            "x": num(p.x), "y": num(p.y), "z": num(p.z),
            "size": p.size,
            "sourcePath": doc(p.document),
            "line": p.line,
        })).collect::<Vec<_>>(),
        "entityLocators": locators.iter().map(|l| json!({
            "entity": l.entity, "name": l.name, "position": l.position.iter().map(|&v| num(v)).collect::<Vec<_>>(), "sourcePath": l.path,
        })).collect::<Vec<_>>(),
    })
}

fn sorted_list(values: &[i64]) -> Vec<i64> {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted
}

/// `toLocaleLowerCase('en-US')`.
fn lower(text: &str) -> String {
    text.to_lowercase()
}

/// `searchScore`: 0 for an exact match, 1 for a prefix, 2 for a substring.
fn search_score(query: &str, id: i64, key: &str, display: &str, alternatives: &[String]) -> Option<u8> {
    let id_text = id.to_string();
    let (key, display) = (lower(key), lower(display));
    if query == id_text || query == key || query == display || alternatives.iter().any(|a| a == query) {
        return Some(0);
    }
    if id_text.starts_with(query) || key.starts_with(query) || display.starts_with(query) || alternatives.iter().any(|a| a.starts_with(query)) {
        return Some(1);
    }
    if key.contains(query) || display.contains(query) || alternatives.iter().any(|a| a.contains(query)) {
        return Some(2);
    }
    None
}

/// `trim` of JavaScript: white space and line terminators at both ends.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `searchMapCatalog`: the best matches first, then by kind and id.
pub fn search_catalog(catalog: &Value, query: &str, limit: usize) -> Vec<Value> {
    let normalized = lower(js_trim(query));
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut results: Vec<(u8, &str, i64, Value)> = Vec::new();
    for (list, kind) in [("provinces", "province"), ("states", "state"), ("strategicRegions", "strategic-region")] {
        for entry in catalog[list].as_array().map_or(&[][..], Vec::as_slice) {
            let id = entry["id"].as_i64().unwrap_or_default();
            let name = &entry["name"];
            let key = name["key"].as_str().unwrap_or_default();
            let display = name["displayName"].as_str().unwrap_or_default();
            let alternatives: Vec<String> =
                name["values"].as_array().map_or_else(Vec::new, |values| values.iter().filter_map(|v| v["value"].as_str()).map(lower).collect());
            let Some(score) = search_score(&normalized, id, key, display, &alternatives) else { continue };
            results.push((
                score,
                kind,
                id,
                json!({ "kind": kind, "id": id, "key": key, "displayName": display, "geometry": entry["geometry"], "score": score }),
            ));
        }
    }
    results.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| compare_code_units(a.1, b.1)).then(a.2.cmp(&b.2)));
    results.into_iter().take(limit).map(|(_, _, _, value)| value).collect()
}

/// `lookupMapCoordinate`: what a pixel or map coordinate falls in.
pub fn lookup_coordinate(index: &MapIndex, coordinate: &Value) -> Value {
    let raster = index.raster.as_ref();
    let kind = coordinate["kind"].as_str().unwrap_or_default();
    let x = coordinate["x"].as_f64().unwrap_or(f64::NAN);
    let pixel = if kind == "pixel" {
        Some((x.floor(), coordinate["y"].as_f64().unwrap_or(f64::NAN).floor()))
    } else {
        raster.map(|r| (x.floor(), f64::from(r.height()) - 1.0 - coordinate["z"].as_f64().unwrap_or(f64::NAN).floor()))
    };
    let empty = |pixel: Value| json!({ "coordinate": coordinate, "pixel": pixel, "provinceId": null, "stateIds": [], "regionIds": [] });
    let (Some(raster), Some((px, py))) = (raster, pixel) else { return empty(Value::Null) };
    if !(px >= 0.0 && py >= 0.0 && px < f64::from(raster.width()) && py < f64::from(raster.height())) {
        return empty(Value::Null);
    }
    let pixel_value = json!({ "x": num(px), "y": num(py) });
    let id = raster.id_at(py as usize * raster.width() as usize + px as usize);
    if id < 0 {
        return empty(pixel_value);
    }
    let id = i64::from(id);
    json!({
        "coordinate": coordinate,
        "pixel": pixel_value,
        "provinceId": id,
        "stateIds": index.states_of(id).iter().map(|&s| index.states[s].id).collect::<Vec<_>>(),
        "regionIds": index.regions_of(id).iter().map(|&r| index.regions[r].id).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_as_javascript_writes_them() {
        assert_eq!(num(3.0), json!(3));
        assert_eq!(num(-0.0), json!(0));
        assert_eq!(num(2.5), json!(2.5));
    }

    #[test]
    fn scores_exact_prefix_and_substring_matches() {
        assert_eq!(search_score("12", 12, "PROV12", "Berlin", &[]), Some(0));
        assert_eq!(search_score("ber", 12, "PROV12", "Berlin", &[]), Some(1));
        assert_eq!(search_score("rli", 12, "PROV12", "Berlin", &[]), Some(2));
        assert_eq!(search_score("paris", 12, "PROV12", "Berlin", &["paris".into()]), Some(0));
        assert_eq!(search_score("rome", 12, "PROV12", "Berlin", &[]), None);
    }
}
