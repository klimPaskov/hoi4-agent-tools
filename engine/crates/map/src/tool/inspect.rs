//! `tool.map_inspect`: find provinces, states and regions, look up coordinates, export province
//! row runs and validate the map.
//!
//! Ported from `src/hoi4_agent_tools/map/tool-operations.ts` (`inspectMap`, `inlineMatches`,
//! `assertKnownMapEntities`, `selectedMapEntities`, `mapArtifactSourceEvidence`) and
//! `src/hoi4_agent_tools/map/service.ts` (`exportProvinceGeometryRowRuns`), commit `b55a8aad`.
//!
//! Ported so far: the lookup (`lookupOnly`), the full inspection with validation, catalog,
//! matches, selected records, province row runs, the overview render and the baseline
//! fingerprint, and the rendered views (`renderMapView`). Not ported yet, and refused with
//! `MAP_TOOL_PART_NOT_PORTED` so a caller never gets a silently smaller answer: `references`,
//! `quality`, `lands`, `allocationRequests` and the `border-quality` overlay.

use std::collections::{BTreeMap, BTreeSet};

use hoi4_artifacts::image::RenderBudget;
use hoi4_core::canonical::{canonical_json, hash_canonical, sha256_hex};
use hoi4_core::diagnostics::{Diagnostic, Severity, sort_diagnostics};
use hoi4_core::files::ScannedFile;
use serde_json::{Map, Value, json};

use super::artifacts::{ArtifactPublisher, PendingArtifact, source_evidence};
use super::catalog::{build_catalog, lookup_coordinate, num, object_in_order, province_geometry, search_catalog};
use super::look::{record_text, render_look};
use super::render::{RenderOptions, render_map, tile_value};
use super::result::{ToolContext, service_result};
use super::scan::{MapWorkspace, ScanParts, ScannedSources, scan_revision, scan_sources};
use crate::baseline::{FingerprintSource, fingerprint};
use crate::model::{MapError, MapIndex};
use crate::quality::inspect::{allocation_previews, border_quality_artifact, inspect_border_quality, inspect_natural_lands, natural_lands_artifact};
use crate::references::script_refs::map_script_consistency;
use crate::validate;

/// `INLINE_MATCH_LIMIT`: matches named inline, so a lookup answers without its artifact.
const INLINE_MATCH_LIMIT: usize = 20;
/// `MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT`.
pub const MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT: usize = 32;
/// `MAP_SELECTED_PIXEL_LIMIT`.
pub const MAP_SELECTED_PIXEL_LIMIT: u64 = 1_000_000;
/// `MAP_SELECTED_OFFSET_BYTES`.
const MAP_SELECTED_OFFSET_BYTES: u64 = 4;
/// `MAP_VIEW_FIELDS`.
pub const MAP_VIEW_FIELDS: [&str; 5] = ["layer", "overlays", "scale", "tile", "area"];

/// The inspect arguments after the schema's defaults.
#[derive(Debug)]
pub struct InspectRequest {
    pub province_ids: Vec<i64>,
    pub state_ids: Vec<i64>,
    pub region_ids: Vec<i64>,
    pub query: Option<String>,
    pub query_limit: usize,
    pub coordinates: Vec<Value>,
    pub lookup_only: bool,
    pub include_overview: bool,
    pub allocation_requests: Vec<Value>,
    pub references: bool,
    pub quality: bool,
    pub quality_scope: Option<Value>,
    pub lands: bool,
    pub land_options: Option<Value>,
}

fn ids(arguments: &Value, key: &str) -> Vec<i64> {
    arguments[key].as_array().map_or_else(Vec::new, |items| items.iter().filter_map(Value::as_i64).collect())
}

fn flag(arguments: &Value, key: &str, fallback: bool) -> bool {
    arguments[key].as_bool().unwrap_or(fallback)
}

impl InspectRequest {
    /// The arguments as `mapInspectRequestSchema` leaves them, defaults applied.
    pub fn from_arguments(arguments: &Value) -> Self {
        Self {
            province_ids: ids(arguments, "provinceIds"),
            state_ids: ids(arguments, "stateIds"),
            region_ids: ids(arguments, "regionIds"),
            query: arguments["query"].as_str().map(str::to_string),
            query_limit: arguments["queryLimit"].as_u64().map_or(100, |v| v as usize),
            coordinates: arguments["coordinates"].as_array().cloned().unwrap_or_default(),
            lookup_only: flag(arguments, "lookupOnly", false),
            include_overview: flag(arguments, "includeOverview", true),
            allocation_requests: arguments["allocationRequests"].as_array().cloned().unwrap_or_default(),
            references: flag(arguments, "references", false),
            quality: flag(arguments, "quality", false),
            quality_scope: arguments.get("qualityScope").filter(|v| !v.is_null()).cloned(),
            lands: flag(arguments, "lands", false),
            land_options: arguments.get("landOptions").filter(|v| !v.is_null()).cloned(),
        }
    }
}

