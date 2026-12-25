//! The Rust province partition, graph and clustering against the TypeScript ones: for each fixture
//! that `scripts/partition-provinces-parity.ts` wrote from project-owned synthetic worlds, the same
//! input must give the same SHA-256 of every output array and the same exact scalars.
//!
//! The input planes are rebuilt here from the integer-only formulas of `syntheticFields` in that
//! script (`synthetic_fields` below), and the SHA-256 of every plane is checked first, so a
//! mismatch in the generator is told apart from a mismatch in the port.

use std::path::Path;

use hoi4_map::world::partition::fields::{PartitionFields, PartitionRegion, PartitionRegionKind, smooth_diagonal_contacts};
use hoi4_map::world::partition::graph::{EdgeCostOptions, ProvinceGraph, ProvinceGraphInput, build_province_graph, province_edge_costs};
use hoi4_map::world::partition::groups::{ClusterHooks, ClusterOptions, cluster_provinces};
use hoi4_map::world::partition::provinces::{FeaturePartitionInput, build_barrier_field, build_step_field, partition_provinces, province_statistics};
use hoi4_map::world::partition::tuning::{PartitionBase, PartitionTuning, ResolvedPartitionTuning, resolve_partition_tuning};
use hoi4_map::world::partition::watershed::hash32;
use serde_json::Value;

fn sha(data: &[u8]) -> String {
    hoi4_core::canonical::sha256_hex(data)
}

fn sha_i32(data: &[i32]) -> String {
    sha(&data.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
}

fn sha_u32(data: &[u32]) -> String {
    sha(&data.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
}

fn sha_f32(data: &[f32]) -> String {
    sha(&data.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
}

fn sha_u16(data: &[u16]) -> String {
    sha(&data.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())
}

fn sha_json<T: serde::Serialize>(value: &T) -> String {
    sha(serde_json::to_string(value).unwrap().as_bytes())
}

/// `h(a, b, salt)` of the script.
fn h(a: i64, b: i64, salt: i64) -> u32 {
    hash32(salt, a, b)
}

/// The numbers of two JSON values are equal as numbers (an integer and its float are the same JS number).
fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y)),
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, x)| b.get(key).is_some_and(|y| same(x, y))),
        _ => left == right,
    }
}

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/partition-provinces-parity").join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
}

struct Spec {
    width: usize,
    height: usize,
    seed: f64,
    land_pixels: f64,
    sea_pixels: f64,
    river: bool,
    lake: bool,
    strait: bool,
    region_ids: bool,
    region_table: bool,
    wall: bool,
    wall_side: bool,
    mode: String,
    tuning: Option<PartitionTuning>,
}

impl Spec {
    fn from_json(spec: &Value) -> Spec {
        let flag = |key: &str| spec[key].as_bool().unwrap();
        Spec {
            width: spec["width"].as_u64().unwrap() as usize,
            height: spec["height"].as_u64().unwrap() as usize,
            seed: spec["seed"].as_f64().unwrap(),
            land_pixels: spec["landPixels"].as_f64().unwrap(),
            sea_pixels: spec["seaPixels"].as_f64().unwrap(),
            river: flag("river"),
            lake: flag("lake"),
            strait: flag("strait"),
            region_ids: flag("regionIds"),
            region_table: flag("regionTable"),
            wall: flag("wall"),
            wall_side: flag("wallSide"),
            mode: spec["mode"].as_str().unwrap().to_string(),
            tuning: spec.get("tuning").map(|value| serde_json::from_value(value.clone()).unwrap()),
        }
    }

    fn base(&self) -> PartitionBase {
        PartitionBase {
            width: self.width,
            height: self.height,
            land_province_pixels: self.land_pixels,
            sea_province_pixels: self.sea_pixels,
            provinces_per_state: 6.0,
            land_provinces_per_region: 25.0,
            sea_provinces_per_region: 10.0,
        }
    }
}

