//! Scene to pictures: the SVG variants, their PNG rasters, the evidence JSON and the PNG diff.
//!
//! Adapted from `renderGuiScene` and `compareGuiImages` in `src/hoi4_agent_tools/gui/renderer.ts`
//! and `comparePngImages` in `core/image-diff.ts` (main b55a8aad). The SVG text equals Node's.
//! The PNG comes from `resvg` where Node rasterises with sharp (librsvg), so a PNG can differ
//! from Node's in anti-aliased pixels: see `raster.rs`.

use std::sync::atomic::{AtomicBool, Ordering};

use hoi4_core::canonical::{canonical_json, sha256_hex};
use serde_json::json;

use crate::budget::{RENDER_MAX_PIXELS, RenderBudget, RenderDimensionLimits, assert_render_dimensions};
use crate::error::GuiError;
use crate::limits::GUI_SCENE_MAX_ELEMENTS;
use crate::raster::{Raster, encode_png};
use crate::svg::{hierarchy_to_svg, overlay_to_svg, scene_layout_evidence, scene_to_svg, view_for};
use crate::tooltext::ToolTextFactory;
use crate::types::*;

pub const DEFAULT_VARIANTS: [GuiRenderVariant; 5] = [
    GuiRenderVariant::Full,
    GuiRenderVariant::Cropped,
    GuiRenderVariant::Annotated,
    GuiRenderVariant::ClickRegions,
    GuiRenderVariant::SourceMap,
];

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), GuiError> {
    match cancel {
        Some(flag) if flag.load(Ordering::Relaxed) => Err(GuiError::new("OPERATION_CANCELLED", "The operation was cancelled")),
        _ => Ok(()),
    }
}

/// Render a scene to every requested variant. `budget` is shared across the request, as in the
/// TypeScript, and `cancel` is polled between variants.
pub fn render_gui_scene(
    scene: &GuiScene,
    variants: &[GuiRenderVariant],
    text: &dyn ToolTextFactory,
    cancel: Option<&AtomicBool>,
    budget: &mut RenderBudget,
) -> Result<GuiRenderResult, GuiError> {
    if scene.elements.len() > GUI_SCENE_MAX_ELEMENTS {
        let mut details = serde_json::Map::new();
        details.insert("elements".into(), json!(scene.elements.len()));
        details.insert("maximumElements".into(), json!(GUI_SCENE_MAX_ELEMENTS));
        return Err(GuiError::with_details(
            "GUI_RENDER_ELEMENT_BUDGET_BLOCKED",
            "GUI scene exceeds the fixed render element ceiling",
            details,
        ));
    }
    struct Prepared {
        variant: GuiRenderVariant,
        view: crate::svg::View,
        svg: String,
    }
    let mut prepared: Vec<Prepared> = Vec::with_capacity(variants.len());
    for &variant in variants {
        check_cancel(cancel)?;
        let view = view_for(scene, variant);
        budget.reserve(view.width, view.height, &format!("GUI {} variant", variant.as_str()), RenderDimensionLimits::default())?;
        let svg = scene_to_svg(scene, variant, text)?;
        prepared.push(Prepared { variant, view, svg });
    }
    let mut images: Vec<GuiRenderedImage> = Vec::with_capacity(prepared.len());
    let full = prepared.iter().find(|item| item.variant == GuiRenderVariant::Full);
    match full {
        None => {
            for item in &prepared {
                assert_render_dimensions(
                    item.view.width,
                    item.view.height,
                    &format!("GUI {} Sharp raster", item.variant.as_str()),
                    RenderDimensionLimits::default(),
                )?;
                budget.reserve_raster_operation(
                    &format!("gui-variant:{}", sha256_hex(item.svg.as_bytes())),
                    &format!("GUI {} SVG rasterization", item.variant.as_str()),
                )?;
                let raster = Raster::from_svg(&item.svg)?;
                check_cancel(cancel)?;
                images.push(GuiRenderedImage {
                    variant: item.variant,
                    svg: item.svg.clone(),
                    png: encode_png(&raster),
                    width: item.view.width,
                    height: item.view.height,
                });
            }
        }
        Some(full) => {
            assert_render_dimensions(full.view.width, full.view.height, "GUI full Sharp raster", RenderDimensionLimits::default())?;
            budget.reserve_raster_operation(
                &format!("gui-variant:{}", sha256_hex(full.svg.as_bytes())),
                "GUI full SVG rasterization",
            )?;
            let base = Raster::from_svg(&full.svg)?;
            // Derived variants are rasterised one at a time, as in the TypeScript.
            for item in &prepared {
                if item.variant == GuiRenderVariant::Full {
                    images.push(GuiRenderedImage {
                        variant: item.variant,
                        svg: item.svg.clone(),
                        png: encode_png(&base),
                        width: item.view.width,
                        height: item.view.height,
                    });
                    continue;
                }
                check_cancel(cancel)?;
                budget.reserve_raster_operation(
                    &format!("gui-derived-variant:{}", sha256_hex(item.svg.as_bytes())),
                    &format!("GUI {} derived rasterization", item.variant.as_str()),
                )?;
                let derived = if item.variant == GuiRenderVariant::Cropped {
                    base.extract(
                        item.view.view_box.x as u32,
                        item.view.view_box.y as u32,
                        item.view.width as u32,
                        item.view.height as u32,
                    )
                } else {
                    let overlay = Raster::from_svg(&overlay_to_svg(scene, item.variant, text))?;
                    base.composite_over(&overlay)
                };
                check_cancel(cancel)?;
                images.push(GuiRenderedImage {
                    variant: item.variant,
                    svg: item.svg.clone(),
                    png: encode_png(&derived),
                    width: item.view.width,
                    height: item.view.height,
                });
            }
        }
    }
    let layout = canonical_json(&json!({
        "offline": true,
        "renderer": "hoi4-agent-tools",
        "scene": scene_layout_evidence(scene),
    }));
    let scenario = canonical_json(&json!({ "offline": true, "scenario": scene.scenario }));
    Ok(GuiRenderResult {
        scene: scene.clone(),
        images,
        hierarchy_svg: hierarchy_to_svg(scene, text)?,
        layout_json: format!("{layout}\n"),
        scenario_json: format!("{scenario}\n"),
        diagnostics: scene.diagnostics.clone(),
        fidelity: scene.fidelity.clone(),
    })
}