/// `assertKnownMapEntities`: a selection that names only unknown ids is not-found.
fn assert_known_entities(index: &MapIndex, request: &InspectRequest) -> Result<(), MapError> {
    let unique = |values: &[i64]| {
        values.iter().copied().fold(Vec::new(), |mut out: Vec<i64>, v| {
            if !out.contains(&v) {
                out.push(v);
            }
            out
        })
    };
    let (states, provinces, regions) = (unique(&request.state_ids), unique(&request.province_ids), unique(&request.region_ids));
    let unknown_states: Vec<i64> = states.iter().copied().filter(|&id| index.state(id).is_none()).collect();
    let unknown_provinces: Vec<i64> = provinces.iter().copied().filter(|&id| index.definition(id).is_none()).collect();
    let unknown_regions: Vec<i64> = regions.iter().copied().filter(|&id| index.region(id).is_none()).collect();
    let requested = states.len() + provinces.len() + regions.len();
    let unknown = unknown_states.len() + unknown_provinces.len() + unknown_regions.len();
    if requested == 0 || unknown < requested {
        return Ok(());
    }
    let highest = |ids: &mut dyn Iterator<Item = i64>| ids.fold(0, |value, id| if id > value { id } else { value });
    let parts = [
        ("state", &unknown_states, highest(&mut index.state_ids())),
        ("province", &unknown_provinces, highest(&mut index.definition_ids())),
        ("strategic region", &unknown_regions, highest(&mut index.region_ids())),
    ];
    let named: Vec<String> = parts
        .iter()
        .filter(|(_, ids, _)| !ids.is_empty())
        .map(|(kind, ids, highest)| {
            let list: Vec<String> = ids.iter().take(16).map(i64::to_string).collect();
            let more = if ids.len() > 16 { " and more" } else { "" };
            format!("{kind} {}{more} (the highest {kind} id is {highest})", list.join(", "))
        })
        .collect();
    Err(MapError::new(
        "MAP_ENTITY_ID_NOT_FOUND",
        format!("The map defines no {}", named.join("; no ")),
        json!({
            "stateIds": unknown_states.iter().take(64).collect::<Vec<_>>(),
            "provinceIds": unknown_provinces.iter().take(64).collect::<Vec<_>>(),
            "regionIds": unknown_regions.iter().take(64).collect::<Vec<_>>(),
        }),
    ))
}

fn sorted_unique(values: &[i64]) -> Vec<i64> {
    values.iter().copied().collect::<BTreeSet<_>>().into_iter().collect()
}

/// `selectedMapEntities`.
fn selected_entities(index: &MapIndex, request: &InspectRequest) -> Value {
    let provinces: Vec<Value> = sorted_unique(&request.province_ids)
        .into_iter()
        .map(|id| {
            let definition = index.definition(id).map_or(Value::Null, |d| {
                json!({ "color": { "r": d.color.r, "g": d.color.g, "b": d.color.b }, "type": d.kind, "coastal": d.coastal, "terrain": d.terrain, "continent": d.continent })
            });
            let port = index.ports.iter().find(|p| p.province_id == id).map_or(Value::Null, |port| {
                json!({
                    "stateId": port.state_id,
                    "provinceId": port.province_id,
                    "level": num(port.level),
                    "coastal": port.coastal,
                    "adjacentSeaProvinceIds": port.adjacent_sea_province_ids.iter().map(|&v| num(v)).collect::<Vec<_>>(),
                    "positions": port.positions.iter().map(|&p| {
                        let position = &index.building_positions[p];
                        json!({
                            "stateId": position.state_id,
                            "building": position.building,
                            "x": num(position.x), "y": num(position.y), "z": num(position.z),
                            "rotation": num(position.rotation),
                            "adjacentSeaProvince": num(position.adjacent_sea_province),
                        })
                    }).collect::<Vec<_>>(),
                })
            });
            json!({
                "id": id,
                "definition": definition,
                "geometry": province_geometry(index, id),
                "stateIds": index.states_of(id).iter().map(|&s| index.states[s].id).collect::<Vec<_>>(),
                "regionIds": index.regions_of(id).iter().map(|&r| index.regions[r].id).collect::<Vec<_>>(),
                "victoryPoints": index.victory_points_by_province.get(&id).map_or_else(Vec::new, |points| points.iter().map(|p| json!({ "stateId": p.state_id, "value": num(p.value) })).collect()),
                "provinceBuildings": index.province_buildings_by_province.get(&id).map_or_else(Vec::new, |states| states.iter().map(|&s| {
                    let state = &index.states[s];
                    json!({ "stateId": state.id, "buildings": state.province_buildings.get(&id).map_or_else(|| json!({}), object_in_order) })
                }).collect()),
                "port": port,
            })
        })
        .collect();
    let states: Vec<Value> = sorted_unique(&request.state_ids)
        .into_iter()
        .map(|id| match index.state(id) {
            None => json!({ "id": id, "value": null }),
            Some(state) => {
                let mut buildings = Map::new();
                for (province, values) in state.province_buildings.iter() {
                    buildings.insert(province.to_string(), object_in_order(values));
                }
                json!({ "id": id, "value": {
                    "name": state.name,
                    "capital": state.capital,
                    "manpower": num(state.manpower),
                    "category": state.category,
                    "provinces": state.provinces,
                    "resources": object_in_order(&state.resources),
                    "owner": state.owner,
                    "controller": state.controller,
                    "cores": state.cores,
                    "claims": state.claims,
                    "victoryPoints": state.victory_points.iter().map(|p| json!({ "provinceId": p.province_id, "value": num(p.value) })).collect::<Vec<_>>(),
                    "stateBuildings": object_in_order(&state.state_buildings),
                    "provinceBuildings": Value::Object(buildings),
                } })
            }
        })
        .collect();
    let regions: Vec<Value> = sorted_unique(&request.region_ids)
        .into_iter()
        .map(|id| match index.region(id) {
            None => json!({ "id": id, "value": null }),
            Some(region) => json!({ "id": id, "value": { "name": region.name, "provinces": region.provinces, "navalTerrain": region.naval_terrain } }),
        })
        .collect();
    json!({ "provinces": provinces, "states": states, "regions": regions })
}

