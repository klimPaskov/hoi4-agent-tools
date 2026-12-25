//! Border quality, natural lands, identifier allocation and territory quality over a synthetic
//! map. Every file here is written by the test; no game file is used.

use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_core::ops::{OpContext, Registry};
use hoi4_map::model::{MapIndex, SourceRoots};
use hoi4_map::parse::bmp::{Rgb, encode_bmp};
use hoi4_map::quality::allocation::{allocate_map_identifiers, allocate_province, allocate_state_id};
use hoi4_map::quality::border::BorderTargets;
use hoi4_map::quality::inspect::{allocation_previews, border_quality_artifact, inspect_border_quality, inspect_natural_lands, natural_lands_artifact};
use hoi4_map::quality::lands::{NaturalLandsOptions, natural_land_provinces, natural_lands_from_index};
use hoi4_map::quality::paint::paint_border_quality;
use hoi4_map::quality::territory::{QualityMode, TerritoryQualityRequest, evaluate_territory_quality};
use serde_json::{Value, json};

fn file(path: &str, bytes: Vec<u8>) -> ScannedFile {
    ScannedFile {
        absolute_path: String::new(),
        display_path: format!("mod:{path}"),
        relative_path: path.into(),
        root_kind: RootKind::Mod,
        load_order: 1,
        size: bytes.len() as u64,
        modified_ms: 0,
        sha256: hoi4_core::canonical::sha256_hex(&bytes),
        bytes,
        shadowed_by: None,
    }
}

