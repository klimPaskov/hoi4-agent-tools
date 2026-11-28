//! `map.add_landmass` on a synthetic world: a continent of land provinces in a sea of square sea
//! provinces, with its states, regions and every raster the island edits. Every file here is
//! written by the test; no game or mod file is used.

use std::collections::{BTreeMap, BTreeSet};

use hoi4_core::diagnostics::Severity;
use hoi4_core::files::{RootKind, ScannedFile};
use hoi4_core::ops::{OpContext, Registry};
use hoi4_map::model::{MapIndex, SourceRoots};
use hoi4_map::parse::bmp::{Rgb, encode_bmp};
use hoi4_map::relief::dds::encode_dds;
use hoi4_map::relief::geography::{
    GeoPoint, GeographyFrame, LakeGameplay, LakeShape, LakeTag, LandKind, LandTag, RangeBarrier, RangeProfile, RangeTag, ResolvedArea, ResolvedGeography,
    ResolvedLake, ResolvedLand, ResolvedPolyline, ResolvedRange,
};
use hoi4_map::validate::{self, Options};
use serde_json::{Value, json};

const W: u32 = 512;
const H: u32 = 256;
const LAND: (u32, u32, u32, u32) = (16, 32, 144, 224);
const CELL: u32 = 32;
const SEA_CELL: u32 = 64;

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

fn on_land(x: u32, y: u32) -> bool {
    x >= LAND.0 && x < LAND.2 && y >= LAND.1 && y < LAND.3
}

fn land_columns() -> u32 {
    (LAND.2 - LAND.0) / CELL
}

fn land_count() -> u32 {
    land_columns() * ((LAND.3 - LAND.1) / CELL)
}

/// Land provinces 1..=24 in 32-pixel cells; sea provinces 25.. in 64-pixel cells.
fn province_at(x: u32, y: u32) -> u32 {
    if on_land(x, y) {
        1 + ((y - LAND.1) / CELL) * land_columns() + (x - LAND.0) / CELL
    } else {
        1 + land_count() + (y / SEA_CELL) * (W / SEA_CELL) + x / SEA_CELL
    }
}

fn colour(id: u32) -> [u8; 3] {
    [(1 + id % 250) as u8, (1 + id / 250) as u8, 77]
}

fn grey() -> Vec<Rgb> {
    (0..=255u8).map(|v| Rgb { r: v, g: v, b: v }).collect()
}

fn world() -> Vec<ScannedFile> {
    world_with(&[])
}