/// `inlineMatches`.
fn inline_matches(data: &mut Map<String, Value>, query_matches: &[Value], coordinate_matches: &[Value]) {
    if !query_matches.is_empty() {
        let matches: Vec<Value> = query_matches
            .iter()
            .take(INLINE_MATCH_LIMIT)
            .map(|m| json!({ "kind": m["kind"], "id": m["id"], "key": m["key"], "name": m["displayName"] }))
            .collect();
        data.insert("matches".into(), Value::Array(matches));
    }
    if !coordinate_matches.is_empty() {
        let truncated = |value: &Value| Value::Array(value.as_array().map_or_else(Vec::new, |ids| ids.iter().take(16).cloned().collect()));
        let matches: Vec<Value> = coordinate_matches
            .iter()
            .take(INLINE_MATCH_LIMIT)
            .map(|m| json!({ "provinceId": m["provinceId"], "stateIds": truncated(&m["stateIds"]), "regionIds": truncated(&m["regionIds"]) }))
            .collect();
        data.insert("coordinateMatches".into(), Value::Array(matches));
    }
}

/// `exportProvinceGeometryRowRuns`: the maximal row runs of the requested provinces, in raster order.
pub fn export_row_runs(index: &MapIndex, province_ids: &[i64]) -> Result<Value, MapError> {
    if province_ids.len() > MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT {
        return Err(MapError::new(
            "MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT",
            format!("Province geometry inspection accepts at most {MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT} IDs"),
            json!({ "requestedProvinceCount": province_ids.len(), "maximumProvinceCount": MAP_PROVINCE_GEOMETRY_SELECTOR_LIMIT }),
        ));
    }
    if province_ids.iter().any(|&id| id < 0) {
        return Err(MapError::plain("MAP_PROVINCE_GEOMETRY_SELECTOR_INVALID", "Province geometry inspection IDs must be non-negative safe integers"));
    }
    let Some(raster) = index.raster.as_ref() else {
        return Err(MapError::plain("MAP_PROVINCE_BITMAP_MISSING", "Exact province geometry inspection requires provinces.bmp"));
    };
    let requested = sorted_unique(province_ids);
    let unknown: Vec<i64> = requested.iter().copied().filter(|&id| index.definition(id).is_none()).collect();
    let missing: Vec<i64> = requested.iter().copied().filter(|&id| index.definition(id).is_some() && raster.geometry(id).is_none()).collect();
    let exportable: Vec<i64> = requested.iter().copied().filter(|&id| index.definition(id).is_some() && raster.geometry(id).is_some()).collect();
    let mut pixel_count = 0u64;
    for &id in &exportable {
        pixel_count += raster.geometry(id).map_or(0, |g| g.count);
        if pixel_count > MAP_SELECTED_PIXEL_LIMIT {
            return Err(MapError::new(
                "MAP_SELECTED_PIXEL_BUDGET_BLOCKED",
                "Province geometry export exceeds the fixed selected-pixel memory budget",
                json!({
                    "source": "Province geometry export",
                    "selectedPixels": pixel_count,
                    "maximumSelectedPixels": MAP_SELECTED_PIXEL_LIMIT,
                    "maximumOffsetBytes": MAP_SELECTED_PIXEL_LIMIT * MAP_SELECTED_OFFSET_BYTES,
                }),
            ));
        }
    }
    let mut runs: BTreeMap<i64, Vec<[u32; 3]>> = exportable.iter().map(|&id| (id, Vec::new())).collect();
    let (width, height) = (raster.width() as usize, raster.height() as usize);
    let ids = &raster.inner.province_ids;
    for y in 0..height {
        let row = &ids[y * width..(y + 1) * width];
        let mut x = 0usize;
        while x < width {
            let id = row[x];
            let start = x;
            x += 1;
            while x < width && row[x] == id {
                x += 1;
            }
            if let Some(list) = runs.get_mut(&i64::from(id)) {
                list.push([y as u32, start as u32, x as u32]);
            }
        }
    }
    let mut provinces = Vec::new();
    let mut row_run_count = 0usize;
    for &id in &exportable {
        let geometry = raster.geometry(id).ok_or_else(|| {
            MapError::new("MAP_RASTER_GEOMETRY_MISMATCH", "Province geometry disappeared during exact row-run export", json!({ "provinceId": id }))
        })?;
        let list = runs.remove(&id).unwrap_or_default();
        let observed: u64 = list.iter().map(|r| u64::from(r[2] - r[1])).sum();
        if observed != geometry.count {
            return Err(MapError::new(
                "MAP_RASTER_GEOMETRY_MISMATCH",
                "Exact province row runs do not match the indexed province pixel count",
                json!({ "provinceId": id, "expectedPixelCount": geometry.count, "observedPixelCount": observed }),
            ));
        }
        row_run_count += list.len();
        provinces.push(json!({
            "provinceId": id,
            "pixelCount": observed,
            "bounds": { "minX": geometry.min_x, "minY": geometry.min_y, "maxXExclusive": geometry.max_x + 1, "maxYExclusive": geometry.max_y + 1 },
            "rowRunCount": list.len(),
            "rowRuns": list,
        }));
    }
    Ok(json!({
        "width": raster.width(),
        "height": raster.height(),
        "requestedProvinceIds": requested,
        "unknownProvinceIds": unknown,
        "missingGeometryProvinceIds": missing,
        "pixelCount": pixel_count,
        "rowRunCount": row_run_count,
        "provinces": provinces,
    }))
}

