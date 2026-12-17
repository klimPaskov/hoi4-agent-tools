//! `tool.map_inspect` over a synthetic workspace on disk: the lookup, the full inspection without
//! the overview, the refusals, and the artifacts it publishes. Every file here is written by the
//! test, under Cargo's per-test temporary folder.

use std::fs;
use std::path::{Path, PathBuf};

use hoi4_core::ops::{OpContext, Registry};
use hoi4_map::parse::bmp::encode_bmp;
use serde_json::{Value, json};

fn write(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// A mod with a 256 x 256 map: province 1 (red) left, 2 (green) top right, 3 (blue, sea) bottom right.
fn workspace(name: &str) -> (PathBuf, Value) {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("map-tool").join(name);
    let _ = fs::remove_dir_all(&base);
    let mod_root = base.join("mod");
    let artifacts = base.join("artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let bitmap = encode_bmp(256, 256, 24, &[], |x, y| match (x < 128, y < 128) {
        (true, _) => [255, 0, 0],
        (false, true) => [0, 255, 0],
        (false, false) => [0, 0, 255],
    });
    write(&mod_root, "map/provinces.bmp", &bitmap);
    write(
        &mod_root,
        "map/definition.csv",
        b"0;0;0;0;land;false;unknown;0\n1;255;0;0;land;true;plains;1\n2;0;255;0;land;false;plains;1\n3;0;0;255;sea;true;ocean;0\n",
    );
    write(
        &mod_root,
        "history/states/1-one.txt",
        b"state = { id = 1 name = STATE_1 manpower = 1000 provinces = { 1 2 } history = { owner = AAA victory_points = { 1 5 } buildings = { 1 = { naval_base = 2 } } } }\n",
    );
    write(&mod_root, "map/strategicregions/1-r.txt", b"strategic_region = { id = 1 name = R provinces = { 1 2 3 } }\n");
    let mut localisation = vec![0xEF, 0xBB, 0xBF];
    localisation.extend_from_slice(b"l_english:\n STATE_1:0 \"Brandenburg\"\n PROV1:0 \"Berlin\"\n");
    write(&mod_root, "localisation/english/states_l_english.yml", &localisation);
    let mod_path = mod_root.to_string_lossy().into_owned();
    let request = json!({
        "toolVersion": "4.22.3",
        "workspace": {
            "id": "test", "name": "Test", "modRoot": mod_path, "artifactRoot": artifacts.to_string_lossy(), "cacheRoot": base.join("cache").to_string_lossy(),
            "writeEnabled": true, "workspaceIdentity": "a".repeat(64), "ownerIdentity": "b".repeat(64),
            "dependencyRoots": [], "dlcLayers": [],
            "roots": [{ "kind": "mod", "path": mod_path, "writable": true, "loadOrder": 1, "replacePaths": [] }],
            "registration": { "roots": { "map": ["map"], "states": ["history/states"], "localisation": ["localisation"] } },
        },
    });
    (base, request)
}

fn call(request: &Value, arguments: Value) -> Result<Value, Value> {
    let mut registry = Registry::new();
    hoi4_map::register(&mut registry);
    let mut body = request.clone();
    body["arguments"] = arguments;
    registry.dispatch("tool.map_inspect", &OpContext::default(), &body, &[]).expect("tool.map_inspect is registered").result
}

