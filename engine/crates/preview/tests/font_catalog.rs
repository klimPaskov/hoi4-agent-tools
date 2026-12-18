//! The shared font cases (`engine/fixtures/fonts/catalog-cases.json`), which the TypeScript
//! window renderer passes too: both font forms (`bitmapfont` with `.fnt` files up to game 1.20.2,
//! `truetypefont` with `.font` fontfiles groups from game 1.20.3), languages, overrides and mods
//! that override either form. Then TrueType text drawn on a canvas.

use std::fs;
use std::path::{Path, PathBuf};

use hoi4_preview::canvas::{Canvas, Rect};
use hoi4_preview::font_def::ResolvedFont;
use hoi4_preview::{Assets, LayerRoot};
use serde::Deserialize;

#[derive(Deserialize)]
struct Cases {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    layers: Vec<Layer>,
    expect: Vec<Expect>,
    #[serde(default)]
    measure: Vec<Measure>,
    #[serde(default)]
    missing: Vec<Missing>,
}

#[derive(Deserialize)]
struct Layer {
    name: String,
    files: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Expect {
    font: String,
    language: String,
    resolved: Option<ResolvedFont>,
}

#[derive(Deserialize)]
struct Measure {
    font: String,
    language: String,
    text: String,
    width: f64,
}

#[derive(Deserialize)]
struct Missing {
    font: String,
    language: String,
    text: String,
    missing: Vec<String>,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/fonts")
}

fn temporary(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("hoi4-fonts-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn build(case: &Case, root: &Path) -> Assets {
    let mut layers = Vec::new();
    for layer in &case.layers {
        let path = root.join(&layer.name);
        for (relative, content) in &layer.files {
            let target = path.join(relative);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            match content.strip_prefix('@') {
                Some(fixture) => fs::copy(fixtures().join(fixture), &target).map(|_| ()).unwrap(),
                None => fs::write(&target, content).unwrap(),
            }
        }
        layers.push(LayerRoot { name: layer.name.clone(), path, replace_paths: Vec::new() });
    }
    Assets::new(layers)
}

#[test]
fn every_shared_case_resolves_and_measures_as_expected() {
    let text = fs::read_to_string(fixtures().join("catalog-cases.json")).unwrap();
    let cases: Cases = serde_json::from_str(&text).unwrap();
    assert!(cases.cases.len() >= 4);
    for (index, case) in cases.cases.iter().enumerate() {
        let root = temporary(&format!("case{index}"));
        let assets = build(case, &root);
        for expect in &case.expect {
            let got = assets.font_definition(&expect.font, &expect.language);
            match &expect.resolved {
                Some(resolved) => assert_eq!(got.as_ref().ok(), Some(resolved), "{}: {} {}", case.name, expect.font, expect.language),
                None => assert!(got.is_err(), "{}: {} should not resolve", case.name, expect.font),
            }
        }
        for measure in &case.measure {
            let font = assets.font(&measure.font, &measure.language).unwrap_or_else(|e| panic!("{}: {e}", case.name));
            let width = f64::from(font.measure(&measure.text));
            assert!((width - measure.width).abs() <= 1.0, "{}: {:?} measured {width}, expected {}", case.name, measure.text, measure.width);
        }
        for missing in &case.missing {
            let font = assets.font(&missing.font, &missing.language).unwrap();
            let got: Vec<String> = missing.text.chars().filter(|c| !c.is_whitespace() && !font.has_glyph(*c)).map(String::from).collect();
            assert_eq!(got, missing.missing, "{}: {:?} in {}", case.name, missing.text, missing.language);
        }
        let _ = fs::remove_dir_all(&root);
    }
}

fn first_case_assets(name: &str) -> (Assets, PathBuf) {
    let text = fs::read_to_string(fixtures().join("catalog-cases.json")).unwrap();
    let cases: Cases = serde_json::from_str(&text).unwrap();
    let root = temporary(name);
    (build(&cases.cases[0], &root), root)
}

fn pixel(canvas: &Canvas, x: i32, y: i32) -> [u8; 4] {
    let index = ((y as u32 * canvas.image.width + x as u32) * 4) as usize;
    canvas.image.rgba[index..index + 4].try_into().unwrap()
}

#[test]
fn truetype_text_stands_on_the_declared_baseline_with_its_effects() {
    let (assets, root) = first_case_assets("draw");
    let font = assets.font("fixture_title", "l_english").unwrap();
    assert_eq!(font.line_height(), 26);
    assert_eq!(font.baseline(), 20);
    let mut canvas = Canvas::new(80, 40);
    canvas.fill([40, 60, 80, 255]);
    // "I" is a post from the baseline to 0.7 em: rows 20 - 14 = 6 to 19 at size 20, columns
    // 1.6 to 3.6 from the pen. The line's top is row 2, so the baseline is row 22.
    let missing = font.draw_line(&mut canvas, "I", 10, 2);
    assert!(missing.is_empty());
    // The face, darkened by the gradient below 35% of the line, in the face colour's hue.
    let face = pixel(&canvas, 12, 20);
    assert!(face[0] > 150 && face[0] >= face[1] && face[1] >= face[2], "face {face:?}");
    // Above the glyph top and right of it: the dark outline.
    let outline = pixel(&canvas, 15, 12);
    assert!(outline[0] < 40 && outline[2] < 80, "outline {outline:?}");
    // Far away: the background.
    assert_eq!(pixel(&canvas, 70, 35), [40, 60, 80, 255]);
    // Nothing above the line's top minus the effects' reach.
    assert_eq!(pixel(&canvas, 12, 0), [40, 60, 80, 255]);
    // Colour codes recolour the face.
    let mut coded = Canvas::new(80, 40);
    coded.fill([0, 0, 0, 255]);
    font.draw_line(&mut coded, "§GI", 10, 2);
    let green = pixel(&coded, 12, 12);
    assert!(green[2] > green[0] && green[1] > green[0], "§G {green:?}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_language_takes_its_own_files_and_metrics() {
    let (assets, root) = first_case_assets("language");
    let english = assets.font("fixture_title", "l_english").unwrap();
    let japanese = assets.font("fixture_title", "l_japanese").unwrap();
    assert!(!english.has_glyph('一'));
    assert!(japanese.has_glyph('一') && japanese.has_glyph('A'));
    assert_eq!(japanese.line_height(), 28);
    let mut canvas = Canvas::new(120, 40);
    let missing = japanese.draw_centered(&mut canvas, "A一口", Rect::new(0, 0, 120, 40));
    assert!(missing.is_empty());
    assert!(canvas.image.rgba.chunks_exact(4).any(|p| p[3] > 0));
    let missing = english.draw_line(&mut canvas, "A一", 0, 0);
    assert_eq!(missing, vec!['一']);
    // Without antialiasing every face pixel is fully on or off.
    let small = assets.font("fixture_small", "l_english").unwrap();
    let mut hard = Canvas::new(40, 20);
    small.draw_line(&mut hard, "A", 2, 2);
    assert!(hard.image.rgba.chunks_exact(4).all(|p| p[3] == 0 || p[3] == 255));
    let _ = fs::remove_dir_all(root);
}
