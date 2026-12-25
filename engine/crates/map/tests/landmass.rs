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

/// The island's province terrain, by name, at a latitude of the desert belt.
fn island_terrain(look: &str) -> BTreeMap<String, usize> {
    let base = world();
    let mut operation = operation(&island_geography((0.70, 0.31), 0.08), 1);
    operation["look"] = json!(look);
    operation["provinces"] = json!({ "landProvincePixels": 150 });
    let answer = run(&base, operation).unwrap();
    let index = MapIndex::build(after(&base, &answer), SourceRoots::default()).unwrap();
    let last = base_last_id(&base);
    let mut counts = BTreeMap::new();
    for definition in index.definitions.iter().filter(|d| d.id > last && d.kind == "land") {
        *counts.entry(definition.terrain.clone()).or_insert(0) += 1;
    }
    counts
}

fn base_last_id(base: &[ScannedFile]) -> i64 {
    MapIndex::build(base.to_vec(), SourceRoots::default()).unwrap().definitions.iter().map(|d| d.id).max().unwrap()
}

#[test]
fn a_temperate_island_is_not_desert_and_an_arid_one_is() {
    let fertile = island_terrain("fertile");
    assert!(!fertile.contains_key("desert"), "{fertile:?}");
    assert!(["plains", "forest", "jungle"].iter().filter(|&&kind| fertile.contains_key(kind)).count() >= 2, "{fertile:?}");
    let arid = island_terrain("arid");
    assert!(arid.contains_key("desert"), "{arid:?}");
}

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

/// The sea floor drawn in the water colour maps belongs to the map: an island adds a shallow ring at
/// its coast that fades out, and nothing beyond it. A wide patch of new sea with hard edges showed
/// in the game round every added island.
#[test]
fn keeps_the_sea_floor_beyond_a_narrow_ring_that_fades() {
    const HEADER: usize = 128;
    // The ring's outer edge on this map: 28 pixels at the base game's width, scaled by the 0.35 floor.
    const END: f64 = 28.0 * 0.35;
    let mut base = world();
    for level in 0..3u32 {
        let (w, h) = (W >> (level + 1), H >> (level + 1));
        let floor: Vec<u8> = (0..w * h).flat_map(|i| [(20 + i * 7 % 40) as u8, (10 + i * 5 % 30) as u8, (5 + i * 3 % 20) as u8, 255]).collect();
        base = replace(base, &format!("map/terrain/colormap_water_{level}.dds"), encode_dds(w, h, &floor));
    }
    let answer = run(&base, operation(&island_geography(CENTER, 0.08), 7)).unwrap();
    let old = MapIndex::build(base.clone(), SourceRoots::default()).unwrap();
    let new = MapIndex::build(after(&base, &answer), SourceRoots::default()).unwrap();
    let is_land = |index: &MapIndex, x: u32, y: u32| {
        index.definition(i64::from(index.raster.as_ref().unwrap().inner.province_ids[(y * W + x) as usize])).is_some_and(|d| d.kind != "sea")
    };
    let island: Vec<(f64, f64)> = (0..H)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .filter(|&(x, y)| is_land(&new, x, y) && !is_land(&old, x, y))
        .map(|(x, y)| (f64::from(x), f64::from(y)))
        .collect();
    assert!(!island.is_empty());
    for level in 0..3u32 {
        let path = format!("map/terrain/colormap_water_{level}.dds");
        let before = &base.iter().find(|f| f.relative_path == path).unwrap().bytes[HEADER..];
        let now = &answer.files[&path].1[HEADER..];
        let factor = 1 << (level + 1);
        let (w, h) = (W / factor, H / factor);
        let (mut near, mut outer) = (0, 0);
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (f64::from(x * factor), f64::from(y * factor));
                let distance = island.iter().map(|&(ix, iy)| (ix - px).hypot(iy - py)).fold(f64::INFINITY, f64::min);
                let at = ((y * w + x) * 4) as usize;
                let change = (0..3).map(|c| now[at + c].abs_diff(before[at + c])).max().unwrap();
                if distance >= END {
                    assert_eq!(change, 0, "level {level}: texel {x},{y} changed {distance:.1} pixels from the island");
                } else if distance > END * 0.85 {
                    outer += 1;
                    assert!(change <= 20, "level {level}: texel {x},{y} jumps by {change} at the ring's outer edge");
                } else if distance <= 2.0 && change > 30 {
                    near += 1;
                }
            }
        }
        assert!(near > 0, "level {level}: no shallow water at the coast");
        assert!(level > 0 || outer > 0);
    }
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
    // Sea cell 320..384 x 64..128 (centre 352, 96) lies wholly under a disc of 51 pixels. With
    // absorbCoveredSeaProvinces off (the default), the covered province is refused.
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

