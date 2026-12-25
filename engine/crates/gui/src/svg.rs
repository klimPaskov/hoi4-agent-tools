//! The scene to SVG half of the GUI renderer.
//!
//! Adapted from `src/hoi4_agent_tools/gui/renderer.ts` (main b55a8aad): `TextureDefinitions`,
//! `sceneGlyphDefinitions`, `renderText`, the sprite drawing modes, `renderOverlay`, `viewFor`,
//! `sceneToSvg`, `hierarchyToSvg`, `sceneLayoutEvidence` and `renderGallerySvg`. The markup is
//! written exactly as the TypeScript writes it, so an SVG is byte-equal to Node's.

use std::collections::{BTreeMap, HashMap};

use base64::Engine as _;
use hoi4_core::canonical::{canonical_json, compare_code_units, sha256_hex};
use serde_json::{Map, Value, json};

use crate::budget::{RenderDimensionLimits, assert_render_dimensions};
use crate::error::GuiError;
use crate::jsfmt::{escape_xml, f, finite, fixed9, js_number};
use crate::tooltext::{TextOptions, ToolTextFactory, ToolTextRenderer};
use crate::types::*;

fn hash20(value: &str) -> String {
    sha256_hex(value.as_bytes())[..20].to_string()
}

fn rect_attributes(rect: &GuiRect) -> String {
    format!(r#"x="{}" y="{}" width="{}" height="{}""#, f(rect.x), f(rect.y), f(rect.width), f(rect.height))
}

fn colour_for(value: &str) -> String {
    format!("#{}", &sha256_hex(value.as_bytes())[..6])
}

fn outline_definition_id(key: &str) -> String {
    format!("gui-font-outline-{}", hash20(key))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BitmapLayer {
    Face,
    Border,
}

fn bitmap_definition_id(key: &str, layer: BitmapLayer) -> String {
    let infix = if layer == BitmapLayer::Face { "" } else { "border-" };
    format!("gui-font-bitmap-{infix}{}", hash20(key))
}

/// The textures of one SVG. Each texture's bytes are written once, as a unit-square symbol in
/// `<defs>`, and every draw is a `<use>` that stretches it over its rectangle.
#[derive(Default)]
struct TextureDefinitions {
    ids: HashMap<String, String>,
}

impl TextureDefinitions {
    fn id(&mut self, data_uri: &str) -> String {
        if let Some(id) = self.ids.get(data_uri) {
            return id.clone();
        }
        let id = format!("gui-texture-{}", hash20(data_uri));
        self.ids.insert(data_uri.to_string(), id.clone());
        id
    }

    /// The texture stretched over `rect`, like `<image preserveAspectRatio="none">`.
    fn use_texture(&mut self, data_uri: &str, rect: &GuiRect, attributes: &str) -> String {
        format!(r##"<use{attributes} href="#{}" {}/>"##, self.id(data_uri), rect_attributes(rect))
    }

    fn definitions(&self) -> String {
        let mut entries: Vec<(&String, &String)> = self.ids.iter().collect();
        entries.sort_by(|left, right| compare_code_units(left.1, right.1));
        entries
            .into_iter()
            .map(|(data_uri, id)| {
                format!(
                    r#"<symbol id="{id}" viewBox="0 0 1 1" preserveAspectRatio="none"><image width="1" height="1" href="{data_uri}" preserveAspectRatio="none"/></symbol>"#
                )
            })
            .collect()
    }
}

struct BitmapGlyph<'a> {
    data_uri: &'a str,
    border_data_uri: Option<&'a str>,
    width: f64,
    height: f64,
}

fn scene_glyph_definitions(scene: &GuiScene) -> String {
    let mut outlines: BTreeMap<&str, &str> = BTreeMap::new();
    let mut bitmaps: BTreeMap<&str, BitmapGlyph<'_>> = BTreeMap::new();
    let mut elements: Vec<&GuiSceneElement> = scene.elements.iter().collect();
    if let Some(tooltip) = &scene.tooltip_preview {
        elements.push(&tooltip.text_element);
    }
    for element in elements {
        let Some(text) = &element.text else { continue };
        for line in &text.glyph_lines {
            for glyph in &line.glyphs {
                match glyph {
                    GuiTextGlyph::Outline { key, path, .. } => {
                        outlines.insert(key, path);
                    }
                    GuiTextGlyph::Bitmap { key, data_uri, border_data_uri, width, height, .. } => {
                        bitmaps.insert(
                            key,
                            BitmapGlyph {
                                data_uri,
                                border_data_uri: border_data_uri.as_deref(),
                                width: *width,
                                height: *height,
                            },
                        );
                    }
                }
            }
        }
    }
    // The maps sort by UTF-8 bytes. The TypeScript sorts by UTF-16 code units, so sort again.
    let mut outline_entries: Vec<(&str, &str)> = outlines.into_iter().collect();
    outline_entries.sort_by(|left, right| compare_code_units(left.0, right.0));
    let mut bitmap_entries: Vec<(&str, BitmapGlyph<'_>)> = bitmaps.into_iter().collect();
    bitmap_entries.sort_by(|left, right| compare_code_units(left.0, right.0));
    let mut out = String::new();
    for (key, path) in outline_entries {
        out.push_str(&format!(r#"<path id="{}" d="{path}"/>"#, outline_definition_id(key)));
    }
    for (key, glyph) in bitmap_entries {
        out.push_str(&format!(
            r#"<image id="{}" width="{}" height="{}" href="{}" preserveAspectRatio="none" image-rendering="optimizeSpeed" style="image-rendering:pixelated"/>"#,
            bitmap_definition_id(key, BitmapLayer::Face),
            f(glyph.width),
            f(glyph.height),
            glyph.data_uri
        ));
        if let Some(border) = glyph.border_data_uri {
            out.push_str(&format!(
                r#"<image id="{}" width="{}" height="{}" href="{border}" preserveAspectRatio="none" image-rendering="optimizeSpeed" style="image-rendering:pixelated"/>"#,
                bitmap_definition_id(key, BitmapLayer::Border),
                f(glyph.width),
                f(glyph.height)
            ));
        }
    }
    out
}

/// `/^#([0-9a-f]{6})([0-9a-f]{2})?$/i`: the colour and its alpha byte.
fn parse_hex_colour(colour: &str) -> Option<(&str, Option<&str>)> {
    let digits = colour.strip_prefix('#')?;
    let hex = |text: &str| text.bytes().all(|byte| byte.is_ascii_hexdigit());
    match digits.len() {
        6 if hex(digits) => Some((digits, None)),
        8 if hex(digits) => Some((&digits[..6], Some(&digits[6..]))),
        _ => None,
    }
}

fn bitmap_tint_markup(id: &str, colour: &str, glyphs: &str, rect: &GuiRect) -> String {
    let (rgb, alpha) = match parse_hex_colour(colour) {
        Some((rgb, alpha)) => (rgb, alpha.unwrap_or("ff")),
        None => ("ffffff", "ff"),
    };
    let opacity = finite(f64::from(u8::from_str_radix(alpha, 16).unwrap_or(255)) / 255.0);
    let fill_opacity =
        if opacity >= 1.0 { String::new() } else { format!(r#" fill-opacity="{}""#, js_number(opacity)) };
    let attributes = rect_attributes(rect);
    format!(
        r##"<defs><mask id="{id}" maskUnits="userSpaceOnUse" maskContentUnits="userSpaceOnUse" {attributes} style="mask-type:alpha"><g>{glyphs}</g></mask></defs><rect {attributes} fill="#{rgb}"{fill_opacity} mask="url(#{id})"/>"##
    )
}

fn actual_glyph_markup(
    glyph_line: &GuiTextGlyphLine,
    origin_x: f64,
    baseline: f64,
    horizontal_scale: f64,
    layer: BitmapLayer,
) -> String {
    match glyph_line.source {
        GlyphLineSource::FontkitPath => glyph_line
            .glyphs
            .iter()
            .filter_map(|glyph| match glyph {
                GuiTextGlyph::Outline { key, x, y, scale, .. } => Some(format!(
                    r##"<use href="#{}" transform="translate({} {}) scale({} {})"/>"##,
                    outline_definition_id(key),
                    f(origin_x + x * horizontal_scale),
                    f(baseline + y),
                    f(scale * horizontal_scale),
                    f(-scale)
                )),
                GuiTextGlyph::Bitmap { .. } => None,
            })
            .collect(),
        GlyphLineSource::BmfontAtlas => glyph_line
            .glyphs
            .iter()
            .filter_map(|glyph| match glyph {
                GuiTextGlyph::Bitmap { key, border_data_uri, x, y, .. } => {
                    if layer == BitmapLayer::Border && border_data_uri.is_none() {
                        return None;
                    }
                    let native_pixel_grid = (horizontal_scale - 1.0).abs() < 0.000_001;
                    let px = origin_x + x * horizontal_scale;
                    let py = baseline + y - glyph_line.baseline;
                    let (px, py) = if native_pixel_grid {
                        (crate::jsfmt::js_round(px), crate::jsfmt::js_round(py))
                    } else {
                        (px, py)
                    };
                    Some(format!(
                        r##"<use href="#{}" transform="translate({} {}) scale({} 1)" image-rendering="optimizeSpeed" style="image-rendering:pixelated"/>"##,
                        bitmap_definition_id(key, layer),
                        f(px),
                        f(py),
                        f(horizontal_scale)
                    ))
                }
                GuiTextGlyph::Outline { .. } => None,
            })
            .collect(),
        GlyphLineSource::DeterministicFallback => String::new(),
    }
}

/// `rect` shrunk to the texture's aspect ratio and centred, like `xMidYMid meet`.
fn contained_rect(rect: &GuiRect, width: f64, height: f64) -> GuiRect {
    if !(width > 0.0) || !(height > 0.0) || rect.width <= 0.0 || rect.height <= 0.0 {
        return *rect;
    }
    let scale = (rect.width / width).min(rect.height / height);
    GuiRect {
        x: rect.x + (rect.width - width * scale) / 2.0,
        y: rect.y + (rect.height - height * scale) / 2.0,
        width: width * scale,
        height: height * scale,
    }
}

const MISSING_FILL: &str = r##"fill="#331f3f" stroke="#ff42d0" stroke-width="1""##;

fn cross_path(rect: &GuiRect) -> String {
    format!(
        r##"<path d="M {} {} L {} {} M {} {} L {} {}" stroke="#ff42d0"/>"##,
        f(rect.x),
        f(rect.y),
        f(rect.x + rect.width),
        f(rect.y + rect.height),
        f(rect.x + rect.width),
        f(rect.y),
        f(rect.x),
        f(rect.y + rect.height)
    )
}

struct Drawing<'a> {
    text: &'a mut dyn ToolTextRenderer,
    textures: TextureDefinitions,
}

fn render_text(element: &GuiSceneElement, drawing: &mut Drawing<'_>) -> String {
    let Some(text) = &element.text else { return String::new() };
    if text.lines.is_empty() {
        return String::new();
    }
    let rect = element.unclipped_rect;
    let total_height = text.lines.len() as f64 * text.line_height;
    let first_top = match text.vertical_alignment {
        VerticalAlignment::Center => rect.y + (rect.height - total_height) / 2.0,
        VerticalAlignment::Bottom => rect.y + rect.height - total_height,
        VerticalAlignment::Top => rect.y,
    };
    let mut lines: Vec<String> = Vec::with_capacity(text.lines.len());
    for (index, line) in text.lines.iter().enumerate() {
        let width = text.line_widths.get(index).copied().unwrap_or(0.0);
        let origin_x = match text.horizontal_alignment {
            HorizontalAlignment::Center => rect.x + (rect.width - width) / 2.0,
            HorizontalAlignment::Right => rect.x + rect.width - width,
            HorizontalAlignment::Left => rect.x,
        };
        let glyph_line = text.glyph_lines.get(index);
        let line_top = first_top + index as f64 * text.line_height;
        let baseline = line_top
            + match glyph_line {
                None => text.line_height * 0.8,
                Some(glyph_line) if glyph_line.source == GlyphLineSource::DeterministicFallback => {
                    text.line_height * 0.8
                }
                Some(glyph_line) => glyph_line.baseline,
            };
        let horizontal_scale = match glyph_line {
            Some(glyph_line) if glyph_line.width > 0.0 && width > 0.0 => width / glyph_line.width,
            _ => 1.0,
        };
        let mut inline_icon_markup = String::new();
        for icon in text.inline_icons.iter().flatten().filter(|icon| icon.line_index == index) {
            let icon_rect = GuiRect {
                x: origin_x + icon.offset_x * horizontal_scale,
                y: line_top + (text.line_height - icon.height) / 2.0,
                width: icon.width * horizontal_scale,
                height: icon.height,
            };
            let drawn = match &icon.sprite {
                Some(sprite) if sprite.supported && sprite.data_uri.is_some() => {
                    let contained = contained_rect(&icon_rect, sprite.width, sprite.height);
                    drawing.textures.use_texture(
                        sprite.data_uri.as_deref().unwrap_or_default(),
                        &contained,
                        &format!(r#" data-inline-icon="{}""#, escape_xml(&icon.token)),
                    )
                }
                _ => format!(
                    r#"<g data-inline-icon-missing="{}"><rect {} {MISSING_FILL}/>{}</g>"#,
                    escape_xml(&icon.token),
                    rect_attributes(&icon_rect),
                    cross_path(&icon_rect)
                ),
            };
            inline_icon_markup.push_str(&drawn);
        }
        let colour_runs: &[GuiTextColourRun] =
            text.colour_runs.as_ref().and_then(|runs| runs.get(index)).map_or(&[], Vec::as_slice);
        let not_fallback = glyph_line.is_some_and(|line| line.source != GlyphLineSource::DeterministicFallback);
        if !colour_runs.is_empty() && not_fallback {
            let glyph_line = glyph_line.expect("checked above");
            let mut definitions: Vec<String> = Vec::new();
            let mut rendered_runs: Vec<String> = Vec::new();
            for (run_index, run) in colour_runs.iter().enumerate() {
                let key = format!("{}:{}:{}:{}", element.id, index, run_index, run.colour);
                let clip_id = format!("gui-font-run-clip-{}", hash20(&key));
                let run_x = origin_x + run.offset_x * horizontal_scale;
                definitions.push(format!(
                    r#"<clipPath id="{clip_id}"><rect x="{}" y="{}" width="{}" height="{}"/></clipPath>"#,
                    f(run_x - 0.25),
                    f(line_top - text.line_height),
                    f(run.width * horizontal_scale + 0.5),
                    f(text.line_height * 3.0)
                ));
                let glyphs = actual_glyph_markup(glyph_line, origin_x, baseline, horizontal_scale, BitmapLayer::Face);
                if glyph_line.source == GlyphLineSource::BmfontAtlas {
                    let face_filter_id = format!("gui-font-face-{}", hash20(&key));
                    let border_filter_id = format!("gui-font-border-{}", hash20(&key));
                    let run_rect = GuiRect {
                        x: run_x - 0.25,
                        y: line_top - text.line_height,
                        width: run.width * horizontal_scale + 0.5,
                        height: text.line_height * 3.0,
                    };
                    let border_glyphs =
                        actual_glyph_markup(glyph_line, origin_x, baseline, horizontal_scale, BitmapLayer::Border);
                    let border = if border_glyphs.is_empty() {
                        String::new()
                    } else {
                        bitmap_tint_markup(
                            &border_filter_id,
                            text.border_colour.as_deref().unwrap_or("#000000ff"),
                            &border_glyphs,
                            &run_rect,
                        )
                    };
                    rendered_runs.push(format!(
                        r##"<g clip-path="url(#{clip_id})" data-font-colour="{}">{border}{}</g>"##,
                        run.colour,
                        bitmap_tint_markup(&face_filter_id, &run.colour, &glyphs, &run_rect)
                    ));
                } else {
                    rendered_runs.push(format!(
                        r##"<g clip-path="url(#{clip_id})" fill="{}" stroke="{}" data-font-colour="{}">{glyphs}</g>"##,
                        run.colour,
                        text.border_colour.as_deref().unwrap_or("#12151a"),
                        run.colour
                    ));
                }
            }
            lines.push(format!(
                r#"<g data-hoi4-colour-runs="true" data-font-sha256="{}"><defs>{}</defs>{}{inline_icon_markup}</g>"#,
                glyph_line.source_hash,
                definitions.concat(),
                rendered_runs.concat()
            ));
            continue;
        }
        if !colour_runs.is_empty() {
            let mut runs = String::new();
            for run in colour_runs {
                let mut options = TextOptions::new(
                    origin_x + run.offset_x * horizontal_scale,
                    baseline,
                    text.font_size,
                    &run.colour,
                );
                options.stroke = Some(text.border_colour.clone().unwrap_or_else(|| "#12151a".to_string()));
                options.stroke_width = Some(0.6);
                if run.width > 0.0 {
                    options.target_width = Some(run.width * horizontal_scale);
                }
                runs.push_str(&drawing.text.render(&run.text, &options));
            }
            lines.push(format!(r#"<g data-hoi4-colour-runs="true">{runs}{inline_icon_markup}</g>"#));
            continue;
        }
        if let Some(glyph_line) = glyph_line.filter(|line| line.source == GlyphLineSource::FontkitPath) {
            let colour = text.colour.as_deref().unwrap_or("#f5f2e8");
            lines.push(format!(
                r#"<g data-font-sha256="{}" fill="{colour}" stroke="{}" data-font-colour="{colour}">{}{inline_icon_markup}</g>"#,
                glyph_line.source_hash,
                text.border_colour.as_deref().unwrap_or("#12151a"),
                actual_glyph_markup(glyph_line, origin_x, baseline, horizontal_scale, BitmapLayer::Face)
            ));
            continue;
        }
        if let Some(glyph_line) = glyph_line.filter(|line| line.source == GlyphLineSource::BmfontAtlas) {
            let glyphs = actual_glyph_markup(glyph_line, origin_x, baseline, horizontal_scale, BitmapLayer::Face);
            let border_glyphs =
                actual_glyph_markup(glyph_line, origin_x, baseline, horizontal_scale, BitmapLayer::Border);
            if text.colour.is_none() && border_glyphs.is_empty() {
                lines.push(format!(
                    r#"<g data-font-sha256="{}">{glyphs}{inline_icon_markup}</g>"#,
                    glyph_line.source_hash
                ));
                continue;
            }
            let colour = text.colour.as_deref().unwrap_or("#ffffffff");
            let face_filter_id =
                format!("gui-font-face-{}", hash20(&format!("{}:{}:{}", element.id, index, colour)));
            let border_colour = text.border_colour.as_deref().unwrap_or("#000000ff");
            let border_filter_id =
                format!("gui-font-border-{}", hash20(&format!("{}:{}:{}", element.id, index, border_colour)));
            let line_rect = GuiRect { x: origin_x, y: line_top, width, height: text.line_height };
            let border = if border_glyphs.is_empty() {
                String::new()
            } else {
                bitmap_tint_markup(&border_filter_id, border_colour, &border_glyphs, &line_rect)
            };
            lines.push(format!(
                r#"<g data-font-sha256="{}" data-font-colour="{colour}">{border}{}{inline_icon_markup}</g>"#,
                glyph_line.source_hash,
                bitmap_tint_markup(&face_filter_id, colour, &glyphs, &line_rect)
            ));
            continue;
        }
        let visible_line: String =
            line.chars().map(|c| if ('\u{E000}'..='\u{F8FF}').contains(&c) { ' ' } else { c }).collect();
        let mut options =
            TextOptions::new(origin_x, baseline, text.font_size, text.colour.as_deref().unwrap_or("#f5f2e8"));
        options.stroke = Some(text.border_colour.clone().unwrap_or_else(|| "#12151a".to_string()));
        options.stroke_width = Some(0.6);
        if width > 0.0 {
            options.target_width = Some(width);
        }
        lines.push(format!("<g>{}{inline_icon_markup}</g>", drawing.text.render(&visible_line, &options)));
    }
    let text_clip_id = format!("gui-text-clip-{}", hash20(&element.id));
    let clip_definition = if text.fixed_size {
        format!(r#"<defs><clipPath id="{text_clip_id}"><rect {}/></clipPath></defs>"#, rect_attributes(&rect))
    } else {
        String::new()
    };
    let clip = if text.fixed_size { format!(r##" clip-path="url(#{text_clip_id})""##) } else { String::new() };
    format!(
        r##"{clip_definition}<g data-source-id="{}" fill="#f5f2e8" stroke="#12151a" stroke-width="0.6" paint-order="stroke"{clip}>{}</g>"##,
        escape_xml(&element.source_id),
        lines.concat()
    )
}

fn render_sprite_image(sprite: &GuiTextureFrame, rect: &GuiRect, drawing: &mut Drawing<'_>) -> String {
    match (&sprite.data_uri, sprite.supported) {
        (Some(data_uri), true) => drawing.textures.use_texture(data_uri, rect, ""),
        _ => String::new(),
    }
}

fn render_sprite_slice(
    sprite: &GuiTextureFrame,
    source: &GuiRect,
    destination: &GuiRect,
    drawing: &mut Drawing<'_>,
) -> String {
    let Some(data_uri) = sprite.data_uri.as_deref().filter(|_| sprite.supported) else { return String::new() };
    if source.width <= 0.0 || source.height <= 0.0 || destination.width <= 0.0 || destination.height <= 0.0 {
        return String::new();
    }
    let whole = GuiRect { x: 0.0, y: 0.0, width: sprite.width, height: sprite.height };
    format!(
        r#"<svg {} viewBox="{} {} {} {}" preserveAspectRatio="none" overflow="hidden">{}</svg>"#,
        rect_attributes(destination),
        f(source.x),
        f(source.y),
        f(source.width),
        f(source.height),
        drawing.textures.use_texture(data_uri, &whole, "")
    )
}

fn render_tiled_sprite_slice(
    element: &GuiSceneElement,
    sprite: &GuiTextureFrame,
    source: &GuiRect,
    destination: &GuiRect,
    drawing: &mut Drawing<'_>,
) -> String {
    let Some(data_uri) = sprite.data_uri.as_deref().filter(|_| sprite.supported) else { return String::new() };
    if source.width <= 0.0 || source.height <= 0.0 || destination.width <= 0.0 || destination.height <= 0.0 {
        return String::new();
    }
    let tile_width = (source.width * element.scale).max(1.0);
    let tile_height = (source.height * element.scale).max(1.0);
    let id = format!(
        "gui-tile-{}",
        hash20(&format!(
            "{}:{}:{}:{}:{}",
            element.id,
            js_number(source.x),
            js_number(source.y),
            js_number(source.width),
            js_number(source.height)
        ))
    );
    let whole = GuiRect { x: 0.0, y: 0.0, width: sprite.width, height: sprite.height };
    format!(
        r##"<defs><pattern id="{id}" patternUnits="userSpaceOnUse" x="{}" y="{}" width="{}" height="{}"><svg width="{}" height="{}" viewBox="{} {} {} {}" preserveAspectRatio="none" overflow="hidden">{}</svg></pattern></defs><rect {} fill="url(#{id})"/>"##,
        f(destination.x),
        f(destination.y),
        f(tile_width),
        f(tile_height),
        f(tile_width),
        f(tile_height),
        f(source.x),
        f(source.y),
        f(source.width),
        f(source.height),
        drawing.textures.use_texture(data_uri, &whole, ""),
        rect_attributes(destination)
    )
}

fn render_cornered_tile(element: &GuiSceneElement, drawing: &mut Drawing<'_>) -> String {
    let rect = element.unclipped_rect;
    let (Some(sprite), Some(border)) = (element.sprite.as_ref(), element.sprite_border_size) else {
        return element.sprite.as_ref().map_or(String::new(), |sprite| render_sprite_image(sprite, &rect, drawing));
    };
    if !sprite.supported || sprite.data_uri.is_none() || border.width < 0.0 || border.height < 0.0 {
        return render_sprite_image(sprite, &rect, drawing);
    }
    let source_border_x = border.width.min(sprite.width / 2.0);
    let source_border_y = border.height.min(sprite.height / 2.0);
    let destination_border_x = (source_border_x * element.scale).min(rect.width / 2.0);
    let destination_border_y = (source_border_y * element.scale).min(rect.height / 2.0);
    let source_widths = [source_border_x, sprite.width - source_border_x * 2.0, source_border_x];
    let source_heights = [source_border_y, sprite.height - source_border_y * 2.0, source_border_y];
    let destination_widths = [destination_border_x, rect.width - destination_border_x * 2.0, destination_border_x];
    let destination_heights =
        [destination_border_y, rect.height - destination_border_y * 2.0, destination_border_y];
    let source_xs = [0.0, source_border_x, sprite.width - source_border_x];
    let source_ys = [0.0, source_border_y, sprite.height - source_border_y];
    let destination_xs = [rect.x, rect.x + destination_border_x, rect.x + rect.width - destination_border_x];
    let destination_ys = [rect.y, rect.y + destination_border_y, rect.y + rect.height - destination_border_y];
    let mut parts = String::new();
    for row in 0..3 {
        for column in 0..3 {
            let source = GuiRect {
                x: source_xs[column],
                y: source_ys[row],
                width: source_widths[column],
                height: source_heights[row],
            };
            let destination = GuiRect {
                x: destination_xs[column],
                y: destination_ys[row],
                width: destination_widths[column],
                height: destination_heights[row],
            };
            if row == 1 && column == 1 && element.sprite_tiling_center == Some(true) {
                parts.push_str(&render_tiled_sprite_slice(element, sprite, &source, &destination, drawing));
            } else {
                parts.push_str(&render_sprite_slice(sprite, &source, &destination, drawing));
            }
        }
    }
    parts
}

fn progress_layer(
    texture: Option<&GuiTextureFrame>,
    region: &GuiRect,
    colour: Option<&str>,
    rect: &GuiRect,
    drawing: &mut Drawing<'_>,
) -> String {
    if region.width <= 0.0 || region.height <= 0.0 {
        return String::new();
    }
    if let Some(colour) = colour {
        return format!(r#"<rect {} fill="{}"/>"#, rect_attributes(region), escape_xml(colour));
    }
    let Some(texture) = texture.filter(|texture| texture.supported && texture.data_uri.is_some()) else {
        return String::new();
    };
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return String::new();
    }
    let source = GuiRect {
        x: ((region.x - rect.x) / rect.width) * texture.width,
        y: ((region.y - rect.y) / rect.height) * texture.height,
        width: (region.width / rect.width) * texture.width,
        height: (region.height / rect.height) * texture.height,
    };
    render_sprite_slice(texture, &source, region, drawing)
}

fn render_progressbar(element: &GuiSceneElement, drawing: &mut Drawing<'_>) -> String {
    let rect = element.unclipped_rect;
    let ratio = element.progress_ratio.unwrap_or(1.0).clamp(0.0, 1.0);
    let horizontal = element.progress_horizontal != Some(false);
    let filled = if horizontal {
        GuiRect { x: rect.x, y: rect.y, width: rect.width * ratio, height: rect.height }
    } else {
        GuiRect { x: rect.x, y: rect.y + rect.height * (1.0 - ratio), width: rect.width, height: rect.height * ratio }
    };
    let remainder = if horizontal {
        GuiRect { x: rect.x + filled.width, y: rect.y, width: rect.width - filled.width, height: rect.height }
    } else {
        GuiRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height - filled.height }
    };
    let sprite = element.sprite.as_ref();
    let secondary = element.secondary_sprite.as_ref();
    let second_colour = element.progress_colours.as_ref().map(|c| c.second.as_str());
    let first_colour = element.progress_colours.as_ref().map(|c| c.first.as_str());
    let content = format!(
        "{}{}",
        progress_layer(secondary, &remainder, second_colour, &rect, drawing),
        progress_layer(sprite, &filled, first_colour, &rect, drawing)
    );
    let Some(filtering) = element.progress_shader.as_ref().and_then(|shader| shader.texture_filtering) else {
        return content;
    };
    let shrinking = [sprite, secondary]
        .into_iter()
        .flatten()
        .any(|texture| rect.width < texture.width || rect.height < texture.height);
    let mode = if shrinking { filtering.minification } else { filtering.magnification };
    format!(
        r#"<g image-rendering="{}">{content}</g>"#,
        if mode == TextureFilter::Nearest { "optimizeSpeed" } else { "optimizeQuality" }
    )
}

fn render_masked_shield(element: &GuiSceneElement, drawing: &mut Drawing<'_>) -> String {
    let rect = element.unclipped_rect;
    let Some(sprite) = element.sprite.as_ref().filter(|s| s.supported && s.data_uri.is_some()) else {
        return String::new();
    };
    let Some(mask) = element.secondary_sprite.as_ref().filter(|s| s.supported && s.data_uri.is_some()) else {
        return render_sprite_image(sprite, &rect, drawing);
    };
    let id = format!("gui-mask-{}", hash20(&element.id));
    let mask_markup = drawing.textures.use_texture(mask.data_uri.as_deref().unwrap_or_default(), &rect, "");
    let sprite_markup = drawing.textures.use_texture(
        sprite.data_uri.as_deref().unwrap_or_default(),
        &rect,
        &format!(r##" mask="url(#{id})""##),
    );
    format!(
        r#"<defs><mask id="{id}" maskUnits="userSpaceOnUse" style="mask-type:alpha" {}>{mask_markup}</mask></defs>{sprite_markup}"#,
        rect_attributes(&rect),
    )
}

fn render_element_sprite(element: &GuiSceneElement, drawing: &mut Drawing<'_>) -> String {
    let Some(sprite) = element.sprite.as_ref().filter(|s| s.supported && s.data_uri.is_some()) else {
        return String::new();
    };
    match element.sprite_render_mode {
        Some(GuiSpriteRenderMode::CorneredTile) => render_cornered_tile(element, drawing),
        Some(GuiSpriteRenderMode::Progressbar) => render_progressbar(element, drawing),
        Some(GuiSpriteRenderMode::MaskedShield) => render_masked_shield(element, drawing),
        _ => render_sprite_image(sprite, &element.unclipped_rect, drawing),
    }
}

fn render_base_element(element: &GuiSceneElement, clip_id: Option<&str>, drawing: &mut Drawing<'_>) -> String {
    if !element.visible {
        return String::new();
    }
    let rect = element.unclipped_rect;
    let clip = clip_id.map_or(String::new(), |id| format!(r##" clip-path="url(#{id})""##));
    let mut content = String::new();
    let drawable = element.sprite.as_ref().is_some_and(|s| s.supported && s.data_uri.is_some());
    if element.sprite_render_mode == Some(GuiSpriteRenderMode::Progressbar) && element.progress_colours.is_some() {
        content.push_str(&render_progressbar(element, drawing));
    } else if drawable {
        let sprite_markup = render_element_sprite(element, drawing);
        match &element.sprite_shader {
            None => content.push_str(&sprite_markup),
            Some(shader) => {
                let sprite = element.sprite.as_ref().expect("drawable");
                let id = format!("gui-shader-{}", hash20(&element.id));
                let matrix: Vec<String> = shader.colour_matrix.iter().map(|c| fixed9(*c)).collect();
                let shrinking = rect.width < sprite.width || rect.height < sprite.height;
                let sampling = if shrinking {
                    shader.texture_filtering.minification
                } else {
                    shader.texture_filtering.magnification
                };
                content.push_str(&format!(
                    r##"<defs><filter id="{id}" filterUnits="userSpaceOnUse" {} color-interpolation-filters="sRGB"><feColorMatrix type="matrix" values="{}"/></filter></defs><g filter="url(#{id})" image-rendering="{}">{sprite_markup}</g>"##,
                    rect_attributes(&rect),
                    matrix.join(" "),
                    if sampling == TextureFilter::Nearest { "optimizeSpeed" } else { "optimizeQuality" }
                ));
            }
        }
    } else if element.sprite.is_some() {
        content.push_str(&format!(r#"<rect {} {MISSING_FILL}/>{}"#, rect_attributes(&rect), cross_path(&rect)));
    }
    if let Some(ratio) = element.progress_ratio {
        if element.sprite_render_mode != Some(GuiSpriteRenderMode::Progressbar) {
            content.push_str(&format!(
                r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#5ecf8d" fill-opacity="0.65"/>"##,
                f(rect.x),
                f(rect.y),
                f(rect.width * ratio),
                f(rect.height)
            ));
        }
    }
    content.push_str(&render_text(element, drawing));
    format!(
        r#"<g id="{}" data-source="{}" data-source-id="{}"{clip}>{content}</g>"#,
        escape_xml(&element.id),
        escape_xml(&element.source_path),
        escape_xml(&element.source_id)
    )
}

fn render_overlay(element: &GuiSceneElement, variant: GuiRenderVariant, text: &mut dyn ToolTextRenderer) -> String {
    if !element.visible {
        return String::new();
    }
    let rect = element.rect;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return String::new();
    }
    match variant {
        GuiRenderVariant::ClickRegions => {
            if element.enablement == Some(GuiEnablement::Unresolved) {
                let reason = element
                    .enablement_reason
                    .as_deref()
                    .or(element.visibility_status_reason.as_deref())
                    .unwrap_or(&element.name);
                let label = text.render(
                    &format!("{} (?)", element.name),
                    &TextOptions::new(rect.x + 3.0, rect.y + 13.0, 11.0, "#ffb84d"),
                );
                return format!(
                    r##"<g><rect {} fill="#ffb84d" fill-opacity="0.12" stroke="#ffb84d" stroke-width="2" stroke-dasharray="5 3"/><title>{}</title>{label}</g>"##,
                    rect_attributes(&rect),
                    escape_xml(&format!("Potential click region: {reason}"))
                );
            }
            if !element.clickable {
                return String::new();
            }
            let label = text.render(&element.name, &TextOptions::new(rect.x + 3.0, rect.y + 13.0, 11.0, "#00d4ff"));
            format!(
                r##"<g><rect {} fill="#00d4ff" fill-opacity="0.2" stroke="#00d4ff" stroke-width="2"/>{label}</g>"##,
                rect_attributes(&rect)
            )
        }
        GuiRenderVariant::SourceMap => {
            let colour = colour_for(&element.source_path);
            format!(
                r#"<g><rect {} fill="{colour}" fill-opacity="0.28" stroke="{colour}" stroke-width="1"/><title>{}</title></g>"#,
                rect_attributes(&rect),
                escape_xml(&format!("{} :: {}", element.source_path, element.name))
            )
        }
        GuiRenderVariant::Annotated => {
            let overflow = element.text.as_ref().is_some_and(|t| t.overflow_x || t.overflow_y);
            let colour = if element.clipped {
                "#ff9f1c"
            } else if overflow {
                "#ff4d6d"
            } else {
                "#55d6be"
            };
            let label_width = 30f64.max(finite(text.measure(&element.name, 10.0) + 8.0));
            let label = text.render(&element.name, &TextOptions::new(rect.x + 3.0, rect.y + 11.0, 10.0, colour));
            format!(
                r##"<g><rect {} fill="none" stroke="{colour}" stroke-width="1" stroke-dasharray="4 2"/><rect x="{}" y="{}" width="{}" height="14" fill="#090d12" fill-opacity="0.82"/>{label}</g>"##,
                rect_attributes(&rect),
                f(rect.x),
                f(rect.y),
                js_number(label_width)
            )
        }
        _ => String::new(),
    }
}

fn render_tooltip_preview(scene: &GuiScene, drawing: &mut Drawing<'_>) -> String {
    let Some(tooltip) = &scene.tooltip_preview else { return String::new() };
    render_base_element(&tooltip.element, None, drawing) + &render_base_element(&tooltip.text_element, None, drawing)
}

/// The visible window of a variant: its viewBox and the picture size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub view_box: GuiRect,
    pub width: i64,
    pub height: i64,
}

pub fn view_for(scene: &GuiScene, variant: GuiRenderVariant) -> View {
    if variant != GuiRenderVariant::Cropped || scene.bounds.width <= 0.0 || scene.bounds.height <= 0.0 {
        return View {
            view_box: GuiRect { x: 0.0, y: 0.0, width: scene.resolution.width, height: scene.resolution.height },
            width: scene.resolution.width as i64,
            height: scene.resolution.height as i64,
        };
    }
    let padding = 16.0;
    let x = (scene.bounds.x - padding).max(0.0).floor();
    let y = (scene.bounds.y - padding).max(0.0).floor();
    let right = scene.resolution.width.min(scene.bounds.x + scene.bounds.width + padding).ceil();
    let bottom = scene.resolution.height.min(scene.bounds.y + scene.bounds.height + padding).ceil();
    View {
        view_box: GuiRect { x, y, width: (right - x).max(1.0), height: (bottom - y).max(1.0) },
        width: (right - x).ceil().max(1.0) as i64,
        height: (bottom - y).ceil().max(1.0) as i64,
    }
}

pub fn overlay_to_svg(scene: &GuiScene, variant: GuiRenderVariant, factory: &dyn ToolTextFactory) -> String {
    let mut text = factory.start();
    let overlays: String =
        scene.elements.iter().map(|element| render_overlay(element, variant, text.as_mut())).collect();
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><defs>{}</defs>{overlays}</svg>"#,
        text.definitions(),
        w = js_number(scene.resolution.width),
        h = js_number(scene.resolution.height)
    )
}

/// The preview backdrop; a transparent scenario leaves uncovered pixels fully transparent.
fn backdrop(scene: &GuiScene, view_box: &GuiRect) -> String {
    if scene.scenario.background == Some(GuiBackground::Transparent) {
        String::new()
    } else {
        format!(r##"<rect {} fill="#17202a"/>"##, rect_attributes(view_box))
    }
}

pub fn scene_to_svg(
    scene: &GuiScene,
    variant: GuiRenderVariant,
    factory: &dyn ToolTextFactory,
) -> Result<String, GuiError> {
    let view = view_for(scene, variant);
    assert_render_dimensions(
        view.width,
        view.height,
        &format!("GUI {} SVG", variant.as_str()),
        RenderDimensionLimits::default(),
    )?;
    let mut text = factory.start();
    let mut clip_definitions = String::new();
    for (index, element) in scene.elements.iter().enumerate() {
        if let Some(clip) = &element.clip_rect {
            clip_definitions
                .push_str(&format!(r#"<clipPath id="clip-{index}"><rect {}/></clipPath>"#, rect_attributes(clip)));
        }
    }
    let mut drawing = Drawing { text: text.as_mut(), textures: TextureDefinitions::default() };
    let mut body = String::new();
    for (index, element) in scene.elements.iter().enumerate() {
        let clip_id = element.clip_rect.as_ref().map(|_| format!("clip-{index}"));
        body.push_str(&render_base_element(element, clip_id.as_deref(), &mut drawing));
    }
    body.push_str(&render_tooltip_preview(scene, &mut drawing));
    let textures = drawing.textures.definitions();
    let mut overlays = String::new();
    for element in &scene.elements {
        overlays.push_str(&render_overlay(element, variant, text.as_mut()));
    }
    let fidelity = escape_xml(&canonical_json(&serde_json::to_value(&scene.fidelity).unwrap_or(Value::Null)));
    Ok(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="{} {} {} {}"><metadata data-renderer="hoi4-agent-tools" data-mode="offline">{fidelity}</metadata><defs>{clip_definitions}{textures}{}{}</defs>{}{body}{overlays}</svg>"#,
        view.width,
        view.height,
        f(view.view_box.x),
        f(view.view_box.y),
        f(view.view_box.width),
        f(view.view_box.height),
        scene_glyph_definitions(scene),
        text.definitions(),
        backdrop(scene, &view.view_box)
    ))
}

pub fn hierarchy_to_svg(scene: &GuiScene, factory: &dyn ToolTextFactory) -> Result<String, GuiError> {
    let mut rows: Vec<&GuiSceneElement> = scene.elements.iter().collect();
    rows.sort_by(|left, right| {
        left.depth
            .cmp(&right.depth)
            .then(left.z_index.cmp(&right.z_index))
            .then_with(|| compare_code_units(&left.id, &right.id))
    });
    let width = 900i64;
    let row_height = 24i64;
    let height = 64i64.max(rows.len() as i64 * row_height + 44);
    assert_render_dimensions(width, height, "GUI hierarchy SVG", RenderDimensionLimits::default())?;
    let mut text = factory.start();
    let mut content = String::new();
    for (index, element) in rows.iter().enumerate() {
        let x = 16 + element.depth * 24;
        let y = 38 + index as i64 * row_height;
        let colour = if element.visible { "#55d6be" } else { "#73808c" };
        let parent_line = if element.depth == 0 {
            String::new()
        } else {
            format!(r##"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke="#536171"/>"##, x - 16, y - 8, x - 4, y - 8)
        };
        let name = format!("{} ", element.name);
        let name_text = text.render(&name, &TextOptions::new((x + 10) as f64, (y - 4) as f64, 12.0, "#edf3f8"));
        let detail_x = (x + 10) as f64 + text.measure(&name, 12.0);
        let detail_text = text.render(
            &format!("{} \u{b7} z{}", element.element_type, element.z_index),
            &TextOptions::new(detail_x, (y - 4) as f64, 12.0, "#8291a2"),
        );
        content.push_str(&format!(
            r#"{parent_line}<circle cx="{x}" cy="{}" r="4" fill="{colour}"/>{name_text}{detail_text}"#,
            y - 8
        ));
    }
    let heading = text.render(
        &format!("{} \u{b7} HIERARCHY", scene.window_name),
        &TextOptions::new(16.0, 20.0, 12.0, "#f1c75b"),
    );
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}"><defs>{}</defs><rect width="100%" height="100%" fill="#111820"/>{heading}{content}</svg>"##,
        text.definitions()
    ))
}

fn sprite_summary(sprite: &GuiTextureFrame) -> Value {
    let mut summary = json!({
        "spriteName": sprite.sprite_name,
        "texturePath": sprite.texture_path,
        "frame": sprite.frame,
        "frameCount": sprite.frame_count,
        "width": sprite.width,
        "height": sprite.height,
        "format": sprite.format,
        "supported": sprite.supported,
    });
    if let (Some(reason), Some(object)) = (&sprite.reason, summary.as_object_mut()) {
        object.insert("reason".to_string(), json!(reason));
    }
    summary
}

/// `sceneLayoutEvidence`: the scene with its pixels and glyph geometry replaced by summaries.
pub fn scene_layout_evidence(scene: &GuiScene) -> Value {
    let mut value = serde_json::to_value(scene).unwrap_or(Value::Null);
    let Some(root) = value.as_object_mut() else { return value };
    if let Some(tooltip) = &scene.tooltip_preview {
        let mut element = Map::new();
        element.insert("id".into(), json!(tooltip.element.id));
        element.insert("rect".into(), json!(tooltip.element.rect));
        if let Some(sprite) = &tooltip.element.sprite {
            element.insert("sprite".into(), json!(sprite.sprite_name));
        }
        let mut text_element = Map::new();
        text_element.insert("id".into(), json!(tooltip.text_element.id));
        text_element.insert("rect".into(), json!(tooltip.text_element.rect));
        if let Some(text) = &tooltip.text_element.text {
            text_element.insert("text".into(), json!(text.text));
            text_element.insert("lines".into(), json!(text.lines));
            if let Some(name) = &text.font_name {
                text_element.insert("fontName".into(), json!(name));
            }
        }
        root.insert(
            "tooltipPreview".into(),
            json!({
                "targetId": tooltip.target_id,
                "localisationKey": tooltip.localisation_key,
                "placement": tooltip.placement,
                "element": Value::Object(element),
                "textElement": Value::Object(text_element),
            }),
        );
    }
    let elements: Vec<Value> = scene
        .elements
        .iter()
        .map(|element| {
            let mut object = serde_json::to_value(element).unwrap_or(Value::Null);
            if let Some(map) = object.as_object_mut() {
                if let Some(sprite) = &element.sprite {
                    map.insert("sprite".into(), sprite_summary(sprite));
                }
                if let Some(sprite) = &element.secondary_sprite {
                    map.insert("secondarySprite".into(), sprite_summary(sprite));
                }
                if let (Some(text), Some(text_map)) =
                    (&element.text, map.get_mut("text").and_then(Value::as_object_mut))
                {
                    let lines: Vec<Value> = text
                        .glyph_lines
                        .iter()
                        .map(|line| {
                            json!({
                                "source": line.source,
                                "sourceHash": line.source_hash,
                                "width": line.width,
                                "baseline": line.baseline,
                                "baselineModelled": line.baseline_modelled,
                                "glyphCount": line.glyphs.len(),
                                "missingGlyphs": line.missing_glyphs,
                            })
                        })
                        .collect();
                    text_map.insert("glyphLines".into(), Value::Array(lines));
                }
            }
            object
        })
        .collect();
    root.insert("elements".into(), Value::Array(elements));
    value
}

/// One labelled picture of a gallery.
pub struct GalleryItem {
    pub label: String,
    pub png: Vec<u8>,
    pub width: f64,
    pub height: f64,
}

pub fn gallery_dimensions(items: &[GalleryItem]) -> (i64, i64) {
    let cell_width = 420i64;
    let cell_height = 280i64;
    let columns = 3.min(1.max(items.len() as i64));
    let rows = 1.max((items.len() as i64 + columns - 1) / columns);
    (columns * cell_width, 46 + rows * cell_height)
}

pub fn render_gallery_svg(
    title: &str,
    items: &[GalleryItem],
    factory: &dyn ToolTextFactory,
) -> Result<String, GuiError> {
    let cell_width = 420i64;
    let cell_height = 280i64;
    let (width, height) = gallery_dimensions(items);
    assert_render_dimensions(width, height, "GUI gallery SVG", RenderDimensionLimits::default())?;
    let mut text = factory.start();
    let columns = 3.min(1.max(items.len() as i64));
    let mut content = String::new();
    for (index, item) in items.iter().enumerate() {
        let column = index as i64 % columns;
        let row = index as i64 / columns;
        let x = column * cell_width + 10;
        let y = 46 + row * cell_height;
        let available_width = (cell_width - 20) as f64;
        let available_height = (cell_height - 34) as f64;
        let scale = (available_width / item.width).min(available_height / item.height);
        let label = text.render(&item.label, &TextOptions::new(x as f64, (y + 14) as f64, 12.0, "#f1c75b"));
        content.push_str(&format!(
            r#"<g>{label}<image x="{x}" y="{}" width="{}" height="{}" href="data:image/png;base64,{}"/></g>"#,
            y + 22,
            f(item.width * scale),
            f(item.height * scale),
            base64::engine::general_purpose::STANDARD.encode(&item.png)
        ));
    }
    let heading = text.render(title, &TextOptions::new(12.0, 24.0, 15.0, "#f5f2e8"));
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}"><defs>{}</defs><rect width="100%" height="100%" fill="#101720"/>{heading}{content}</svg>"##,
        text.definitions()
    ))
}