fn counts_data(index: &MapIndex, revision: &str) -> Map<String, Value> {
    let raster = index.raster.as_ref();
    let mut data = Map::new();
    data.insert("revision".into(), json!(revision));
    data.insert("sharedRevision".into(), json!(revision));
    data.insert("width".into(), raster.map_or(Value::Null, |r| json!(r.width())));
    data.insert("height".into(), raster.map_or(Value::Null, |r| json!(r.height())));
    data.insert("definitions".into(), json!(index.definitions.len()));
    data.insert("states".into(), json!(index.states.len()));
    data.insert("regions".into(), json!(index.regions.len()));
    data.insert("ports".into(), json!(index.ports.len()));
    data
}

/// `baselineFingerprint`: the files of a base scan, whatever else this inspection read.
fn base_fingerprint(scanned: &ScannedSources, tool_version: &str) -> String {
    let sources: Vec<FingerprintSource> =
        scanned.base_files().map(|f| FingerprintSource { display_path: &f.display_path, load_order: f.load_order, sha256: &f.sha256 }).collect();
    fingerprint(&sources, tool_version)
}

/// `inspectMap`.
pub fn inspect(context: &ToolContext, arguments: &Value) -> Result<Value, MapError> {
    let request = InspectRequest::from_arguments(arguments);
    if MAP_VIEW_FIELDS.iter().any(|field| !arguments[*field].is_null()) {
        return render_view(context, arguments);
    }
    if request.lookup_only && !request.allocation_requests.is_empty() {
        return Err(MapError::plain("MAP_LOOKUP_ALLOCATION_UNSUPPORTED", "Use full map inspection for identifier allocation previews"));
    }
    let workspace = MapWorkspace::from_tool(&context.workspace, context.scan_limits)?;
    let parts = if request.lookup_only {
        ScanParts::default()
    } else {
        ScanParts { external_script_references: request.references, border_inputs: false, appearance: request.quality || request.lands }
    };
    let scanned = scan_sources(&workspace, parts)?;
    let fingerprint = base_fingerprint(&scanned, &context.tool_version);
    let files = scanned.files;
    let revision = scan_revision(&files);
    let paths: Vec<String> = files.iter().map(|f| f.display_path.clone()).collect();
    let index = MapIndex::build(files, workspace.source_roots.clone())?;
    assert_known_entities(&index, &request)?;
    let evidence = source_evidence(&index.files);
    let coordinate_matches: Vec<Value> = request.coordinates.iter().map(|c| lookup_coordinate(&index, c)).collect();
    let selected = selected_entities(&index, &request);
    let publisher = ArtifactPublisher::new(context);
    let short = &revision[..16];

    if request.lookup_only {
        let query_matches = match &request.query {
            None => Vec::new(),
            Some(query) => search_catalog(&build_catalog(&index), query, request.query_limit),
        };
        // `hashCanonical` drops an undefined query.
        let mut selector = json!({
            "provinceIds": request.province_ids,
            "stateIds": request.state_ids,
            "regionIds": request.region_ids,
            "coordinates": request.coordinates,
        });
        if let Some(query) = &request.query {
            selector["query"] = json!(query);
        }
        let selector_hash = hash_canonical(&selector);
        let content = format!(
            "{}\n",
            canonical_json(&json!({
                "schemaVersion": 1,
                "revision": revision,
                "lookupOnly": true,
                "queryMatches": query_matches,
                "coordinateMatches": coordinate_matches,
                "selected": selected,
                "sourceHashes": evidence.complete,
            }))
        );
        let artifacts = publisher.publish(vec![PendingArtifact {
            name: format!("map-lookup.{short}.{}.json", &selector_hash[..16]),
            mime_type: "application/json".into(),
            content: content.into_bytes(),
            provenance: evidence.provenance("map-lookup", "map-lookup.v1", &context.tool_version, Map::new()),
            description: "Bounded map coordinate, catalog, and entity lookup without full validation or overview rendering".into(),
        }])?;
        let mut data = counts_data(&index, &revision);
        data.insert("inspectedProvinceCount".into(), json!(selected["provinces"].as_array().map_or(0, Vec::len)));
        data.insert("inspectedStateCount".into(), json!(selected["states"].as_array().map_or(0, Vec::len)));
        data.insert("inspectedRegionCount".into(), json!(selected["regions"].as_array().map_or(0, Vec::len)));
        data.insert("allocationCount".into(), json!(0));
        data.insert("queryMatchCount".into(), json!(query_matches.len()));
        data.insert("coordinateMatchCount".into(), json!(coordinate_matches.len()));
        inline_matches(&mut data, &query_matches, &coordinate_matches);
        data.insert("overviewRendered".into(), json!(false));
        data.insert("provinceGeometryCount".into(), json!(0));
        data.insert("provinceGeometryPixelCount".into(), json!(0));
        data.insert("provinceGeometryRowRunCount".into(), json!(0));
        data.insert("unknownProvinceIds".into(), json!([]));
        data.insert("missingGeometryProvinceIds".into(), json!([]));
        data.insert("lookupOnly".into(), json!(true));
        let validation = json!({ "passed": true, "checks": [{ "id": "lookup-only", "passed": true, "message": "Lookup completed; full map validation was not requested" }] });
        return Ok(service_result(&context.workspace.id, "MAP_LOOKUP_COMPLETED", Value::Object(data), &paths, Vec::new(), artifacts, validation));
    }

    let overview_rendered = request.include_overview && index.raster.is_some();
    let validation = validate::validate(&index, &validate::Options::default());
    let consistency = request.references.then(|| map_script_consistency(&index));
    // The inspection's validation: with `references`, the script findings and their check too.
    let mut passed = validation.passed;
    let mut diagnostics = validation.diagnostics.clone();
    let mut checks: Vec<Value> = validation.checks.iter().map(|c| serde_json::to_value(c).unwrap_or(Value::Null)).collect();
    if let Some(consistency) = &consistency {
        passed = passed && !consistency.diagnostics.iter().any(|d| d.severity == Severity::Error);
        diagnostics.extend(consistency.diagnostics.iter().cloned());
        sort_diagnostics(&mut diagnostics);
        checks.push(json!({
            "id": "map-script-references",
            "passed": consistency.missing == 0,
            "message": format!("{} script reference(s) to map entities checked; {} name an undefined state, province or region", consistency.references, consistency.missing),
        }));
    }
    let validation_value = json!({ "passed": passed, "diagnostics": diagnostics, "checks": checks });
    let quality = if request.quality { Some(inspect_border_quality(&index, request.quality_scope.as_ref())?) } else { None };
    let lands = if request.lands { Some(inspect_natural_lands(&index, request.land_options.as_ref())?) } else { None };
    let catalog = build_catalog(&index);
    let query_matches = match &request.query {
        None => Vec::new(),
        Some(query) => search_catalog(&catalog, query, request.query_limit),
    };
    let geometry = if request.province_ids.is_empty() { None } else { Some(export_row_runs(&index, &request.province_ids)?) };
    let previews = allocation_previews(&index, &request.allocation_requests)?;
    let raster_dimensions = index.raster.as_ref().map_or(Value::Null, |r| {
        let bitmap = index.province_bitmap.as_ref();
        let mut dimensions = json!({ "width": r.width(), "height": r.height() });
        if let Some(bitmap) = bitmap {
            dimensions["bitsPerPixel"] = json!(bitmap.bits_per_pixel);
            dimensions["dibSize"] = json!(bitmap.dib_size);
        }
        dimensions
    });
    let mut metadata = Map::new();
    metadata.insert("sharedRevision".into(), json!(revision));
    let mut report = json!({
                "schemaVersion": 2,
                "revision": revision,
                "sharedRevision": revision,
                "dimensions": raster_dimensions,
                "counts": {
                    "definitions": index.definitions.len(),
                    "states": index.states.len(),
                    "regions": index.regions.len(),
                    "adjacencies": index.adjacencies.len(),
                    "supplyNodes": index.supply_nodes.len(),
                    "railways": index.railways.len(),
                    "ports": index.ports.len(),
                    "locators": index.entity_locators.len(),
                },
                "catalog": catalog,
                "query": request.query,
                "queryMatches": query_matches,
                "coordinateMatches": coordinate_matches,
                "selected": selected,
                "allocationPreviews": previews,
                "validation": validation_value,
                "sourceHashes": evidence.complete,
    });
    if let Some(border) = quality.as_ref().and_then(|q| q.report.as_ref()) {
        report["borderQuality"] = border.clone();
    }
    let shared = |kind: &str, schema: &str| evidence.provenance(kind, schema, &context.tool_version, metadata.clone());
    let text = |value: &Value| format!("{}\n", canonical_json(value)).into_bytes();
    let mut pending = vec![PendingArtifact {
        name: format!("map-inspect.{short}.json"),
        mime_type: "application/json".into(),
        content: text(&report),
        provenance: shared("map-inspect", "map-inspect.v2"),
        description: "Complete searchable map catalog, inspection, validation, selected records, and allocation previews".into(),
    }];
    if let Some(content) = quality.as_ref().and_then(|q| border_quality_artifact(&revision, q, &evidence.complete)) {
        pending.push(PendingArtifact {
            name: format!("map-border-quality.{short}.json"),
            mime_type: "application/json".into(),
            content: text(&content),
            provenance: shared("map-border-quality", "map-border-quality.v1"),
            description: "Border naturalness: alignment with rivers, slopes, lake shores and terrain changes, enrichment over chance, straightness and the worst artificial runs for each border layer".into(),
        });
    }
    if let Some(content) = lands.as_ref().and_then(|l| natural_lands_artifact(&revision, l, &evidence.complete)) {
        pending.push(PendingArtifact {
            name: format!("map-natural-lands.{short}.json"),
            mime_type: "application/json".into(),
            content: text(&content),
            provenance: shared("map-natural-lands", "map-natural-lands.v1"),
            description: "Natural lands: every land with its kind, provinces, terrain shares, coast, and the river, crest, terrain and divide lengths of its lines to each neighbouring land".into(),
        });
    }
    if overview_rendered {
        let options = RenderOptions {
            layer: "state".into(),
            overlays: ["coastlines", "ports", "victory-points", "supply-nodes", "railways"].iter().map(|s| (*s).to_string()).collect(),
            scale: 1,
            tile: None,
            area: None,
            position_records_counts: false,
        };
        let overview = render_map(&index, &options, &mut RenderBudget::default(), &validation)?;
        let mut sorted_overlays = options.overlays.clone();
        sorted_overlays.sort();
        let mut provenance = evidence.provenance("map-inspect-overview", "map-inspect-overview.v1", &context.tool_version, Map::new());
        provenance["renderProfile"] = json!({ "layer": "state", "overlays": sorted_overlays, "scale": 1 });
        pending.push(PendingArtifact {
            name: format!("map-overview.{short}.png"),
            mime_type: "image/png".into(),
            content: overview.png,
            provenance: provenance.clone(),
            description: "Complete rendered map overview".into(),
        });
        pending.push(PendingArtifact {
            name: format!("map-overview.{short}.html"),
            mime_type: "text/html".into(),
            content: overview.html.into_bytes(),
            provenance,
            description: "Searchable and clickable full-map navigator with exact IDs, names, coordinates, and linked records".into(),
        });
    }
    if let Some(geometry) = &geometry {
        let selector_hash = hash_canonical(&geometry["requestedProvinceIds"]);
        let mut metadata = Map::new();
        metadata.insert("requestedProvinceIds".into(), geometry["requestedProvinceIds"].clone());
        pending.push(PendingArtifact {
            name: format!("map-province-geometry.{short}.{}.json", &selector_hash[..16]),
            mime_type: "application/json".into(),
            content: format!(
                "{}\n",
                canonical_json(&json!({
                    "schemaVersion": 1,
                    "revision": revision,
                    "dimensions": { "width": geometry["width"], "height": geometry["height"] },
                    "coordinateSystem": { "origin": "top-left", "xDirection": "right", "yDirection": "down" },
                    "rowRunFormat": ["y", "startX", "endXExclusive"],
                    "requestedProvinceIds": geometry["requestedProvinceIds"],
                    "unknownProvinceIds": geometry["unknownProvinceIds"],
                    "missingGeometryProvinceIds": geometry["missingGeometryProvinceIds"],
                    "pixelCount": geometry["pixelCount"],
                    "rowRunCount": geometry["rowRunCount"],
                    "provinces": geometry["provinces"],
                    "sourceHashes": evidence.complete,
                }))
            )
            .into_bytes(),
            provenance: evidence.provenance("map-province-geometry", "map-province-geometry.v1", &context.tool_version, metadata),
            description: "Exact canonical province row runs for deriving bounded split or create geometry".into(),
        });
    }
    let artifacts = publisher.publish(pending)?;
    let mut data = counts_data(&index, &revision);
    data.insert("inspectedProvinceCount".into(), json!(selected["provinces"].as_array().map_or(0, Vec::len)));
    data.insert("inspectedStateCount".into(), json!(selected["states"].as_array().map_or(0, Vec::len)));
    data.insert("inspectedRegionCount".into(), json!(selected["regions"].as_array().map_or(0, Vec::len)));
    data.insert("allocationCount".into(), json!(previews.len()));
    data.insert("queryMatchCount".into(), json!(query_matches.len()));
    data.insert("coordinateMatchCount".into(), json!(coordinate_matches.len()));
    inline_matches(&mut data, &query_matches, &coordinate_matches);
    data.insert("overviewRendered".into(), json!(overview_rendered));
    let field = |key: &str, fallback: Value| geometry.as_ref().map_or(fallback.clone(), |g| g[key].clone());
    data.insert("provinceGeometryCount".into(), json!(geometry.as_ref().map_or(0, |g| g["provinces"].as_array().map_or(0, Vec::len))));
    data.insert("provinceGeometryPixelCount".into(), field("pixelCount", json!(0)));
    data.insert("provinceGeometryRowRunCount".into(), field("rowRunCount", json!(0)));
    data.insert("unknownProvinceIds".into(), field("unknownProvinceIds", json!([])));
    data.insert("missingGeometryProvinceIds".into(), field("missingGeometryProvinceIds", json!([])));
    if let Some(consistency) = &consistency {
        data.insert("scriptReferences".into(), json!({ "references": consistency.references, "missing": consistency.missing }));
    }
    if let Some(summary) = quality.as_ref().and_then(|q| q.summary.clone()) {
        data.insert("quality".into(), summary);
    }
    if let Some(summary) = lands.as_ref().and_then(|l| l.summary.clone()) {
        data.insert("lands".into(), summary);
    }
    // A map write may state this to leave pre-existing errors outside its footprint (ADR 0090).
    data.insert("baselineFingerprint".into(), json!(fingerprint));
    let measured: Vec<Diagnostic> = quality.into_iter().flat_map(|q| q.diagnostics).chain(lands.into_iter().flat_map(|l| l.diagnostics)).collect();
    if !measured.is_empty() {
        diagnostics.extend(measured);
        sort_diagnostics(&mut diagnostics);
    }
    diagnostics.truncate(100);
    let summary = json!({ "passed": passed, "checks": checks });
    Ok(service_result(&context.workspace.id, "MAP_INSPECTED", Value::Object(data), &paths, diagnostics, artifacts, summary))
}