/// `base` with one file's bytes replaced.
fn replace(mut base: Vec<ScannedFile>, path: &str, bytes: Vec<u8>) -> Vec<ScannedFile> {
    let at = base.iter().position(|f| f.relative_path == path).unwrap();
    base[at] = file(path, bytes);
    base
}

/// Every line of `before` again in `after`, in order, with only the `coastal` field (the sixth)
/// allowed to differ; then only new lines, each ending in `newline`.
fn assert_rows_kept(before: &[u8], after: &[u8], newline: &str) {
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).unwrap();
    let (before, after) = (text(before), text(after));
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    assert!(new.len() > old.len(), "no rows were appended");
    let without_coastal = |line: &str| {
        let mut fields: Vec<&str> = line.split(';').collect();
        if fields.len() > 5 {
            fields[5] = "";
        }
        fields.join(";")
    };
    for (a, b) in old.iter().zip(&new) {
        assert_eq!(without_coastal(a), without_coastal(b), "row changed beyond its coastal field");
    }
    for line in &new[old.len()..] {
        assert!(line.ends_with(newline), "appended row {line:?} does not end in {newline:?}");
        assert!(newline == "\r\n" || !line.ends_with("\r\n"), "appended row {line:?} brought CRLF into an LF file");
    }
}

#[test]
fn keeps_the_bom_newlines_and_comments_of_the_files_it_appends_to() {
    let base = world();
    let definitions = base.iter().find(|f| f.relative_path == "map/definition.csv").unwrap().bytes.clone();
    let mut with_bom = vec![0xEF, 0xBB, 0xBF];
    with_bom.extend_from_slice(&definitions);
    let base = replace(base, "map/definition.csv", with_bom.clone());
    const SUPPLY: &[u8] = b"# kept supply comment\r\n1 1\r\n";
    let base = replace(base, "map/supply_nodes.txt", SUPPLY.to_vec());
    let answer = run(&base, operation(&island_geography(CENTER, 0.08), 7)).unwrap();

    let planned = &answer.files["map/definition.csv"].1;
    assert!(planned.starts_with(&[0xEF, 0xBB, 0xBF]), "the BOM of definition.csv was dropped");
    assert_rows_kept(&with_bom, planned, "\r\n");
    let supply = &answer.files["map/supply_nodes.txt"].1;
    assert!(supply.starts_with(SUPPLY), "existing supply bytes changed: {:?}", String::from_utf8_lossy(supply));
    let appended = String::from_utf8_lossy(&supply[SUPPLY.len()..]).into_owned();
    assert!(
        !appended.is_empty() && appended.ends_with("\r\n") && !appended.replace("\r\n", "").contains('\n'),
        "appended supply lines are not CRLF: {appended:?}"
    );

    // An LF definition.csv gets LF rows.
    let lf = String::from_utf8(definitions).unwrap().replace("\r\n", "\n").into_bytes();
    let base = replace(world(), "map/definition.csv", lf.clone());
    let answer = run(&base, operation(&island_geography(CENTER, 0.08), 7)).unwrap();
    assert_rows_kept(&lf, &answer.files["map/definition.csv"].1, "\n");
}