/// The synthetic world, with extra `definition.csv` rows.
fn world_with(extra_definitions: &[&str]) -> Vec<ScannedFile> {
    let sea_count = (W / SEA_CELL) * (H / SEA_CELL);
    let total = land_count() + sea_count;
    let mut coastal = BTreeSet::new();
    for y in 0..H {
        for x in 0..W {
            let a = province_at(x, y);
            for (nx, ny) in [((x + 1) % W, y), (x, y + 1)] {
                if ny >= H {
                    continue;
                }
                let b = province_at(nx, ny);
                if on_land(x, y) != on_land(nx, ny) {
                    coastal.insert(a);
                    coastal.insert(b);
                }
            }
        }
    }
    let mut definitions = String::from("0;0;0;0;land;false;unknown;0\r\n");
    for id in 1..=total {
        let [r, g, b] = colour(id);
        let land = id <= land_count();
        definitions.push_str(&format!(
            "{id};{r};{g};{b};{};{};{};{}\r\n",
            if land { "land" } else { "sea" },
            coastal.contains(&id),
            if land { "plains" } else { "ocean" },
            if land { 1 } else { 0 }
        ));
    }
    for row in extra_definitions {
        definitions.push_str(row);
        definitions.push_str("\r\n");
    }
    let half = land_count() / 2;
    let state = |id: u32, provinces: Vec<u32>| {
        format!(
            "state = {{\n\tid = {id}\n\tname = \"STATE_{id}\"\n\tmanpower = 1000\n\tstate_category = rural\n\tprovinces = {{ {} }}\n\thistory = {{ owner = AAA add_core_of = AAA buildings = {{ infrastructure = 1 }} }}\n}}\n",
            provinces.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")
        )
    };
    let region = |id: u32, provinces: Vec<u32>, naval: bool| {
        format!(
            "strategic_region={{\n\tid={id}\n\tname=\"STRATEGICREGION_{id}\"\n\tprovinces={{\n\t\t{} \n\t}}\n{}\tweather={{\n\t\tperiod={{\n\t\t\tbetween={{ 0.0 30.11 }}\n\t\t\ttemperature={{ -5.0 10.0 }}\n\t\t\tno_phenomenon=0.5\n\t\t\train_light=0.5\n\t\t\train_heavy=0.0\n\t\t\tsnow=0.0\n\t\t\tblizzard=0.0\n\t\t\tarctic_water=0.0\n\t\t\tmud=0.0\n\t\t\tsandstorm=0.0\n\t\t\tmin_snow_level=0.0\n\t\t}}\n\t}}\n}}\n",
            provinces.iter().map(u32::to_string).collect::<Vec<_>>().join(" "),
            if naval { "\tnaval_terrain=water_deep_ocean\n" } else { "" }
        )
    };
    let mut files = vec![
        file("map/provinces.bmp", encode_bmp(W, H, 24, &[], |x, y| colour(province_at(x, y)))),
        file("map/definition.csv", definitions.into_bytes()),
        file("map/heightmap.bmp", encode_bmp(W, H, 8, &grey(), |x, y| [if on_land(x, y) { 110 } else { 80 }; 3])),
        file("map/terrain.bmp", encode_bmp(W, H, 8, &grey(), |x, y| [if on_land(x, y) { 0 } else { 15 }; 3])),
        file("map/rivers.bmp", encode_bmp(W, H, 8, &grey(), |x, y| [if on_land(x, y) { 255 } else { 254 }; 3])),
        file("map/trees.bmp", encode_bmp(150, 75, 8, &grey(), |_, _| [0; 3])),
        file("map/cities.bmp", encode_bmp(W, H, 8, &grey(), |_, _| [0; 3])),
        file("map/world_normal.bmp", encode_bmp(W / 2, H / 2, 24, &[], |_, _| [128, 128, 255])),
        file("map/terrain/colormap_rgb_cityemissivemask_a.dds", encode_dds(W / 2, H / 2, &[60, 110, 90, 0].repeat((W * H / 4) as usize))),
        file("map/continent.txt", b"continents = {\n\tnorth\n}\n".to_vec()),
        file("map/adjacencies.csv", b"From;To;Type;Through;start_x;start_y;stop_x;stop_y;adjacency_rule_name;Comment\r\n-1;-1;;-1;-1;-1;-1;-1;-1\r\n".to_vec()),
        file("map/supply_nodes.txt", b"1 1\n".to_vec()),
        file("map/railways.txt", Vec::new()),
        file("map/buildings.txt", Vec::new()),
        file("map/unitstacks.txt", Vec::new()),
        file("map/weatherpositions.txt", Vec::new()),
        file("common/country_tags/00_countries.txt", b"AAA = \"countries/Alpha.txt\"\n".to_vec()),
        file("history/states/1-west.txt", state(1, (1..=half).collect()).into_bytes()),
        file("history/states/2-east.txt", state(2, (half + 1..=land_count()).collect()).into_bytes()),
        file("map/strategicregions/1-land.txt", region(1, (1..=land_count()).collect(), false).into_bytes()),
    ];
    for row in 0..H / SEA_CELL {
        let ids: Vec<u32> = (0..W / SEA_CELL).map(|c| 1 + land_count() + row * (W / SEA_CELL) + c).collect();
        files.push(file(&format!("map/strategicregions/{}-sea.txt", 2 + row), region(2 + row, ids, true).into_bytes()));
    }
    for level in 0..3u32 {
        let (w, h) = (W >> (level + 1), H >> (level + 1));
        files.push(file(&format!("map/terrain/colormap_water_{level}.dds"), encode_dds(w, h, &[90, 60, 30, 255].repeat((w * h) as usize))));
    }
    files
}

fn frame() -> GeographyFrame {
    GeographyFrame { width: W as usize, height: H as usize }
}

fn land(center: (f64, f64), radius: f64) -> ResolvedLand {
    ResolvedLand {
        id: "isle".into(),
        kind: LandTag,
        name: None,
        tags: Vec::new(),
        note: None,
        area: ResolvedArea::disc(GeoPoint { x: center.0, y: center.1 }, radius, frame()),
        land_kind: Some(LandKind::Island),
        region_id: None,
        region_source: None,
        biome: None,
        fertility: None,
        elevation_base: 0.3,
        coast_detail: 0.5,
    }
}