/// `renderMapView` with `AgentNudger.renderAndStore`: one rendered layer, tile or area, stored as
/// PNG, JSON and HTML.
fn render_view(context: &ToolContext, arguments: &Value) -> Result<Value, MapError> {
    let workspace = MapWorkspace::from_tool(&context.workspace, context.scan_limits)?;
    let layer = arguments["layer"].as_str().unwrap_or("province").to_string();
    let mut overlays: Vec<String> =
        arguments["overlays"].as_array().map_or_else(Vec::new, |o| o.iter().filter_map(Value::as_str).map(str::to_string).collect());
    overlays.sort();
    overlays.dedup();
    let border_inputs = overlays.iter().any(|o| o == "border-quality");
    let files = scan_sources(&workspace, ScanParts { border_inputs, ..ScanParts::default() })?.files;
    let revision = scan_revision(&files);
    let paths: Vec<String> = files.iter().map(|f| f.display_path.clone()).collect();
    let index = MapIndex::build(files, workspace.source_roots.clone())?;
    let scale = arguments["scale"].as_u64().map_or(1, |s| u32::try_from(s).unwrap_or(u32::MAX));
    let tile = arguments["tile"].as_object().map(|t| {
        let field = |key: &str| t.get(key).and_then(Value::as_u64).map_or(0, |v| u32::try_from(v).unwrap_or(u32::MAX));
        [field("x"), field("y"), field("width"), field("height")]
    });
    let area = arguments.get("area").filter(|a| !a.is_null()).cloned();
    if layer == "look" {
        return render_look_view(context, arguments, &workspace, &index, ViewSelection { overlays, scale, tile, area }, &revision, &paths);
    }
    let options = RenderOptions { layer: layer.clone(), overlays: overlays.clone(), scale, tile, area: area.clone(), position_records_counts: false };
    // The overview JSON embeds the full validation; a tile needs none.
    let validation = if tile.is_none() && area.is_none() {
        validate::validate(&index, &validate::Options::default())
    } else {
        validate::ValidationResult { passed: true, diagnostics: Vec::new(), checks: Vec::new() }
    };
    let mut bundle = render_map(&index, &options, &mut RenderBudget::default(), &validation)?;
    let evidence = source_evidence(&index.files);
    // `mapBundleWithSourceHashes`: the JSON gains the complete source hashes.
    let mut parsed: Value = serde_json::from_str(&bundle.json).unwrap_or(Value::Null);
    parsed["sourceHashes"] = evidence.complete.clone();
    bundle.json = format!("{}\n", canonical_json(&parsed));
    let suffix = if tile.is_none() && area.is_none() {
        String::new()
    } else {
        let mut key = json!({ "overlays": overlays, "scale": scale });
        if let Some(t) = bundle.tile {
            key["tile"] = tile_value(t);
        }
        if let Some(area) = &area {
            key["area"] = area.clone();
        }
        format!("-tile-{}", &hash_canonical(&key)[..12])
    };
    let mut profile = json!({ "offline": true, "layer": layer, "overlays": overlays, "scale": scale });
    if let Some(t) = bundle.tile {
        profile["tile"] = tile_value(t);
    }
    if let Some(area) = &area {
        profile["area"] = area.clone();
    }
    let mut provenance = evidence.provenance("map-render", "map-render.v1", &context.tool_version, Map::new());
    provenance["renderProfile"] = profile;
    let hashes = json!({ "png": sha256_hex(&bundle.png), "json": sha256_hex(bundle.json.as_bytes()), "html": sha256_hex(bundle.html.as_bytes()) });
    let publisher = ArtifactPublisher::new(context);
    let artifacts = publisher.publish_without_descriptions(vec![
        (format!("map-{layer}{suffix}.png"), "image/png", bundle.png, provenance.clone()),
        (format!("map-{layer}{suffix}.json"), "application/json", bundle.json.into_bytes(), provenance.clone()),
        (format!("map-{layer}{suffix}.html"), "text/html", bundle.html.into_bytes(), provenance),
    ])?;
    let mut data = Map::new();
    data.insert("revision".into(), json!(revision));
    data.insert("width".into(), json!(bundle.width));
    data.insert("height".into(), json!(bundle.height));
    data.insert("hashes".into(), hashes);
    data.insert("offlineRepresentation".into(), json!(true));
    if let Some(t) = bundle.tile {
        data.insert("tile".into(), tile_value(t));
    }
    Ok(service_result(&context.workspace.id, "MAP_RENDERED", Value::Object(data), &paths, Vec::new(), artifacts, json!({ "passed": true, "checks": [] })))
}

