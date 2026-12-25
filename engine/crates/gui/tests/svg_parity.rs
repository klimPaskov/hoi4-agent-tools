//! The SVG, layout JSON and scenario JSON of a synthetic scene equal the bytes the TypeScript
//! renderer wrote (`scripts/gui-svg-fixture.ts`), and the PNG rasters agree with sharp's.

use std::fs;
use std::path::PathBuf;

use hoi4_gui::raster::Raster;
use hoi4_gui::svg::{scene_layout_evidence, scene_to_svg};
use hoi4_gui::tooltext::{TextOptions, ToolTextFactory, ToolTextRenderer};
use hoi4_gui::budget::RenderBudget;
use hoi4_gui::{GuiRenderVariant, GuiScene, render_gui_scene};

/// The fixture draws no tool-font text, so any call to the text renderer is a defect.
struct NoText;

impl ToolTextRenderer for NoText {
    fn measure(&self, text: &str, _: f64) -> f64 {
        panic!("unexpected measure of {text}");
    }
    fn render(&mut self, text: &str, _: &TextOptions) -> String {
        panic!("unexpected tool text {text}");
    }
    fn definitions(&self) -> String {
        String::new()
    }
}

impl ToolTextFactory for NoText {
    fn start(&self) -> Box<dyn ToolTextRenderer> {
        Box::new(NoText)
    }
}

/// Hierarchy labels use tool text; this stand-in draws nothing so the rest can be checked.
struct SilentText;

impl ToolTextRenderer for SilentText {
    fn measure(&self, _: &str, _: f64) -> f64 {
        0.0
    }
    fn render(&mut self, _: &str, _: &TextOptions) -> String {
        String::new()
    }
    fn definitions(&self) -> String {
        String::new()
    }
}

impl ToolTextFactory for SilentText {
    fn start(&self) -> Box<dyn ToolTextRenderer> {
        Box::new(SilentText)
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn text(name: &str) -> String {
    String::from_utf8(fixture(name)).expect("utf8 fixture")
}

fn scene(name: &str) -> GuiScene {
    serde_json::from_slice(&fixture(name)).expect("the scene fixture reads as a GuiScene")
}

#[test]
fn the_scene_survives_a_round_trip_through_the_wire_type() {
    let source = text("scene.json");
    let value: serde_json::Value = serde_json::from_str(source.trim_end()).unwrap();
    let parsed = scene("scene.json");
    let again = serde_json::to_value(&parsed).unwrap();
    assert_eq!(hoi4_core::canonical::canonical_json(&again), hoi4_core::canonical::canonical_json(&value));
}

#[test]
fn every_variant_svg_equals_node() {
    let scene = scene("scene.json");
    for (variant, name) in [
        (GuiRenderVariant::Full, "scene.full.svg"),
        (GuiRenderVariant::Cropped, "scene.cropped.svg"),
        (GuiRenderVariant::SourceMap, "scene.source-map.svg"),
    ] {
        let rust = scene_to_svg(&scene, variant, &NoText).unwrap();
        let node = text(name);
        assert!(rust == node, "{name} differs at byte {}", first_difference(&rust, &node));
    }
}

#[test]
fn a_transparent_scenario_has_no_backdrop_and_equals_node() {
    let scene = scene("scene-transparent.json");
    let rust = scene_to_svg(&scene, GuiRenderVariant::Full, &NoText).unwrap();
    let node = text("scene-transparent.full.svg");
    assert!(rust == node, "differs at byte {}", first_difference(&rust, &node));
    assert!(!rust.contains("#17202a"));
}

#[test]
fn the_evidence_json_equals_node() {
    let scene = scene("scene.json");
    let result = render_gui_scene(
        &scene,
        &[GuiRenderVariant::Full, GuiRenderVariant::Cropped, GuiRenderVariant::SourceMap],
        &SilentText,
        None,
        &mut RenderBudget::default(),
    )
    .unwrap();
    assert_eq!(result.scenario_json, text("scene.scenario.json"));
    assert!(result.layout_json == text("scene.layout.json"), "layout differs at byte {}", first_difference(&result.layout_json, &text("scene.layout.json")));
    let _ = scene_layout_evidence(&scene);
}

/// Mean absolute channel difference and the share of pixels that differ by more than 8 in any
/// channel, against the PNG sharp wrote.
fn raster_difference(rust_png: &[u8], node_png: &[u8]) -> (f64, f64) {
    let rust = Raster::from_png(rust_png, "rust").unwrap();
    let node = Raster::from_png(node_png, "node").unwrap();
    assert_eq!((rust.width(), rust.height()), (node.width(), node.height()));
    let mut total = 0u64;
    let mut changed = 0usize;
    for (left, right) in rust.rgba().chunks_exact(4).zip(node.rgba().chunks_exact(4)) {
        let delta: Vec<i32> = (0..4).map(|c| (i32::from(left[c]) - i32::from(right[c])).abs()).collect();
        total += delta.iter().map(|d| *d as u64).sum::<u64>();
        if delta.iter().any(|d| *d > 8) {
            changed += 1;
        }
    }
    let pixels = (rust.width() * rust.height()) as f64;
    (total as f64 / (pixels * 4.0), changed as f64 / pixels)
}

#[test]
fn the_pngs_agree_with_sharp_except_at_anti_aliased_edges() {
    let scene = scene("scene.json");
    let result = render_gui_scene(
        &scene,
        &[GuiRenderVariant::Full, GuiRenderVariant::Cropped, GuiRenderVariant::SourceMap],
        &SilentText,
        None,
        &mut RenderBudget::default(),
    )
    .unwrap();
    for (index, name) in ["scene.full.png", "scene.cropped.png", "scene.source-map.png"].into_iter().enumerate() {
        let image = &result.images[index];
        let (mean, share) = raster_difference(&image.png, &fixture(name));
        eprintln!("{name}: mean channel difference {mean:.4}, differing pixels {:.4}%", share * 100.0);
        assert!(share < 0.02, "{name}: {:.2}% of the pixels differ by more than 8", share * 100.0);
    }
}

fn first_difference(left: &str, right: &str) -> usize {
    left.bytes().zip(right.bytes()).position(|(a, b)| a != b).unwrap_or(left.len().min(right.len()))
}