fn island_geography(center: (f64, f64), radius: f64) -> ResolvedGeography {
    let mut geography = ResolvedGeography::empty(frame());
    geography.lands.push(land(center, radius));
    geography.ranges.push(ResolvedRange {
        id: "spine".into(),
        kind: RangeTag,
        name: None,
        tags: Vec::new(),
        note: None,
        path: ResolvedPolyline::new(
            vec![center.0 - 0.02, center.0 + 0.02],
            vec![center.1 - 0.04, center.1 + 0.04],
            vec![0.008, 0.008],
            vec![0.6, 0.6],
            false,
            frame(),
        ),
        profile: RangeProfile::Ridge,
        asymmetry: 0.0,
        snowline: None,
        spurs: 0.0,
        barrier: RangeBarrier::None,
        pass_ids: Vec::new(),
    });
    geography
}

fn operation(geography: &ResolvedGeography, seed: i64) -> Value {
    json!({
        "id": "isle",
        "geography": serde_json::to_value(geography).unwrap(),
        "seed": seed,
        "states": { "owner": "AAA", "provincesPerState": 3, "capitalVictoryPoints": 5 },
        "region": { "name": "Isle" },
        "supply": { "nodes": true, "railways": true },
    })
}

struct Answer {
    header: Value,
    files: BTreeMap<String, (Option<String>, Vec<u8>)>,
}

fn run(files: &[ScannedFile], operation: Value) -> Result<Answer, Value> {
    run_with(files, operation, &[])
}

fn run_with(files: &[ScannedFile], operation: Value, mask: &[u8]) -> Result<Answer, Value> {
    let mut payload = Vec::new();
    let entries: Vec<Value> = files
        .iter()
        .map(|f| {
            payload.extend_from_slice(&f.bytes);
            json!({ "displayPath": f.display_path, "relativePath": f.relative_path, "rootKind": "mod", "loadOrder": 1, "sha256": f.sha256, "length": f.bytes.len() })
        })
        .collect();
    payload.extend_from_slice(mask);
    let mut registry = Registry::new();
    hoi4_map::register(&mut registry);
    let request = json!({ "files": entries, "operation": operation });
    let response = registry.dispatch("map.add_landmass", &OpContext::default(), &request, &payload).expect("registered");
    let header = response.result?;
    let mut at = 0usize;
    let mut out = BTreeMap::new();
    for entry in header["files"].as_array().unwrap() {
        let length = entry["length"].as_u64().unwrap() as usize;
        out.insert(
            entry["relativePath"].as_str().unwrap().to_string(),
            (entry["beforeSha256"].as_str().map(str::to_string), response.payload[at..at + length].to_vec()),
        );
        at += length;
    }
    assert_eq!(at, response.payload.len());
    Ok(Answer { header, files: out })
}

fn after(base: &[ScannedFile], answer: &Answer) -> Vec<ScannedFile> {
    let mut files: Vec<ScannedFile> = base.iter().filter(|f| !answer.files.contains_key(&f.relative_path)).cloned().collect();
    for (path, (_, bytes)) in &answer.files {
        files.push(file(path, bytes.clone()));
    }
    files
}

fn errors(index: &MapIndex) -> BTreeSet<(String, String)> {
    validate::validate(index, &Options::default())
        .diagnostics
        .into_iter()
        .filter(|d| matches!(d.severity, Severity::Error | Severity::Blocker))
        .map(|d| (d.code, d.message))
        .collect()
}

fn refusal(result: Result<Answer, Value>) -> String {
    match result {
        Ok(_) => panic!("expected a refusal"),
        Err(error) => error["code"].as_str().unwrap().to_string(),
    }
}

const CENTER: (f64, f64) = (0.70, 0.5);