/// The view arguments that name a render besides its layer.
struct ViewSelection {
    overlays: Vec<String>,
    scale: u32,
    tile: Option<[u32; 4]>,
    area: Option<Value>,
}

/// `renderAndStore` for the look layer: one picture and its record, no navigator.
fn render_look_view(
    context: &ToolContext,
    arguments: &Value,
    workspace: &MapWorkspace,
    index: &MapIndex,
    selection: ViewSelection,
    revision: &str,
    paths: &[String],
) -> Result<Value, MapError> {
    let ViewSelection { overlays, scale, tile, area } = selection;
    let look = render_look(workspace, index, arguments, tile)?;
    let evidence = source_evidence(&index.files);
    let record = record_text(&look.record, &evidence.complete);
    let suffix = if tile.is_none() && area.is_none() {
        String::new()
    } else {
        let mut key = json!({ "tile": tile_value(look.tile), "overlays": overlays, "scale": scale });
        if let Some(area) = &area {
            key["area"] = area.clone();
        }
        if let Some(options) = arguments.get("look").filter(|o| !o.is_null()) {
            key["look"] = options.clone();
        }
        format!("-tile-{}", &hash_canonical(&key)[..12])
    };
    let mut profile = json!({ "offline": true, "layer": "look", "overlays": overlays, "scale": scale, "tile": tile_value(look.tile), "look": look.details });
    if let Some(area) = &area {
        profile["area"] = area.clone();
    }
    let mut provenance = evidence.provenance("map-render", "map-render.v1", &context.tool_version, Map::new());
    provenance["renderProfile"] = profile;
    // The record has no navigator: its hash is that of the empty text.
    let hashes = json!({ "png": sha256_hex(&look.png), "json": sha256_hex(record.as_bytes()), "html": sha256_hex(b"") });
    let artifacts = ArtifactPublisher::new(context).publish_without_descriptions(vec![
        (format!("map-look{suffix}.png"), "image/png", look.png, provenance.clone()),
        (format!("map-look{suffix}.json"), "application/json", record.into_bytes(), provenance),
    ])?;
    let data = json!({
        "revision": revision,
        "width": look.width,
        "height": look.height,
        "hashes": hashes,
        "offlineRepresentation": true,
        "tile": tile_value(look.tile),
        "look": look.details,
    });
    Ok(service_result(&context.workspace.id, "MAP_RENDERED", data, paths, Vec::new(), artifacts, json!({ "passed": true, "checks": [] })))
}