/// The PNG diff of two renders (`comparePngImages` with the GUI threshold of 8).
pub fn compare_gui_images(
    left_png: &[u8],
    right_png: &[u8],
    budget: &mut RenderBudget,
) -> Result<GuiComparisonResult, GuiError> {
    compare_png_images(left_png, right_png, 8, budget)
}

pub fn compare_png_images(
    left_png: &[u8],
    right_png: &[u8],
    threshold: i32,
    budget: &mut RenderBudget,
) -> Result<GuiComparisonResult, GuiError> {
    let left = Raster::from_png(left_png, "left comparison PNG")?;
    let right = Raster::from_png(right_png, "right comparison PNG")?;
    let (left_width, left_height) = (i64::from(left.width()), i64::from(left.height()));
    let (right_width, right_height) = (i64::from(right.width()), i64::from(right.height()));
    assert_render_dimensions(left_width, left_height, "left comparison PNG", RenderDimensionLimits::default())?;
    assert_render_dimensions(right_width, right_height, "right comparison PNG", RenderDimensionLimits::default())?;
    let width = left_width.max(right_width);
    let height = left_height.max(right_height);
    budget.reserve(width, height, "left comparison normalized plane", RenderDimensionLimits::default())?;
    budget.reserve(width, height, "right comparison normalized plane", RenderDimensionLimits::default())?;
    budget.reserve(width, height, "comparison diff plane", RenderDimensionLimits::default())?;
    let left_plane = left.extended_straight_rgba(width as u32, height as u32);
    let right_plane = right.extended_straight_rgba(width as u32, height as u32);
    let mut output = vec![0u8; (width * height * 4) as usize];
    let mut changed_pixels: u64 = 0;
    for pixel in 0..(width * height) as usize {
        let offset = pixel * 4;
        let delta = (0..4)
            .map(|channel| (i32::from(left_plane[offset + channel]) - i32::from(right_plane[offset + channel])).abs())
            .max()
            .unwrap_or(0);
        if delta > threshold {
            changed_pixels += 1;
            output[offset..offset + 4].copy_from_slice(&[255, 58, 94, 255]);
        } else {
            let sum = u32::from(left_plane[offset]) + u32::from(left_plane[offset + 1]) + u32::from(left_plane[offset + 2]);
            let luminance = (f64::from(sum) / 3.0 + 0.5).floor() as u8;
            output[offset..offset + 4].copy_from_slice(&[luminance, luminance, luminance, 96]);
        }
    }
    assert_render_dimensions(width, height, "comparison diff Sharp raster", RenderDimensionLimits::default())?;
    if width * height > RENDER_MAX_PIXELS {
        return Err(GuiError::new("RENDER_PIXELS_BLOCKED", "comparison diff exceeds the fixed per-artifact pixel ceiling"));
    }
    let png = encode_png(&Raster::from_straight_rgba(width as u32, height as u32, output));
    let changed_ratio = changed_pixels as f64 / (width * height) as f64;
    let json = canonical_json(&json!({
        "offline": true,
        "width": width,
        "height": height,
        "changedPixels": changed_pixels,
        "changedRatio": changed_ratio,
        "threshold": threshold,
    }));
    Ok(GuiComparisonResult { width, height, changed_pixels, changed_ratio, png, json: format!("{json}\n") })
}