/// `syntheticFields` of `scripts/partition-provinces-parity.ts`.
fn synthetic_fields(spec: &Spec) -> PartitionFields {
    let (width, height) = (spec.width, spec.height);
    let total = width * height;
    let mut kind = vec![0u8; total];
    let mut river_distance = vec![255u8; total];
    let mut ridge = vec![0u8; total];
    let mut slope = vec![0u8; total];
    let mut terrain_class = vec![255u8; total];
    let mut region_id = vec![0u16; total];
    let mut fertility = vec![0u8; total];
    let mut barrier = vec![0u8; total];
    let mut wall_side = vec![0u8; total];
    let (w, hh) = (width as i64, height as i64);
    let cx = w * 9 / 20;
    let cy = hh / 2;
    let rx = w * 8 / 20;
    let ry = hh * 7 / 20;
    let bx = w * 85 / 100;
    let by = hh * 3 / 10;
    let brx = 4.max(w / 12);
    let bry = 4.max(hh / 8);
    let lake_x = cx - rx / 3;
    let lake_r = 3.max(hh / 12);
    let strait = hh * 5 / 8;
    let wall_x = w * 30 / 100;
    let wall_from = hh / 5;
    let wall_to = hh * 4 / 5;
    for y in 0..hh {
        for x in 0..w {
            let p = (y * w + x) as usize;
            match spec.mode.as_str() {
                "blank" => kind[p] = 1,
                "checker" => kind[p] = u8::from(x % 2 == 0 && y % 2 == 0),
                _ => {
                    let limit = 240 + i64::from(h(x >> 2, y >> 2, 1) & 31);
                    let a = (x - cx).pow(2) * ry.pow(2) + (y - cy).pow(2) * rx.pow(2);
                    let b = (x - bx).pow(2) * bry.pow(2) + (y - by).pow(2) * brx.pow(2);
                    let mut k = u8::from(a * 256 < rx.pow(2) * ry.pow(2) * limit || b * 256 < brx.pow(2) * bry.pow(2) * limit);
                    if k == 1 && spec.lake && (x - lake_x).pow(2) + (y - cy).pow(2) <= lake_r.pow(2) {
                        k = 2;
                    }
                    if k == 1 && spec.strait && y >= strait && y < strait + 10 {
                        k = 0;
                    }
                    kind[p] = k;
                }
            }
        }
    }
    if spec.mode == "world" {
        smooth_diagonal_contacts(&mut kind, width, height, 8);
    }
    for y in 0..hh {
        for x in 0..w {
            let p = (y * w + x) as usize;
            if spec.region_ids {
                region_id[p] = if x < w / 2 { 1 } else { 2 };
            }
            if kind[p] != 1 {
                continue;
            }
            if spec.river {
                let river = w * 45 / 100 + (((y * 3) % 24 - 12).abs() - 6);
                river_distance[p] = 255.min((x - river).abs()) as u8;
            }
            let r = h(x >> 3, y >> 3, 2);
            ridge[p] = if r & 3 == 0 { ((r >> 8) & 255) as u8 } else { 0 };
            let s = h(x >> 2, y >> 2, 3);
            slope[p] = if s & 7 == 0 { (10 + ((s >> 8) & 63)) as u8 } else { ((s >> 8) & 15) as u8 };
            terrain_class[p] = (h(x >> 4, y >> 4, 4) % 10) as u8;
            fertility[p] = ((h(x >> 3, y >> 3, 5) >> 4) & 255) as u8;
            if spec.wall && (x - wall_x).abs() <= 1 && y >= wall_from && y < wall_to {
                barrier[p] = 255;
            }
            if spec.wall && spec.wall_side && (x - wall_x).abs() <= 4 && y >= wall_from && y < wall_to {
                wall_side[p] = if x < wall_x {
                    1
                } else if x > wall_x {
                    2
                } else {
                    3
                };
            }
        }
    }
    let region = |id: u32, name: &str, area: f64| PartitionRegion {
        id,
        name: Some(name.to_string()),
        kind: PartitionRegionKind::Land,
        province_area_px: Some(area),
        provinces_per_state: None,
    };
    PartitionFields {
        width,
        height,
        kind,
        river_distance,
        ridge,
        slope,
        terrain_class,
        region_id,
        fertility,
        barrier,
        wall_side: if spec.wall && spec.wall_side { Some(wall_side) } else { None },
        regions: if spec.region_table { Some(vec![region(1, "Dense", 100.0), region(2, "Wild", 600.0)]) } else { None },
    }
}