#[test]
fn small_island_regions_are_connected_and_two_provinces_border() {
    // Issue 223: a strategic region of exactly two land provinces that do not border each other
    // crashes the game. The partition's sampling grid follows its window and adds extra sites in
    // high or wet land, so no single size forces two provinces: small islands of several sizes and
    // seeds are planned, every island region must be one connected piece, a two-province region
    // must border, and at least one case must give exactly two provinces.
    let base = world();
    let mut two = 0usize;
    for side in [8.0, 10.0, 12.0, 14.0, 16.0] {
        for seed in 1..=3 {
            let (x, y) = (400.0, 152.0);
            let geography = polygon_island(&[(x, y), (x + side, y), (x + side, y + side), (x, y + side)]);
            let mut op = operation(&geography, seed);
            op["provinces"] = json!({ "landProvincePixels": 60.0 });
            let answer = run(&base, op).unwrap_or_else(|e| panic!("side {side}, seed {seed}: {e}"));
            let index = MapIndex::build(after(&base, &answer), SourceRoots::default()).unwrap();
            let raster = index.raster.as_ref().unwrap();
            let region = answer.header["summary"]["strategicRegion"].as_i64().unwrap();
            let members = &index.regions.iter().find(|r| r.id == region).unwrap().provinces;
            let land: Vec<i64> = members.iter().copied().filter(|&id| index.definition(id).is_some_and(|d| d.kind == "land")).collect();
            // One connected piece: a flood over province adjacency from the first member.
            let mut reached = BTreeSet::from([members[0]]);
            let mut stack = vec![members[0]];
            while let Some(id) = stack.pop() {
                for &next in members {
                    if !reached.contains(&next) && raster.adjacent(id, next) {
                        reached.insert(next);
                        stack.push(next);
                    }
                }
            }
            assert_eq!(reached.len(), members.len(), "side {side}, seed {seed}: island region {members:?} is not connected");
            if land.len() == 2 {
                two += 1;
                assert!(raster.adjacent(land[0], land[1]), "side {side}, seed {seed}: the two provinces {land:?} do not border");
            }
        }
    }
    assert!(two > 0, "no case gave a two-province island; adjust the sizes so the issue 223 rule is exercised");
}

/// A naval strategic region file of the synthetic world.
fn sea_region(id: u32, provinces: &[u32]) -> Vec<u8> {
    format!(
        "strategic_region={{\n\tid={id}\n\tname=\"STRATEGICREGION_{id}\"\n\tprovinces={{\n\t\t{} \n\t}}\n\tnaval_terrain=water_deep_ocean\n\tweather={{\n\t\tperiod={{\n\t\t\tbetween={{ 0.0 30.11 }}\n\t\t\ttemperature={{ -5.0 10.0 }}\n\t\t\tno_phenomenon=0.5\n\t\t\train_light=0.5\n\t\t\train_heavy=0.0\n\t\t\tsnow=0.0\n\t\t\tblizzard=0.0\n\t\t\tarctic_water=0.0\n\t\t\tmud=0.0\n\t\t\tsandstorm=0.0\n\t\t\tmin_snow_level=0.0\n\t\t}}\n\t}}\n}}\n",
        provinces.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")
    )
    .into_bytes()
}

/// The sea cell of row 1, column `column` (64 x 64 pixels).
fn row_one_cell(column: u32) -> u32 {
    province_at(column * SEA_CELL + SEA_CELL / 2, SEA_CELL + SEA_CELL / 2)
}

/// The world with sea row 1 split into region 3 (`west` columns) and a new region 7 (`east`).
fn split_row_one(west: &[u32], east: &[u32]) -> Vec<ScannedFile> {
    let ids = |columns: &[u32]| columns.iter().map(|&c| row_one_cell(c)).collect::<Vec<_>>();
    let mut base = replace(world(), "map/strategicregions/3-sea.txt", sea_region(3, &ids(west)));
    base.push(file("map/strategicregions/7-sea.txt", sea_region(7, &ids(east))));
    base
}

