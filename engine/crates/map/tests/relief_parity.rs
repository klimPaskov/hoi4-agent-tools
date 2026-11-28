//! The Rust relief port against the TypeScript relief (`synthesizeTerrain`): for each fixture that
//! `scripts/relief-parity.ts` wrote from project-owned geographies, the same input must give the
//! same bytes in every output raster.

use std::path::Path;

use hoi4_map::relief::geography::ResolvedGeography;
use hoi4_map::relief::land::{KindRasterOptions, rasterize_geography_kind};
use hoi4_map::relief::macro_relief::ReliefScaleName;
use hoi4_map::relief::terrain::{PartialReliefSettings, TerrainRiverSettings, TerrainSynthesisInput, synthesize_terrain};
use serde_json::Value;

fn sha(data: &[u8]) -> String {
    hoi4_core::canonical::sha256_hex(data)
}

fn sha_f32(data: &[f32]) -> String {
    let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
    hoi4_core::canonical::sha256_hex(&bytes)
}

fn run(name: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/relief-parity").join(format!("{name}.json"));
    let fixture: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let geography: ResolvedGeography = serde_json::from_value(fixture["geography"].clone()).unwrap();
    let (width, height) = (fixture["width"].as_u64().unwrap() as usize, fixture["height"].as_u64().unwrap() as usize);
    let seed = fixture["seed"].as_f64().unwrap();
    let kind = rasterize_geography_kind(&geography, &KindRasterOptions { width, height, seed });
    let relief = fixture["relief"].as_object().map(|r| PartialReliefSettings {
        scale: r.get("scale").and_then(Value::as_str).map(|s| serde_json::from_value::<ReliefScaleName>(Value::String(s.into())).unwrap()),
        detail: r.get("detail").and_then(Value::as_f64),
    });
    let rivers = fixture["rivers"]
        .as_object()
        .map(|r| TerrainRiverSettings { density: r.get("density").and_then(Value::as_f64), count: r.get("count").and_then(Value::as_f64) });
    let terrain = synthesize_terrain(&TerrainSynthesisInput {
        geography: &geography,
        width,
        height,
        seed,
        kind: &kind,
        relief,
        rivers,
        rainfall: None,
        adjust_height: None,
        painted: None,
    })
    .unwrap();
    let hashes = &fixture["hashes"];
    let actual = [
        ("kind", sha(&kind)),
        ("heights", sha(&terrain.heights)),
        ("normals", sha(&terrain.normals)),
        ("riverBitmap", sha(&terrain.river_bitmap)),
        ("riverOrder", sha(&terrain.river_order)),
        ("elevation", sha_f32(&terrain.elevation)),
        ("snow", sha(&terrain.snow)),
        ("paintedSnow", sha(&terrain.painted_snow)),
        ("barrierStrength", sha(&terrain.fields.barrier.strength)),
        ("barrierSources", sha(&terrain.fields.barrier.sources)),
        ("valley", sha(&terrain.fields.valley.data)),
        ("crestDistance", sha(&terrain.fields.crest_distance.data)),
        ("mountain", sha(&terrain.fields.mountain.data)),
    ];
    let mismatched: Vec<&str> = actual.iter().filter(|(key, value)| hashes[*key].as_str() != Some(value.as_str())).map(|(key, _)| *key).collect();
    assert!(mismatched.is_empty(), "{name}: the Rust relief differs from the TypeScript relief in {mismatched:?}");
    assert_eq!(terrain.rivers.len() as u64, fixture["riverCount"].as_u64().unwrap(), "{name}: river count");
    let codes: Vec<&str> = terrain.notes.iter().map(|n| n.code.as_str()).collect();
    let expected: Vec<&str> = fixture["notes"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(codes, expected, "{name}: notes");
}

#[test]
fn island_matches_the_typescript_relief() {
    run("island");
}

#[test]
fn relief_world_matches_the_typescript_relief() {
    run("relief-world");
}