fn check_planes(fields: &PartitionFields, expected: &Value) {
    let mut planes = vec![
        ("kind", sha(&fields.kind)),
        ("riverDistance", sha(&fields.river_distance)),
        ("ridge", sha(&fields.ridge)),
        ("slope", sha(&fields.slope)),
        ("terrainClass", sha(&fields.terrain_class)),
        ("regionId", sha_u16(&fields.region_id)),
        ("fertility", sha(&fields.fertility)),
        ("barrier", sha(&fields.barrier)),
    ];
    if let Some(side) = &fields.wall_side {
        planes.push(("wallSide", sha(side)));
    }
    assert_eq!(expected.as_object().unwrap().len(), planes.len(), "the planes of the fixture");
    for (name, hash) in planes {
        assert_eq!(expected[name].as_str().unwrap(), hash, "input plane {name}");
    }
}

fn str_of(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn graph_row(graph: &ProvinceGraph, expected: &Value) {
    let label = str_of(&expected["label"]);
    assert_eq!(graph.count as u64, expected["count"].as_u64().unwrap(), "{label}: count");
    assert_eq!(graph.to.len() as u64, expected["edges"].as_u64().unwrap(), "{label}: edges");
    assert_eq!(sha_i32(&graph.offsets), str_of(&expected["offsets"]), "{label}: offsets");
    assert_eq!(sha_i32(&graph.to), str_of(&expected["to"]), "{label}: to");
    assert_eq!(sha_u32(&graph.length), str_of(&expected["length"]), "{label}: length");
    assert_eq!(sha_f32(&graph.barrier), str_of(&expected["barrier"]), "{label}: barrier");
    assert_eq!(sha_f32(&graph.center_x), str_of(&expected["centerX"]), "{label}: centerX");
    assert_eq!(sha_f32(&graph.center_y), str_of(&expected["centerY"]), "{label}: centerY");
    assert_eq!(sha_u32(&graph.size), str_of(&expected["size"]), "{label}: size");
    assert_eq!(sha(&graph.kind), str_of(&expected["kind"]), "{label}: kind");
    let cost_default = province_edge_costs(graph, &EdgeCostOptions::default());
    let cost_custom = province_edge_costs(graph, &EdgeCostOptions { barrier: Some(2.5), water: Some(7.0) });
    let cost_zero = province_edge_costs(graph, &EdgeCostOptions { barrier: Some(0.0), water: Some(1.0) });
    assert_eq!(sha_f32(&cost_default), str_of(&expected["costDefault"]), "{label}: costDefault");
    assert_eq!(sha_f32(&cost_custom), str_of(&expected["costCustom"]), "{label}: costCustom");
    assert_eq!(sha_f32(&cost_zero), str_of(&expected["costZero"]), "{label}: costZero");
}

fn run_case(name: &str) {
    let fixture = fixture(name);
    let spec = Spec::from_json(&fixture["spec"]);
    let fields = synthetic_fields(&spec);
    check_planes(&fields, &fixture["planes"]);
    let tuning: ResolvedPartitionTuning = serde_json::from_value(fixture["tuning"].clone()).unwrap();
    let pins: Vec<usize> = fixture["pins"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize).collect();
    let result = partition_provinces(&FeaturePartitionInput {
        fields: &fields,
        tuning: &tuning,
        seed: spec.seed,
        pins: if pins.is_empty() { None } else { Some(&pins) },
    })
    .unwrap();
    let provinces = &result.provinces;
    let expected = &fixture["provinces"];
    assert_eq!(provinces.kind.len() as u64, expected["count"].as_u64().unwrap(), "province count");
    assert_eq!(sha_i32(&provinces.pixel), str_of(&expected["pixel"]), "pixel");
    assert_eq!(sha(&provinces.kind), str_of(&expected["kind"]), "kind");
    assert_eq!(sha_json(&provinces.size), str_of(&expected["size"]), "size");
    assert_eq!(sha_json(&provinces.sum_x), str_of(&expected["sumX"]), "sumX");
    assert_eq!(sha_json(&provinces.sum_y), str_of(&expected["sumY"]), "sumY");
    assert_eq!(sha_json(&provinces.neighbors), str_of(&expected["neighbors"]), "neighbors");
    assert_eq!(sha(&result.barrier), str_of(&fixture["barrier"]), "barrier");
    let statistics = serde_json::to_value(result.statistics).unwrap();
    assert!(same(&statistics, &fixture["statistics"]), "statistics {statistics} against {}", fixture["statistics"]);
    let notes = serde_json::to_value(&result.notes).unwrap();
    assert!(same(&notes, &fixture["notes"]), "notes {notes} against {}", fixture["notes"]);

    // The fields built alone.
    let standalone = &fixture["standalone"];
    let shore: Vec<u8> = (0..spec.width * spec.height)
        .map(|p| {
            let x = p % spec.width;
            let y = (p - x) / spec.width;
            (h((x >> 2) as i64, (y >> 2) as i64, 6) % 40) as u8
        })
        .collect();
    assert_eq!(sha(&build_barrier_field(&fields, &tuning, None)), str_of(&standalone["barrierNoShore"]), "barrier without shore");
    assert_eq!(sha(&build_barrier_field(&fields, &tuning, Some(&shore))), str_of(&standalone["barrierShore"]), "barrier with shore");
    assert_eq!(sha_u16(&build_step_field(&fields, &result.barrier, &tuning, spec.seed)), str_of(&standalone["step"]), "step");
    assert_eq!(
        sha_u16(&build_step_field(&fields, &result.barrier, &tuning, spec.seed * 1000.0 + 17.0)),
        str_of(&standalone["stepOtherSeed"]),
        "step, other seed"
    );

    // The graph, with and without the barrier plane.
    let size: Vec<u32> = provinces.size.iter().map(|&n| n as u32).collect();
    let sum_x: Vec<f64> = provinces.sum_x.iter().map(|&n| n as f64).collect();
    let sum_y: Vec<f64> = provinces.sum_y.iter().map(|&n| n as f64).collect();
    let input = |barrier: Option<&'_ [u8]>| ProvinceGraphInput {
        width: spec.width,
        height: spec.height,
        pixel: &provinces.pixel,
        kind: &provinces.kind,
        size: &size,
        sum_x: &sum_x,
        sum_y: &sum_y,
        barrier,
    };
    let with_barrier = build_province_graph(&input(Some(&result.barrier))).unwrap();
    let plain = build_province_graph(&input(None)).unwrap();
    let graphs = fixture["graphs"].as_array().unwrap();
    graph_row(&with_barrier, &graphs[0]);
    graph_row(&plain, &graphs[1]);

    // The clusterings.
    let land: Vec<usize> = (0..provinces.kind.len()).filter(|&id| provinces.kind[id] == 1).collect();
    let sea: Vec<usize> = (0..provinces.kind.len()).filter(|&id| provinces.kind[id] != 1).collect();
    let mut shuffled = land.clone();
    shuffled.sort_by_key(|&id| h(id as i64, 0, 9));
    let mut with_duplicates = shuffled.clone();
    with_duplicates.push(shuffled[0]);
    with_duplicates.push(shuffled[shuffled.len() >> 1]);
    let label_mod3 = |id: usize| ((id * 7) % 3) as i64;
    let group_mod3 = |id: usize| (id % 3) as i64;
    let label_mod2 = |id: usize| (id % 2) as i64;
    let group_kind = |id: usize| i64::from(provinces.kind[id]);
    let plain_options = |min: f64, target: f64, max: f64| ClusterOptions { min, target, max, ..Default::default() };
    let fractional = ClusterOptions { min: 2.5, target: 5.5, max: 11.5, lambda: Some(5.0), hard_barrier: Some(0.4), unlike_ground: Some(0.3) };
    let none = ClusterHooks::default();
    let runs: Vec<(&str, Vec<usize>, ClusterOptions, ClusterHooks)> = vec![
        ("land", land.clone(), plain_options(2.0, 6.0, 9.0), none),
        ("land-fractional", land.clone(), fractional, ClusterHooks { group: None, label: Some(&label_mod3) }),
        ("land-groups", land.clone(), plain_options(3.0, 12.0, 20.0), ClusterHooks { group: Some(&group_mod3), label: Some(&label_mod2) }),
        ("sea", sea, plain_options(2.0, 8.0, 12.0), ClusterHooks { group: Some(&group_kind), label: None }),
        ("shuffled-duplicate", with_duplicates, plain_options(2.0, 6.0, 9.0), none),
        ("empty", Vec::new(), plain_options(2.0, 4.0, 6.0), none),
        ("single", vec![land[0]], plain_options(2.0, 4.0, 6.0), none),
    ];
    let expected_runs = fixture["clusters"].as_array().unwrap();
    assert_eq!(runs.len(), expected_runs.len());
    for ((label, members, options, hooks), expected) in runs.iter().zip(expected_runs) {
        assert_eq!(*label, str_of(&expected["label"]));
        let clusters = cluster_provinces(members, &with_barrier, options, hooks);
        let pairs: Vec<(usize, usize)> = clusters.iter().map(|(&a, &b)| (a, b)).collect();
        assert_eq!(pairs.len() as u64, expected["size"].as_u64().unwrap(), "{label}: size");
        assert_eq!(sha_json(&pairs), str_of(&expected["sha"]), "{label}: clusters");
    }
}