/// The island over the whole sea cell of row 1, column 5 (320..384 x 64..128), absorbing it.
fn absorbing(geography: &ResolvedGeography) -> Value {
    let mut op = operation(geography, 1);
    op["absorbCoveredSeaProvinces"] = json!(true);
    op
}

const OVER_CELL: (f64, f64) = (352.0 / 512.0, 96.0 / 256.0);

#[test]
fn absorbs_a_covered_sea_province_as_island_land() {
    let mut base = split_row_one(&[0, 1, 2, 3, 4], &[5, 6, 7]);
    let cell = i64::from(row_one_cell(5));
    // A name written for the sea stays, with a warning.
    let mut names = vec![0xEF, 0xBB, 0xBF];
    names.extend_from_slice(format!("l_english:\n PROV{cell}:0 \"Deep Water\"\n").as_bytes());
    base.push(file("localisation/english/provinces_l_english.yml", names));
    let before = MapIndex::build(base.clone(), SourceRoots::default()).unwrap();
    let answer = run(&base, absorbing(&island_geography(OVER_CELL, 0.1))).unwrap();
    assert_eq!(answer.header["summary"]["seaProvincesAbsorbed"], json!([cell]));
    assert!(
        answer.header["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "MAP_LANDMASS_ABSORBED_NAME" && w["details"]["province"] == json!(cell)),
        "{}",
        answer.header["warnings"]
    );
    let index = MapIndex::build(after(&base, &answer), SourceRoots::default()).unwrap();
    let new_errors: Vec<_> = errors(&index).difference(&errors(&before)).cloned().collect();
    assert!(new_errors.is_empty(), "new error findings: {new_errors:#?}");

    // The province keeps its id and colour and is land now, in the island's region and a new state.
    let (old, now) = (before.definition(cell).unwrap(), index.definition(cell).unwrap());
    assert_eq!((now.color, now.kind.as_str()), (old.color, "land"));
    let region = answer.header["summary"]["strategicRegion"].as_i64().unwrap();
    assert!(index.regions.iter().find(|r| r.id == region).unwrap().provinces.contains(&cell));
    let states: Vec<i64> = answer.header["summary"]["states"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert_eq!(states.iter().filter(|&&s| index.state(s).unwrap().provinces.contains(&cell)).count(), 1);
    // Its old region lost it and nothing else; it stays one connected piece of two cells.
    let east = &index.regions.iter().find(|r| r.id == 7).unwrap().provinces;
    assert_eq!(east, &vec![i64::from(row_one_cell(6)), i64::from(row_one_cell(7))]);
    assert!(index.raster.as_ref().unwrap().adjacent(east[0], east[1]));
    let region_files: BTreeSet<&str> = answer.files.keys().filter(|p| p.starts_with("map/strategicregions/")).map(String::as_str).collect();
    assert!(region_files.contains("map/strategicregions/7-sea.txt"));
    assert!(!region_files.contains("map/strategicregions/3-sea.txt"));
    // Every other definition row is unchanged but for coastal flags.
    for definition in before.definitions.iter().filter(|d| d.id != cell) {
        let now = index.definition(definition.id).unwrap();
        assert_eq!((now.color, &now.kind, &now.terrain), (definition.color, &definition.kind, &definition.terrain));
    }
}

#[test]
fn refuses_to_absorb_a_province_used_as_sea() {
    let base = split_row_one(&[0, 1, 2, 3, 4], &[5, 6, 7]);
    let cell = row_one_cell(5);
    // Each sea role on its own map: the refusal names every use.
    let header = "From;To;Type;Through;start_x;start_y;stop_x;stop_y;adjacency_rule_name;Comment\r\n";
    let terminator = "-1;-1;;-1;-1;-1;-1;-1;-1\r\n";
    let cases: Vec<(&str, Vec<ScannedFile>)> = vec![
        ("adjacency from", replace(base.clone(), "map/adjacencies.csv", format!("{header}{cell};1;sea;20;-1;-1;-1;-1;;\r\n{terminator}").into_bytes())),
        ("adjacency to", replace(base.clone(), "map/adjacencies.csv", format!("{header}1;{cell};sea;20;-1;-1;-1;-1;;\r\n{terminator}").into_bytes())),
        ("adjacency through", replace(base.clone(), "map/adjacencies.csv", format!("{header}1;2;sea;{cell};-1;-1;-1;-1;;\r\n{terminator}").into_bytes())),
        ("supply_node", replace(base.clone(), "map/supply_nodes.txt", format!("1 1\n1 {cell}\n").into_bytes())),
        ("railway", replace(base.clone(), "map/railways.txt", format!("1 2 1 {cell}\n").into_bytes())),
        ("building_position", replace(base.clone(), "map/buildings.txt", format!("1;naval_base;300.00;10.00;90.00;0.00;{cell}\n").into_bytes())),
        ("default_map", {
            let mut files = base.clone();
            files.push(file(
                "map/default.map",
                format!("definitions = \"definition.csv\"\nprovinces = \"provinces.bmp\"\nsea_starts = {{ {cell} }}\n").into_bytes(),
            ));
            files
        }),
        ("state", {
            let states = base.iter().find(|f| f.relative_path == "history/states/2-east.txt").unwrap();
            let text = String::from_utf8(states.bytes.clone()).unwrap().replacen("provinces = { ", &format!("provinces = {{ {cell} "), 1);
            replace(base.clone(), "history/states/2-east.txt", text.into_bytes())
        }),
    ];
    for (case, files) in cases {
        let error = run(&files, absorbing(&island_geography(OVER_CELL, 0.1))).err().unwrap_or_else(|| panic!("{case}: expected a refusal"));
        assert_eq!(error["code"], "MAP_LANDMASS_SEA_REFERENCED", "{case}: {error}");
        let references = error["references"].as_array().unwrap();
        let (kind, role) = case.split_once(' ').unwrap_or((case, ""));
        assert!(
            references.iter().any(|r| r["kind"] == kind && r["province"] == json!(cell) && (role.is_empty() || r["role"] == role)),
            "{case}: {references:?}"
        );
    }
}

#[test]
fn refuses_a_stale_mask_image_and_one_past_the_map() {
    let bytes = encode_bmp(40, 40, 24, &[], |x, y| if (8..32).contains(&x) && (8..32).contains(&y) { [255; 3] } else { [0; 3] });
    let mut op = operation(&ResolvedGeography::empty(frame()), 1);
    op["maskImage"] = json!({ "displayPath": "mask.bmp", "sha256": hoi4_core::canonical::sha256_hex(b"other bytes"), "size": bytes.len(), "x": 280, "y": 100 });
    assert_eq!(refusal(run_with(&world(), op, &bytes)), "MAP_SOURCE_STALE");
    let mut op = operation(&ResolvedGeography::empty(frame()), 1);
    op["maskImage"] = json!({ "displayPath": "mask.bmp", "sha256": hoi4_core::canonical::sha256_hex(&bytes), "size": bytes.len(), "x": W - 20, "y": 100 });
    assert_eq!(refusal(run_with(&world(), op, &bytes)), "MAP_LANDMASS_AT_EDGE");
}

#[test]
fn refuses_to_absorb_the_last_province_of_a_region() {
    let base = split_row_one(&[0, 1, 2, 3, 4, 6, 7], &[5]);
    assert_eq!(refusal(run(&base, absorbing(&island_geography(OVER_CELL, 0.1)))), "MAP_LANDMASS_REGION_EMPTY");
}

#[test]
fn refuses_to_absorb_a_province_that_holds_its_region_together() {
    // Row 1 is one region of eight cells; without column 5 it falls in two.
    assert_eq!(refusal(run(&world(), absorbing(&island_geography(OVER_CELL, 0.1)))), "MAP_LANDMASS_REGION_SPLIT");
}

#[test]
fn refuses_to_absorb_a_province_under_a_lake() {
    let base = split_row_one(&[0, 1, 2, 3, 4], &[5, 6, 7]);
    let mut geography = island_geography(OVER_CELL, 0.1);
    geography.ranges.clear();
    geography.lakes.push(ResolvedLake {
        id: "inner".into(),
        kind: LakeTag,
        name: None,
        tags: Vec::new(),
        note: None,
        area: ResolvedArea::disc(GeoPoint { x: OVER_CELL.0, y: OVER_CELL.1 }, 0.02, frame()),
        shape: LakeShape::Disc,
        depth_class: "shallow".into(),
        outflow_id: None,
        gameplay: LakeGameplay::Lake,
        land_id: None,
    });
    assert_eq!(refusal(run(&base, absorbing(&geography))), "MAP_LANDMASS_UNREPRESENTABLE");
}

/// Issue 363: an absorbed sea province is split like the rest of the island's land, so it is no
/// larger than three times the median island province.
#[test]
fn an_absorbed_sea_province_is_not_left_whole_among_smaller_provinces() {
    let base = split_row_one(&[0, 1, 2, 3, 4], &[5, 6, 7]);
    let cell = i64::from(row_one_cell(5));
    let before = MapIndex::build(base.clone(), SourceRoots::default()).unwrap();
    let first_new = before.definitions.iter().map(|d| d.id).max().unwrap() + 1;
    let answer = run(&base, absorbing(&island_geography(OVER_CELL, 0.1))).unwrap();
    let index = MapIndex::build(after(&base, &answer), SourceRoots::default()).unwrap();
    let raster = index.raster.as_ref().unwrap();
    let mut sizes: Vec<u64> =
        index.definitions.iter().filter(|d| d.id >= first_new && d.kind == "land").filter_map(|d| raster.geometry(d.id).map(|g| g.count)).collect();
    sizes.sort_unstable();
    let median = sizes[sizes.len() / 2];
    let absorbed = raster.geometry(cell).unwrap().count;
    assert!(absorbed <= 3 * median, "absorbed province {cell} has {absorbed} pixels, median island province {median}");
    assert!(sizes.iter().all(|&s| s * 3 >= median), "a province under a third of the median {median} in {sizes:?}");
    // No sliver state: every new state holds at least a third of the median state's land.
    let states: Vec<i64> = answer.header["summary"]["states"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    let mut state_sizes: Vec<u64> =
        states.iter().map(|&s| index.state(s).unwrap().provinces.iter().filter_map(|&p| raster.geometry(p).map(|g| g.count)).sum()).collect();
    state_sizes.sort_unstable();
    let state_median = state_sizes[state_sizes.len() / 2];
    assert!(state_sizes.iter().all(|&s| s * 3 >= state_median), "a state under a third of the median {state_median} in {state_sizes:?}");
    // No new province has a one-pixel corridor, a hole or a second piece for the map check to report.
    let new_land: Vec<i64> = index.definitions.iter().filter(|d| d.id >= first_new && d.kind == "land").map(|d| d.id).chain([cell]).collect();
    let flagged: Vec<(i64, &str)> = new_land
        .iter()
        .flat_map(|&id| {
            [
                raster.thin.contains(&id).then_some((id, "one-pixel corridor")),
                raster.holes.get(&id).is_some_and(|&h| h > 0).then_some((id, "hole")),
                raster.components.get(&id).is_some_and(|&c| c > 1).then_some((id, "second piece")),
            ]
        })
        .flatten()
        .collect();
    assert!(flagged.is_empty(), "new provinces the map check flags: {flagged:?}");
}