#[test]
fn adds_an_island_without_new_errors_or_region_changes() {
    let base = world();
    let before = MapIndex::build(base.clone(), SourceRoots::default()).unwrap();
    let answer = run(&base, operation(&island_geography(CENTER, 0.08), 7)).unwrap();
    let files = after(&base, &answer);
    let index = MapIndex::build(files, SourceRoots::default()).unwrap();
    let new_errors: Vec<_> = errors(&index).difference(&errors(&before)).cloned().collect();
    assert!(new_errors.is_empty(), "new error findings: {new_errors:#?}");

    // Exactly one region file in the plan, and it is new; every existing region is unchanged.
    let region_files: Vec<_> = answer.files.iter().filter(|(p, _)| p.starts_with("map/strategicregions/")).collect();
    assert_eq!(region_files.len(), 1);
    assert_eq!(region_files[0].1.0, None);
    for region in &before.regions {
        let now = index.regions.iter().find(|r| r.id == region.id).unwrap();
        assert_eq!(now.provinces, region.provinces, "region {} changed", region.id);
    }
    let new_region = answer.header["summary"]["strategicRegion"].as_i64().unwrap();
    let members = &index.regions.iter().find(|r| r.id == new_region).unwrap().provinces;
    assert!(members.len() >= 2, "the island should get several provinces: {members:?}");
    assert!(members.iter().all(|&id| id > before.definitions.iter().map(|d| d.id).max().unwrap()));

    // Existing definition rows keep every field but `coastal`.
    for definition in &before.definitions {
        let now = index.definition(definition.id).unwrap();
        assert_eq!((now.color, &now.kind, &now.terrain, now.continent), (definition.color, &definition.kind, &definition.terrain, definition.continent));
    }
    // Sea provinces keep their ids and stay one piece.
    let raster = index.raster.as_ref().unwrap();
    let before_raster = before.raster.as_ref().unwrap();
    for definition in before.definitions.iter().filter(|d| d.kind == "sea" && before_raster.geometry(d.id).is_some()) {
        assert!(raster.geometry(definition.id).is_some(), "sea province {} vanished", definition.id);
        assert!(raster.components.get(&definition.id).is_none_or(|&parts| parts <= 1));
    }
    // New states hold only island land provinces, owned as asked.
    let states: Vec<i64> = answer.header["summary"]["states"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert!(!states.is_empty());
    for id in &states {
        let state = index.state(*id).unwrap();
        assert_eq!(state.owner.as_deref(), Some("AAA"));
        assert!(state.provinces.iter().all(|p| members.contains(p)));
    }
    // The island is drawn: land heights, an edited normal and colour map.
    assert!(answer.files.contains_key("map/heightmap.bmp"));
    assert!(answer.files.contains_key("map/world_normal.bmp"));
    assert!(answer.files.contains_key("map/terrain/colormap_rgb_cityemissivemask_a.dds"));
    assert!(answer.files.contains_key("map/weatherpositions.txt"));
}

#[test]
fn the_plan_is_deterministic() {
    let base = world();
    let first = run(&base, operation(&island_geography(CENTER, 0.08), 7)).unwrap();
    let second = run(&base, operation(&island_geography(CENTER, 0.08), 7)).unwrap();
    let hashes = |a: &Answer| a.files.iter().map(|(p, (_, b))| (p.clone(), hoi4_core::canonical::sha256_hex(b))).collect::<Vec<_>>();
    assert_eq!(hashes(&first), hashes(&second));
    let other = run(&base, operation(&island_geography(CENTER, 0.08), 8)).unwrap();
    assert_ne!(first.files["map/heightmap.bmp"].1, other.files["map/heightmap.bmp"].1);
}

#[test]
fn refuses_land_under_or_beside_the_island() {
    // Over the continent, and one pixel off its coast.
    assert_eq!(refusal(run(&world(), operation(&island_geography((0.15, 0.5), 0.05), 1))), "MAP_LANDMASS_OVER_LAND");
    let beside = (f64::from(LAND.2) + 20.0) / f64::from(W);
    assert_eq!(refusal(run(&world(), operation(&island_geography((beside, 0.5), 0.042), 1))), "MAP_LANDMASS_OVER_LAND");
}

#[test]
fn refuses_the_map_edge() {
    assert_eq!(refusal(run(&world(), operation(&island_geography((0.97, 0.5), 0.05), 1))), "MAP_LANDMASS_AT_EDGE");
}

#[test]
fn refuses_a_sea_province_that_would_vanish() {
    // Sea cell 320..384 x 64..128 (centre 352, 96) lies wholly under a disc of 51 pixels.
    assert_eq!(refusal(run(&world(), operation(&island_geography((352.0 / 512.0, 96.0 / 256.0), 0.1), 1))), "MAP_LANDMASS_SEA_SPLIT");
}

fn polygon_island(points: &[(f64, f64)]) -> ResolvedGeography {
    let mut geography = ResolvedGeography::empty(frame());
    let mut isle = land((0.0, 0.0), 0.01);
    isle.coast_detail = 0.0;
    let ring = hoi4_map::relief::geography::ResolvedRing::oriented(
        points.iter().map(|p| p.0 / f64::from(W)).collect(),
        points.iter().map(|p| p.1 / f64::from(H)).collect(),
        true,
    );
    isle.area = ResolvedArea::from_rings(vec![ring], Vec::new()).unwrap();
    geography.lands.push(isle);
    geography
}

#[test]
fn refuses_a_cut_that_splits_a_strategic_region() {
    // A tall thin island across sea cell 256..320 x 64..128 cuts it in two; its east piece goes
    // to the next cell of the same row region, but the row region itself falls apart.
    let geography = polygon_island(&[(285.0, 40.0), (291.0, 40.0), (291.0, 150.0), (285.0, 150.0)]);
    let mut op = operation(&geography, 1);
    op["provinces"] = json!({ "landProvincePixels": 100.0 });
    assert_eq!(refusal(run(&world(), op)), "MAP_LANDMASS_REGION_SPLIT");
}

#[test]
fn gives_a_cut_off_sea_pocket_to_its_neighbour() {
    // An L-shaped island cuts the top-right corner of sea cell 256..320 x 64..128 off the cell;
    // the pocket goes to the cell on its right, which is in the same strategic region.
    let geography = polygon_island(&[(304.0, 58.0), (310.0, 58.0), (310.0, 76.0), (326.0, 76.0), (326.0, 82.0), (304.0, 82.0)]);
    let mut op = operation(&geography, 1);
    op["provinces"] = json!({ "landProvincePixels": 100.0 });
    let base = world();
    let before = MapIndex::build(base.clone(), SourceRoots::default()).unwrap();
    let answer = run(&base, op).unwrap();
    assert!(answer.header["summary"]["seaPixelsMovedBetweenProvinces"].as_u64().unwrap() > 0);
    let index = MapIndex::build(after(&base, &answer), SourceRoots::default()).unwrap();
    let new_errors: Vec<_> = errors(&index).difference(&errors(&before)).cloned().collect();
    assert!(new_errors.is_empty(), "new error findings: {new_errors:#?}");
    for region in &before.regions {
        assert_eq!(index.regions.iter().find(|r| r.id == region.id).unwrap().provinces, region.provinces);
    }
    let raster = index.raster.as_ref().unwrap();
    let cell = province_at(260, 70) as i64;
    assert!(raster.components.get(&cell).is_none_or(|&parts| parts <= 1));
}

#[test]
fn refuses_more_than_one_piece_from_a_mask_image() {
    let bytes = encode_bmp(120, 60, 24, &[], |x, y| if ((10..40).contains(&x) || (70..110).contains(&x)) && (10..50).contains(&y) { [255; 3] } else { [0; 3] });
    let mut op = operation(&ResolvedGeography::empty(frame()), 1);
    op["maskImage"] = json!({ "displayPath": "mask.bmp", "sha256": hoi4_core::canonical::sha256_hex(&bytes), "size": bytes.len(), "x": 280, "y": 100 });
    assert_eq!(refusal(run_with(&world(), op, &bytes)), "MAP_LANDMASS_NOT_ONE_PIECE");
}

#[test]
fn refuses_the_province_id_limit() {
    let base = world_with(&["65530;9;9;9;sea;false;ocean;0"]);
    assert_eq!(refusal(run(&base, operation(&island_geography(CENTER, 0.08), 1))), "MAP_LANDMASS_PROVINCE_LIMIT");
}

#[test]
fn refuses_what_the_relief_cannot_represent() {
    let mut op = operation(&island_geography(CENTER, 0.08), 1);
    op["geography"]["straits"] = json!([{ "id": "gap" }]);
    assert_eq!(refusal(run(&world(), op)), "MAP_LANDMASS_UNREPRESENTABLE");
    // A lake on the island's coast.
    let mut geography = island_geography(CENTER, 0.08);
    geography.lakes.push(ResolvedLake {
        id: "shore".into(),
        kind: LakeTag,
        name: None,
        tags: Vec::new(),
        note: None,
        area: ResolvedArea::disc(GeoPoint { x: CENTER.0 + 0.08, y: CENTER.1 }, 0.015, frame()),
        shape: LakeShape::Disc,
        depth_class: "shallow".into(),
        outflow_id: None,
        gameplay: LakeGameplay::Lake,
        land_id: None,
    });
    assert_eq!(refusal(run(&world(), operation(&geography, 1))), "MAP_LANDMASS_UNREPRESENTABLE");
}

#[test]
fn refuses_unknown_references() {
    let mut op = operation(&island_geography(CENTER, 0.08), 1);
    op["states"]["owner"] = json!("ZZZ");
    assert_eq!(refusal(run(&world(), op)), "MAP_LANDMASS_UNKNOWN_REFERENCE");
    let mut op = operation(&island_geography(CENTER, 0.08), 1);
    op["continent"] = json!("nowhere");
    assert_eq!(refusal(run(&world(), op)), "MAP_LANDMASS_UNKNOWN_REFERENCE");
}

#[test]
fn refuses_an_island_too_small_for_a_province() {
    let mut op = operation(&island_geography(CENTER, 0.08), 1);
    op["provinces"] = json!({ "landProvincePixels": 1.0e6 });
    assert_eq!(refusal(run(&world(), op)), "MAP_LANDMASS_TOO_SMALL");
}