#[test]
fn plain_192() {
    run_case("plain-192");
}

#[test]
fn regions_wall_256() {
    run_case("regions-wall-256");
}

#[test]
fn wall_no_side_224() {
    run_case("wall-no-side-224");
}

#[test]
fn pins_lake_200() {
    run_case("pins-lake-200");
}

#[test]
fn region_ids_only_160() {
    run_case("region-ids-only-160");
}

#[test]
fn wide_384() {
    run_case("wide-384");
}

/// The resolved tuning of every fixture is the one the TypeScript resolved.
#[test]
fn resolved_tuning_matches() {
    for name in ["plain-192", "regions-wall-256", "wall-no-side-224", "pins-lake-200", "region-ids-only-160", "wide-384"] {
        let fixture = fixture(name);
        let spec = Spec::from_json(&fixture["spec"]);
        let resolved = resolve_partition_tuning(spec.tuning.as_ref(), &spec.base()).unwrap();
        assert!(same(&serde_json::to_value(&resolved).unwrap(), &fixture["tuning"]), "{name}");
    }
}

#[test]
fn province_statistics_match() {
    let standalone = fixture("standalone");
    for case in standalone["statistics"].as_array().unwrap() {
        let count = case["count"].as_u64().unwrap() as i64;
        let kind: Vec<u8> = (0..count).map(|id| (h(id, 0, 31) % 3) as u8).collect();
        let size: Vec<usize> = (0..count).map(|id| 8 + (h(id, 1, 32) % 1_900) as usize).collect();
        assert_eq!(sha(&kind), str_of(&case["kind"]));
        assert_eq!(sha_json(&size), str_of(&case["size"]));
        let expected = case["expected"].as_u64().unwrap() as usize;
        let result = serde_json::to_value(province_statistics(&kind, &size, expected)).unwrap();
        assert!(same(&result, &case["result"]), "count {count}: {result} against {}", case["result"]);
        let defaulted = serde_json::to_value(province_statistics(&kind, &size, 0)).unwrap();
        assert!(same(&defaulted, &case["defaulted"]), "count {count} defaulted");
    }
}

#[test]
fn refusals_match() {
    let standalone = fixture("standalone");
    for case in standalone["refusals"].as_array().unwrap() {
        let name = str_of(&case["name"]);
        let spec = Spec::from_json(&case["spec"]);
        let fields = synthetic_fields(&spec);
        let tuning = resolve_partition_tuning(spec.tuning.as_ref(), &spec.base()).unwrap();
        let seed = case["seed"].as_f64().unwrap();
        let error = partition_provinces(&FeaturePartitionInput { fields: &fields, tuning: &tuning, seed, pins: None }).unwrap_err();
        let expected = &case["result"];
        assert_eq!(error.code, str_of(&expected["code"]), "{name}: code");
        assert_eq!(error.message, str_of(&expected["message"]), "{name}: message");
        assert!(same(&error.details, &expected["details"]), "{name}: details {} against {}", error.details, expected["details"]);
    }
}