#[test]
fn looks_up_names_coordinates_and_records() {
    let (_base, request) = workspace("lookup");
    let answer = call(&request, json!({ "query": "brandenburg", "lookupOnly": true, "stateIds": [1], "coordinates": [{ "kind": "pixel", "x": 10, "y": 10 }, { "kind": "map", "x": 200, "z": 10 }] })).unwrap();
    assert_eq!(answer["status"], "ok");
    assert_eq!(answer["code"], "MAP_LOOKUP_COMPLETED");
    let data = &answer["data"];
    assert_eq!(data["lookupOnly"], true);
    assert_eq!((data["width"].as_u64(), data["definitions"].as_u64(), data["states"].as_u64()), (Some(256), Some(4), Some(1)));
    assert_eq!(data["matches"], json!([{ "kind": "state", "id": 1, "key": "STATE_1", "name": "Brandenburg" }]));
    assert_eq!(
        data["coordinateMatches"],
        json!([{ "provinceId": 1, "stateIds": [1], "regionIds": [1] }, { "provinceId": 3, "stateIds": [], "regionIds": [1] }])
    );
    assert_eq!(data["ports"], 1);
    assert_eq!(answer["validation"]["checks"][0]["id"], "lookup-only");
    let artifacts = answer["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1);
    assert!(artifacts[0]["name"].as_str().unwrap().starts_with("map-lookup."));
    assert_eq!(answer["filesScanned"].as_array().unwrap().len(), 5);
}

#[test]
fn inspects_validates_and_exports_row_runs() {
    let (_base, request) = workspace("full");
    let answer = call(&request, json!({ "provinceIds": [2, 99], "includeOverview": false, "query": "berlin" })).unwrap();
    assert_eq!(answer["code"], "MAP_INSPECTED");
    let data = &answer["data"];
    assert_eq!(data["provinceGeometryCount"], 1);
    assert_eq!(data["provinceGeometryPixelCount"], 128 * 128);
    assert_eq!(data["provinceGeometryRowRunCount"], 128);
    assert_eq!(data["unknownProvinceIds"], json!([99]));
    assert_eq!(data["matches"][0], json!({ "kind": "province", "id": 1, "key": "PROV1", "name": "Berlin" }));
    assert_eq!(data["overviewRendered"], false);
    assert_eq!(data["baselineFingerprint"].as_str().unwrap().len(), 64);
    assert!(answer["validation"]["checks"].as_array().unwrap().len() > 1);
    let names: Vec<&str> = answer["artifacts"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert!(names[0].starts_with("map-inspect.") && names[1].starts_with("map-province-geometry."), "{names:?}");
}

#[test]
fn refuses_unknown_ids_and_parts_not_ported() {
    let (_base, request) = workspace("refusals");
    let error = call(&request, json!({ "stateIds": [7], "lookupOnly": true })).unwrap_err();
    assert_eq!(error["code"], "MAP_ENTITY_ID_NOT_FOUND");
    assert_eq!(error["stateIds"], json!([7]));
    let error = call(&request, json!({ "lookupOnly": true, "allocationRequests": [{}] })).unwrap_err();
    assert_eq!(error["code"], "MAP_LOOKUP_ALLOCATION_UNSUPPORTED");
    let error = call(&request, json!({ "quality": true })).unwrap_err();
    assert_eq!((error["code"].as_str(), error["part"].as_str()), (Some("MAP_TOOL_PART_NOT_PORTED"), Some("quality")));
    let error = call(&request, json!({ "overlays": ["border-quality"] })).unwrap_err();
    assert_eq!(error["part"], "border-quality");
    let error = call(&request, json!({ "area": { "stateIds": [9] } })).unwrap_err();
    assert_eq!(error["code"], "MAP_AREA_STATE_MISSING");
    let mut without_version = request.clone();
    without_version.as_object_mut().unwrap().remove("toolVersion");
    assert_eq!(call(&without_version, json!({ "lookupOnly": true })).unwrap_err()["code"], "MAP_ENGINE_REQUEST_INVALID");
}

#[test]
fn renders_the_overview_and_views() {
    let (_base, request) = workspace("render");
    let answer = call(&request, json!({})).unwrap();
    assert_eq!(answer["data"]["overviewRendered"], true);
    let names: Vec<&str> = answer["artifacts"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert!(names.iter().any(|n| n.starts_with("map-overview.") && n.ends_with(".png")), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("map-overview.") && n.ends_with(".html")), "{names:?}");

    let view = call(&request, json!({ "layer": "state", "overlays": ["ports", "coastlines"], "scale": 2 })).unwrap();
    assert_eq!(view["code"], "MAP_RENDERED");
    assert_eq!((view["data"]["width"].as_u64(), view["data"]["height"].as_u64()), (Some(512), Some(512)));
    assert_eq!(view["data"]["offlineRepresentation"], true);
    let names: Vec<&str> = view["artifacts"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["map-state.png", "map-state.json", "map-state.html"]);

    let tile = call(&request, json!({ "area": { "provinceIds": [2], "padding": 0 } })).unwrap();
    assert_eq!(tile["data"]["tile"], json!({ "x": 128, "y": 0, "width": 128, "height": 128 }));
    let name = tile["artifacts"][0]["name"].as_str().unwrap();
    assert!(name.starts_with("map-province-tile-") && name.ends_with(".png"), "{name}");
}