const COLORS: [[u8; 3]; 10] =
    [[0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [0, 255, 255], [255, 0, 255], [128, 0, 0], [0, 128, 0], [0, 0, 128]];

/// 64 x 48: eight land provinces of 16 x 16 in two rows (1 to 4 above, 5 to 8 below), and a sea
/// province 9 under them. States 1 (provinces 1, 2, 5, 6) and 2 (3, 4, 7, 8). The left half is
/// plains, the right half mountains, and the heightmap rises towards the right.
fn map_files(with_bitmap: bool) -> Vec<ScannedFile> {
    let province_at = |x: u32, y: u32| -> usize { if y >= 32 { 9 } else { 1 + (x / 16) as usize + 4 * (y / 16) as usize } };
    let bitmap = encode_bmp(64, 48, 24, &[], |x, y| COLORS[province_at(x, y)]);
    let mut definitions = String::from("0;0;0;0;land;false;unknown;0\n");
    for (id, c) in COLORS.iter().enumerate().take(9).skip(1) {
        let terrain = if id % 4 == 3 || id % 4 == 0 { "mountain" } else { "plains" };
        definitions.push_str(&format!("{id};{};{};{};land;{};{terrain};1\n", c[0], c[1], c[2], id > 4));
    }
    definitions.push_str("9;0;0;128;sea;true;ocean;0\n");
    let state1 = "state = { id = 1 name = STATE_1 provinces = { 1 2 5 6 } history = { owner = AAA } }\n";
    let state2 = "state = { id = 2 name = STATE_2 provinces = { 3 4 7 8 } history = { owner = BBB } }\n";
    let heights = encode_bmp(64, 48, 8, &(0..=255u8).map(|v| Rgb { r: v, g: v, b: v }).collect::<Vec<_>>(), |x, _| [(x * 3) as u8, 0, 0]);
    let mut files = vec![
        file("map/definition.csv", definitions.into_bytes()),
        file("history/states/1-one.txt", state1.as_bytes().to_vec()),
        file("history/states/2-two.txt", state2.as_bytes().to_vec()),
        file("map/heightmap.bmp", heights),
    ];
    if with_bitmap {
        files.push(file("map/provinces.bmp", bitmap));
    }
    files
}

fn index(with_bitmap: bool) -> MapIndex {
    MapIndex::build(map_files(with_bitmap), SourceRoots::default()).unwrap()
}

#[test]
fn border_quality_reports_every_layer_and_is_deterministic() {
    let index = index(true);
    let first = inspect_border_quality(&index, None).unwrap();
    let second = inspect_border_quality(&index, None).unwrap();
    let report = first.report.clone().expect("the map is measured");
    assert_eq!(report, second.report.unwrap());
    let layers: Vec<&str> = report["layers"].as_array().unwrap().iter().map(|l| l["layer"].as_str().unwrap()).collect();
    assert_eq!(layers, ["province", "state", "country"]);
    assert_eq!(report["inputs"]["heights"], json!(true));
    assert_eq!(report["inputs"]["rivers"], json!(false));
    let skipped: Vec<&str> = first.skipped_inputs.iter().map(|s| s["input"].as_str().unwrap()).collect();
    assert_eq!(skipped, ["rivers", "terrain"]);
    assert!(first.summary.is_some());
    let artifact = border_quality_artifact("0123456789abcdef0123", &first, &json!([])).unwrap();
    assert_eq!(artifact["schemaVersion"], json!(1));
    assert_eq!(artifact["report"], report);
}

#[test]
fn a_scope_that_matches_nothing_is_refused_not_measured_as_empty() {
    let index = index(true);
    let scope = json!({ "owners": ["ZZZ"] });
    let measured = inspect_border_quality(&index, Some(&scope)).unwrap();
    assert!(measured.report.is_none());
    assert_eq!(measured.diagnostics.len(), 1);
    assert_eq!(measured.diagnostics[0].code, "MAP_BORDER_QUALITY_UNAVAILABLE");
    assert_eq!(measured.diagnostics[0].details.as_ref().unwrap()["reason"], json!("MAP_BORDER_QUALITY_SCOPE_EMPTY"));
    let inside = inspect_border_quality(&index, Some(&json!({ "owners": ["AAA"] }))).unwrap();
    assert!(inside.report.unwrap()["scopePixels"].as_u64().is_some());
}

#[test]
fn a_map_without_a_province_bitmap_cannot_be_measured() {
    let index = index(false);
    let measured = inspect_border_quality(&index, None).unwrap();
    assert!(measured.report.is_none());
    assert_eq!(measured.diagnostics[0].code, "MAP_BORDER_QUALITY_UNAVAILABLE");
    let lands = inspect_natural_lands(&index, None).unwrap();
    assert!(lands.result.is_none());
    assert_eq!(lands.diagnostics[0].code, "MAP_NATURAL_LANDS_UNAVAILABLE");
    assert!(natural_lands_artifact("r", &lands, &json!([])).is_none());
}

#[test]
fn natural_lands_follow_the_terrain_and_refuse_bad_options() {
    let index = index(true);
    let lands = inspect_natural_lands(&index, Some(&json!({ "minProvinces": 2 }))).unwrap();
    let result = lands.result.clone().expect("the lands are computed");
    assert_eq!(result["landProvinces"], json!(8));
    let ids: Vec<&str> = result["lands"].as_array().unwrap().iter().map(|l| l["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["L1", "L3"]);
    assert_eq!(result["lands"][0]["provinces"], json!([1, 2, 5, 6]));
    assert_eq!(result["lands"][1]["provinces"], json!([3, 4, 7, 8]));
    assert_eq!(result["lands"][1]["kind"], json!("range"));
    assert_eq!(result["counts"]["range"], json!(1));
    // An option outside its range is an error, not a warning.
    let refused = inspect_natural_lands(&index, Some(&json!({ "minProvinces": 0 }))).unwrap_err();
    assert_eq!(refused.code, "MAP_NATURAL_LANDS_OPTION_INVALID");
    // A land that does not exist is refused by name.
    let (computed, _) = natural_lands_from_index(&index, &NaturalLandsOptions::from_value(&json!({ "minProvinces": 2 }))).unwrap();
    assert_eq!(natural_land_provinces(&computed, &["L3".to_string()]).unwrap(), vec![3, 4, 7, 8]);
    assert_eq!(natural_land_provinces(&computed, &["L9".to_string()]).unwrap_err().code, "MAP_NATURAL_LAND_UNKNOWN");
    let artifact = natural_lands_artifact("0123456789abcdef0123", &lands, &json!([])).unwrap();
    assert_eq!(artifact["revision"], json!("0123456789abcdef0123"));
    assert_eq!(artifact["landProvinces"], json!(8));
}

#[test]
fn identifiers_are_allocated_after_a_full_scan() {
    let index = index(true);
    let (state, evidence) = allocate_state_id(&index, None).unwrap();
    assert_eq!(state, 3);
    assert_eq!(evidence.strategy, "lowest-positive-unused-active-id-across-roots");
    assert_eq!(evidence.roots.len(), 1);
    assert_eq!(evidence.roots[0].maximum_id, 2);
    assert_eq!(allocate_state_id(&index, Some(9)).unwrap().0, 9);
    assert_eq!(allocate_state_id(&index, Some(1)).unwrap_err().code, "MAP_STATE_ID_COLLISION");
    assert_eq!(allocate_state_id(&index, Some(0)).unwrap_err().code, "MAP_STATE_ID_INVALID");

    let (id, color, evidence) = allocate_province(&index, None).unwrap();
    assert_eq!(id, 10);
    assert!(!COLORS.iter().any(|c| c == &[color.r, color.g, color.b]));
    assert_eq!(evidence.iter().map(|e| e.kind).collect::<Vec<_>>(), ["province-id", "province-color"]);
    assert_eq!(allocate_province(&index, None).unwrap().1, color);
    assert_eq!(allocate_province(&index, Some(12)).unwrap_err().code, "MAP_PROVINCE_ID_NOT_CONTIGUOUS");
    assert_eq!(allocate_province(&index, Some(5)).unwrap_err().code, "MAP_PROVINCE_ID_COLLISION");
    assert_eq!(allocate_province(&index, Some(-1)).unwrap_err().code, "MAP_PROVINCE_ID_INVALID");

    let province = |extra: Value| {
        let mut request = json!({ "kind": "province" });
        request.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        allocate_map_identifiers(&index, &request)
    };
    assert_eq!(province(json!({ "requestedColor": { "r": 0, "g": 0, "b": 0 } })).unwrap_err().code, "MAP_PROVINCE_COLOR_INVALID");
    assert_eq!(province(json!({ "requestedColor": { "r": 256, "g": 0, "b": 1 } })).unwrap_err().code, "MAP_PROVINCE_COLOR_INVALID");
    assert_eq!(province(json!({ "requestedColor": { "r": 255, "g": 0, "b": 0 } })).unwrap_err().code, "MAP_PROVINCE_COLOR_DUPLICATE");
    let explicit = province(json!({ "requestedColor": { "r": 1, "g": 2, "b": 3 } })).unwrap();
    assert_eq!(explicit.color, Some(json!({ "r": 1, "g": 2, "b": 3 })));
    assert_eq!(explicit.evidence[1].strategy, "explicit-request-after-full-scan");
    let state = allocate_map_identifiers(&index, &json!({ "kind": "state" })).unwrap();
    assert_eq!(state.state_id, Some(3));
    let previews = allocation_previews(&index, &[json!({ "kind": "state" }), json!({ "kind": "province" })]).unwrap();
    assert_eq!(previews.len(), 2);
    assert_eq!(previews[0]["request"], json!({ "kind": "state" }));
    assert_eq!(previews[1]["allocation"]["provinceId"], json!(10));
    assert!(allocation_previews(&index, &[json!({ "kind": "state", "requestedId": 1 })]).is_err());
}

#[test]
fn territory_quality_measures_the_final_index_once_per_scope() {
    let index = index(true);
    assert!(evaluate_territory_quality(&index, &[]).unwrap().is_none());
    let request = |id: &str, mode: QualityMode, scope| TerritoryQualityRequest {
        operation_id: id.into(),
        kind: "assign_territory".into(),
        mode,
        layers: vec!["state".into(), "province".into()],
        overrides: Some(BorderTargets { min_enrichment: Some(0.0), ..Default::default() }),
        enforced: vec!["state".into()],
        scope,
    };
    let quality =
        evaluate_territory_quality(&index, &[request("op-1", QualityMode::Report, None), request("op-2", QualityMode::Enforce, None)]).unwrap().unwrap();
    assert_eq!(quality.operations.len(), 2);
    assert_eq!(quality.operations[0].operation_id, "op-1");
    let measured = quality.diagnostics.iter().filter(|d| d.code == "MAP_BORDER_QUALITY_MEASURED").count();
    assert_eq!(measured, 2);
    assert!(quality.report.is_some());
    // A map that cannot be measured blocks an enforcing operation and warns a reporting one.
    let blind = self::index(false);
    let unavailable =
        evaluate_territory_quality(&blind, &[request("op-1", QualityMode::Report, None), request("op-2", QualityMode::Enforce, None)]).unwrap().unwrap();
    assert_eq!(unavailable.blockers.len(), 1);
    assert_eq!(unavailable.blockers[0].code, "MAP_BORDER_QUALITY_UNAVAILABLE");
    assert_eq!(unavailable.blockers[0].operation_id, "op-2");
    assert_eq!(unavailable.diagnostics.len(), 2);
    assert!(unavailable.report.is_none());
}

#[test]
fn the_overlay_paints_inside_the_map() {
    let index = index(true);
    let mut painted = 0usize;
    let mut outside = 0usize;
    paint_border_quality(&index, &mut |x, y, _| {
        painted += 1;
        if x >= 64 || y >= 48 {
            outside += 1;
        }
    })
    .unwrap();
    assert!(painted > 0);
    assert_eq!(outside, 0);
    assert_eq!(paint_border_quality(&self::index(false), &mut |_, _, _| {}).unwrap_err().code, "MAP_BORDER_QUALITY_RASTER_MISSING");
}

fn request(files: &[ScannedFile], extra: Value) -> (Value, Vec<u8>) {
    let mut payload = Vec::new();
    let entries: Vec<Value> = files
        .iter()
        .map(|f| {
            payload.extend_from_slice(&f.bytes);
            json!({ "displayPath": f.display_path, "relativePath": f.relative_path, "rootKind": "mod", "loadOrder": f.load_order, "sha256": f.sha256, "length": f.bytes.len() })
        })
        .collect();
    let mut body = json!({ "id": 1, "files": entries });
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    (body, payload)
}

fn answered(registry: &Registry, op: &str, body: &Value, payload: &[u8]) -> Value {
    let response = registry.dispatch(op, &OpContext::default(), body, payload).unwrap();
    assert_eq!(response.result.unwrap(), json!({ "format": "json" }));
    serde_json::from_slice(&response.payload).unwrap()
}

#[test]
fn the_engine_operations_answer_framed_requests() {
    let mut registry = Registry::new();
    hoi4_map::register(&mut registry);
    let files = map_files(true);
    let (body, payload) = request(&files, json!({ "overlay": true }));
    let quality = answered(&registry, "map.border_quality", &body, &payload);
    assert_eq!(quality["report"]["layers"].as_array().unwrap().len(), 3);
    assert_eq!(quality["overlay"]["width"], json!(64));
    assert_eq!(quality["overlay"]["sha256"].as_str().unwrap().len(), 64);
    let (body, payload) = request(&files, json!({ "landOptions": { "minProvinces": 2 } }));
    assert_eq!(answered(&registry, "map.natural_lands", &body, &payload)["result"]["lands"].as_array().unwrap().len(), 2);
    let (body, payload) = request(&files, json!({ "requests": [{ "kind": "state" }, { "kind": "state", "requestedId": 1 }] }));
    let answers = answered(&registry, "map.allocate", &body, &payload);
    assert_eq!(answers["answers"][0]["allocation"]["stateId"], json!(3));
    assert_eq!(answers["answers"][1]["error"]["code"], json!("MAP_STATE_ID_COLLISION"));
    // A bad option is refused with its own code, and a payload that ends early is refused.
    let (body, payload) = request(&files, json!({ "options": { "sampleStride": -1 } }));
    let refused = registry.dispatch("map.border_quality", &OpContext::default(), &body, &payload).unwrap().result.unwrap_err();
    assert_eq!(refused["code"], json!("MAP_BORDER_QUALITY_OPTION_INVALID"));
    let short = registry.dispatch("map.allocate", &OpContext::default(), &body, &payload[..10]).unwrap().result.unwrap_err();
    assert_eq!(short["code"], json!("MAP_ENGINE_REQUEST_INVALID"));
}
