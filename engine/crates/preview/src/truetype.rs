//! TrueType fonts: the `truetypefont` entries of `interface/*.gfx` (game 1.20.3 and later) and the
//! `fontfiles` sets of `gfx/fonts/*.font` they name. A font is rasterised once per definition into
//! a glyph atlas shaped like a BMFont page, so text is measured, wrapped and drawn by the same code
//! as the older bitmap fonts.
//!
//! The atlas bakes in what the definition asks for and the bitmap fonts carried in their pages: a
//! slight embolden, an outline and a drop shadow in `border_color`, and the vertical `gradient`.
//! The effect sizes are approximations calibrated against game captures; hinting and supersampling
//! are not modelled.

use std::collections::HashMap;

use ab_glyph::{Font as _, FontVec, GlyphId, PxScale, ScaleFont as _, point};
use hoi4_syntax::{Block, Document, Item, Value};
use hoi4_texture::Image;

use crate::font::{FontFile, Glyph};

/// What a `truetypefont` entry asks for, beyond the shared font fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrueTypeDef {
    /// The `fontfiles` set it draws with, by name.
    pub fontfiles: String,
    /// Pixels per em.
    pub size: f32,
    pub line_height: Option<i32>,
    pub baseline: Option<i32>,
    pub embolden: f32,
    /// `border_color`: the outline and shadow colour, RGBA.
    pub border_colour: Option<[u8; 4]>,
    /// `outline = { spread = .. }`.
    pub outline_spread: Option<f32>,
    /// `shadow = { offset = { x y } }`.
    pub shadow_offset: Option<(f32, f32)>,
    /// `gradient = { top start bottom }`: brightness at the top, where it starts to fall, and at the bottom.
    pub gradient: Option<(f32, f32, f32)>,
}

fn number(doc: &Document, block: &Block, key: &str) -> Option<f32> {
    let token = block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case(key)).filter_map(|e| e.value.as_scalar()).last()?;
    doc.text(token).trim().parse().ok()
}

fn child<'b>(doc: &Document, block: &'b Block, key: &str) -> Option<&'b Block> {
    block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case(key)).filter_map(|e| e.value.as_block()).last()
}

fn numbers(doc: &Document, block: &Block) -> Vec<f32> {
    block
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Value(Value::Scalar(token)) => doc.text(*token).trim().parse().ok(),
            _ => None,
        })
        .collect()
}

/// Reads the TrueType fields of one `truetypefont` block (the base language; `language_override`
/// blocks are ignored).
pub fn parse_def(doc: &Document, block: &Block, fontfiles: String, border_colour: Option<[u8; 4]>) -> TrueTypeDef {
    // Effects sit directly in the block or inside `effects = { .. }`.
    let effects = child(doc, block, "effects");
    let effect = |key: &str| child(doc, block, key).or_else(|| effects.and_then(|e| child(doc, e, key)));
    TrueTypeDef {
        fontfiles,
        size: number(doc, block, "size").filter(|s| *s > 0.0).unwrap_or(14.0).min(256.0),
        line_height: number(doc, block, "line_height").map(|v| v.round() as i32).filter(|v| *v > 0),
        baseline: number(doc, block, "baseline").map(|v| v.round() as i32).filter(|v| *v > 0),
        embolden: number(doc, block, "embolden").unwrap_or(0.0).clamp(0.0, 1.0),
        border_colour,
        outline_spread: effect("outline").and_then(|o| number(doc, o, "spread")),
        shadow_offset: effect("shadow").and_then(|s| child(doc, s, "offset")).and_then(|o| match numbers(doc, o)[..] {
            [x, y, ..] => Some((x, y)),
            _ => None,
        }),
        gradient: effect("gradient").and_then(|g| Some((number(doc, g, "top")?, number(doc, g, "start")?, number(doc, g, "bottom")?))),
    }
}

/// The `fontfiles` sets of one `.font` file: name (lower case) to the files of its English group,
/// or of its first group when none lists `l_english`.
pub fn parse_fontfiles(bytes: Vec<u8>) -> Vec<(String, Vec<String>)> {
    let doc = Document::parse(bytes);
    let mut out = Vec::new();
    for entry in doc.root.entries() {
        if !doc.key(entry).eq_ignore_ascii_case("fontfiles") {
            continue;
        }
        let Some(block) = entry.value.as_block() else { continue };
        let Some(name) = block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case("name")).filter_map(|e| e.value.as_scalar()).last() else {
            continue;
        };
        let mut chosen: Option<Vec<String>> = None;
        for group in block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case("group")).filter_map(|e| e.value.as_block()) {
            let files: Vec<String> = child(&doc, group, "files")
                .map(|f| {
                    f.items
                        .iter()
                        .filter_map(|item| match item {
                            Item::Value(Value::Scalar(t)) => Some(doc.text(*t).trim().to_string()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let english = child(&doc, group, "languages").is_some_and(|l| {
                l.items.iter().any(|item| matches!(item, Item::Value(Value::Scalar(t)) if doc.text(*t).trim().eq_ignore_ascii_case("l_english")))
            });
            if english {
                chosen = Some(files);
                break;
            }
            chosen.get_or_insert(files);
        }
        if let Some(files) = chosen {
            out.push((doc.text(name).trim().to_ascii_lowercase(), files));
        }
    }
    out
}

/// The characters an atlas holds: Latin, Greek, Cyrillic and common punctuation and symbols.
fn atlas_chars() -> impl Iterator<Item = char> {
    [(0x20u32, 0x24F), (0x370, 0x3FF), (0x400, 0x4FF), (0x2010, 0x205E), (0x20A0, 0x20BF), (0x2100, 0x2122)]
        .into_iter()
        .flat_map(|(a, b)| a..=b)
        .filter_map(char::from_u32)
}

const ATLAS_WIDTH: u32 = 1024;

/// Rasterises one font file (`.ttf`, `.otf`, or the first face of a `.ttc`) for `def` into a
/// BMFont-shaped file and its single page. `None` when the bytes are not a font.
pub fn rasterise(bytes: Vec<u8>, def: &TrueTypeDef) -> Option<(FontFile, Image)> {
    let font = FontVec::try_from_vec_and_index(bytes, 0).ok()?;
    let units = font.units_per_em()?;
    // `size` is pixels per em; ab_glyph scales by the font's height (ascent - descent).
    let scale = PxScale::from(def.size * font.height_unscaled() / units);
    let scaled = font.as_scaled(scale);
    let ascent = scaled.ascent();
    let line_height = def.line_height.unwrap_or_else(|| (scaled.height() + scaled.line_gap()).ceil() as i32).max(1);
    let base = def.baseline.unwrap_or_else(|| ascent.round() as i32);

    let outline = def.border_colour.and(def.outline_spread).map_or(0.0, outline_radius);
    let shadow = def.border_colour.and(def.shadow_offset).unwrap_or((0.0, 0.0));
    let embolden = def.embolden * def.size / 12.0;
    let pad = (outline + embolden + shadow.0.abs().max(shadow.1.abs())).ceil() as i32 + 1;

    let mut file = FontFile { line_height, base, ..FontFile::default() };
    let mut cells: Vec<(u32, Glyph, Vec<[u8; 4]>)> = Vec::new();
    let ids: Vec<(char, GlyphId)> = atlas_chars().map(|c| (c, font.glyph_id(c))).filter(|(c, id)| id.0 != 0 || *c == ' ').collect();
    for &(c, id) in &ids {
        let advance = scaled.h_advance(id).round() as i32;
        let glyph = id.with_scale_and_position(scale, point(0.0, ascent));
        let Some(outlined) = font.outline_glyph(glyph) else {
            // A space or another glyph without ink: advance only.
            file.glyphs.insert(c as u32, Glyph { x: 0, y: 0, width: 0, height: 0, x_offset: 0, y_offset: 0, advance, page: 0 });
            continue;
        };
        let bounds = outlined.px_bounds();
        let (gw, gh) = (bounds.width().ceil() as i32, bounds.height().ceil() as i32);
        let (w, h) = (gw + 2 * pad, gh + 2 * pad);
        let mut coverage = vec![0f32; (w * h) as usize];
        outlined.draw(|x, y, v| {
            let (px, py) = (x as i32 + pad, y as i32 + pad);
            if px < w && py < h {
                coverage[(py * w + px) as usize] = v;
            }
        });
        // Glyph tops are measured from the line's top; ab_glyph places the baseline at `ascent`.
        let top = (bounds.min.y.floor() as i32) - pad - (ascent.round() as i32 - base);
        let fill = if embolden > 0.0 { dilate(&coverage, w, h, embolden) } else { coverage };
        let pixels = compose(&fill, w, h, def, outline, shadow, top as f32, line_height as f32);
        let left = bounds.min.x.floor() as i32 - pad;
        cells.push((c as u32, Glyph { x: 0, y: 0, width: w, height: h, x_offset: left, y_offset: top, advance, page: 0 }, pixels));
    }

    // Shelf packing into one page.
    let mut x = 0i32;
    let mut y = 0i32;
    let mut row = 0i32;
    for (_, glyph, _) in cells.iter_mut() {
        if x + glyph.width > ATLAS_WIDTH as i32 {
            x = 0;
            y += row + 1;
            row = 0;
        }
        glyph.x = x;
        glyph.y = y;
        x += glyph.width + 1;
        row = row.max(glyph.height);
    }
    let height = (y + row + 1).max(1) as u32;
    let mut page = Image::new(ATLAS_WIDTH, height);
    for (code, glyph, pixels) in cells {
        for gy in 0..glyph.height {
            for gx in 0..glyph.width {
                let index = ((glyph.y + gy) as usize * ATLAS_WIDTH as usize + (glyph.x + gx) as usize) * 4;
                page.rgba[index..index + 4].copy_from_slice(&pixels[(gy * glyph.width + gx) as usize]);
            }
        }
        file.glyphs.insert(code, glyph);
    }
    for &(a, ia) in &ids {
        for &(b, ib) in &ids {
            let kern = scaled.kern(ia, ib).round() as i32;
            if kern != 0 {
                file.kerning.insert((a as u32, b as u32), kern);
            }
        }
    }
    file.pages = vec![String::new()];
    Some((file, page))
}

/// The outline width in pixels for a `spread` value. The game's unit is not documented; a spread
/// of about 4 matches the one-pixel dark rim of the 1.20.1 bitmap fonts.
fn outline_radius(spread: f32) -> f32 {
    (spread / 4.0).clamp(0.0, 3.0)
}

/// Grows coverage by `radius` pixels: each pixel takes the strongest coverage within the radius.
fn dilate(src: &[f32], w: i32, h: i32, radius: f32) -> Vec<f32> {
    let reach = radius.ceil() as i32;
    let mut out = src.to_vec();
    for y in 0..h {
        for x in 0..w {
            let mut best = src[(y * w + x) as usize];
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let (sx, sy) = (x + dx, y + dy);
                    if sx < 0 || sy < 0 || sx >= w || sy >= h {
                        continue;
                    }
                    let distance = ((dx * dx + dy * dy) as f32).sqrt();
                    let weight = (radius + 0.5 - distance).clamp(0.0, 1.0);
                    best = best.max(src[(sy * w + sx) as usize] * weight);
                }
            }
            out[(y * w + x) as usize] = best;
        }
    }
    out
}

/// Bilinear sample of a coverage grid at a fractional position, 0 outside.
fn sample(src: &[f32], w: i32, h: i32, x: f32, y: f32) -> f32 {
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |px: i32, py: i32| if px < 0 || py < 0 || px >= w || py >= h { 0.0 } else { src[(py * w + px) as usize] };
    let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1, y0) * fx;
    let bottom = at(x0, y0 + 1) * (1.0 - fx) + at(x0 + 1, y0 + 1) * fx;
    top * (1.0 - fy) + bottom * fy
}

/// The glyph's pixels: shadow under outline under the (gradient-shaded) fill. Colour channels are
/// tinted by the text colour when drawn, so the fill is a grey level and the rim keeps its colour.
#[allow(clippy::too_many_arguments)]
fn compose(fill: &[f32], w: i32, h: i32, def: &TrueTypeDef, outline: f32, shadow: (f32, f32), cell_top: f32, line_height: f32) -> Vec<[u8; 4]> {
    let rim = if outline > 0.0 { Some(dilate(fill, w, h, outline)) } else { None };
    let border = def.border_colour.unwrap_or([0, 0, 0, 255]);
    let has_shadow = def.border_colour.is_some() && (shadow.0 != 0.0 || shadow.1 != 0.0);
    let mut out = vec![[0u8; 4]; (w * h) as usize];
    for y in 0..h {
        // Brightness by the pixel's height in the line: `top` down to `start`, then falling to `bottom`.
        let shade = def.gradient.map_or(1.0, |(top, start, bottom)| {
            let t = ((cell_top + y as f32 + 0.5) / line_height).clamp(0.0, 1.0);
            if t <= start { top } else { top + (bottom - top) * ((t - start) / (1.0 - start).max(1e-3)) }
        });
        for x in 0..w {
            let i = (y * w + x) as usize;
            let mut colour = [0f32; 4];
            let mut over = |rgb: [f32; 3], alpha: f32| {
                let a = alpha.clamp(0.0, 1.0);
                for c in 0..3 {
                    colour[c] = rgb[c] * a + colour[c] * (1.0 - a);
                }
                colour[3] = a + colour[3] * (1.0 - a);
            };
            let border_rgb = [f32::from(border[0]) / 255.0, f32::from(border[1]) / 255.0, f32::from(border[2]) / 255.0];
            let border_alpha = f32::from(border[3]) / 255.0;
            if has_shadow {
                let source = rim.as_deref().unwrap_or(fill);
                over(border_rgb, sample(source, w, h, x as f32 - shadow.0, y as f32 - shadow.1) * border_alpha);
            }
            if let Some(rim) = &rim {
                over(border_rgb, rim[i] * border_alpha);
            }
            let s = shade.clamp(0.0, 1.0);
            over([s, s, s], fill[i]);
            // Stored un-premultiplied: the colour of the covered part.
            let a = colour[3];
            out[i] = if a <= 0.0 {
                [0, 0, 0, 0]
            } else {
                [(colour[0] / a * 255.0).round() as u8, (colour[1] / a * 255.0).round() as u8, (colour[2] / a * 255.0).round() as u8, (a * 255.0).round() as u8]
            };
        }
    }
    out
}

/// Fontfiles sets by name, later files overriding earlier ones.
pub type FontFileSets = HashMap<String, Vec<String>>;

/// A tiny TrueType font for tests: 1000 units per em, ascent 800, descent -200, every printable
/// ASCII character a 400 by 700 unit square advancing 600 units, and space empty. Built here so no
/// font file has to be shipped with the tests.
#[doc(hidden)]
pub fn synthetic_ttf() -> Vec<u8> {
    fn u16b(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_be_bytes());
    }
    fn u32b(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_be_bytes());
    }
    let first = 0x20u32;
    let last = 0x7Eu32;
    // Glyph 0 is .notdef, glyph 1 is space, then one square per character from '!'.
    let glyphs = (last - first + 2) as u16;
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for glyph in 0..glyphs {
        u32b(&mut loca, glyf.len() as u32);
        if glyph < 2 {
            continue;
        }
        for value in [1i16, 100, 0, 500, 700] {
            glyf.extend_from_slice(&value.to_be_bytes());
        }
        u16b(&mut glyf, 3); // end point of the one contour
        u16b(&mut glyf, 0); // no instructions
        glyf.extend_from_slice(&[1, 1, 1, 1]); // four points on the curve, word coordinates
        for dx in [100i16, 400, 0, -400] {
            glyf.extend_from_slice(&dx.to_be_bytes());
        }
        for dy in [0i16, 0, 700, 0] {
            glyf.extend_from_slice(&dy.to_be_bytes());
        }
    }
    u32b(&mut loca, glyf.len() as u32);
    let mut head = Vec::new();
    u32b(&mut head, 0x0001_0000);
    u32b(&mut head, 0x0001_0000);
    u32b(&mut head, 0);
    u32b(&mut head, 0x5F0F_3CF5);
    u16b(&mut head, 0);
    u16b(&mut head, 1000);
    head.extend_from_slice(&[0; 16]);
    for value in [0i16, -200, 600, 800] {
        head.extend_from_slice(&value.to_be_bytes());
    }
    u16b(&mut head, 0);
    u16b(&mut head, 8);
    u16b(&mut head, 2);
    u16b(&mut head, 1); // long loca offsets
    u16b(&mut head, 0);
    let mut hhea = Vec::new();
    u32b(&mut hhea, 0x0001_0000);
    for value in [800i16, -200, 0] {
        hhea.extend_from_slice(&value.to_be_bytes());
    }
    u16b(&mut hhea, 600);
    for value in [0i16, 100, 500, 1, 0, 0, 0, 0, 0, 0, 0] {
        hhea.extend_from_slice(&value.to_be_bytes());
    }
    u16b(&mut hhea, glyphs);
    let mut maxp = Vec::new();
    u32b(&mut maxp, 0x0001_0000);
    u16b(&mut maxp, glyphs);
    maxp.extend_from_slice(&[0; 26]);
    let mut hmtx = Vec::new();
    for _ in 0..glyphs {
        u16b(&mut hmtx, 600);
        u16b(&mut hmtx, 100);
    }
    let mut cmap = Vec::new();
    u16b(&mut cmap, 0);
    u16b(&mut cmap, 1);
    u16b(&mut cmap, 3);
    u16b(&mut cmap, 10);
    u32b(&mut cmap, 12);
    u16b(&mut cmap, 12);
    u16b(&mut cmap, 0);
    u32b(&mut cmap, 28);
    u32b(&mut cmap, 0);
    u32b(&mut cmap, 1);
    u32b(&mut cmap, first);
    u32b(&mut cmap, last);
    u32b(&mut cmap, 1);
    let tables: [(&[u8; 4], Vec<u8>); 7] =
        [(b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp)];
    let mut out = Vec::new();
    u32b(&mut out, 0x0001_0000);
    u16b(&mut out, tables.len() as u16);
    u16b(&mut out, 64);
    u16b(&mut out, 2);
    u16b(&mut out, 48);
    let mut offset = 12 + 16 * tables.len() as u32;
    let mut body = Vec::new();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        u32b(&mut out, 0);
        u32b(&mut out, offset);
        u32b(&mut out, data.len() as u32);
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * tables.len() as u32 + body.len() as u32;
    }
    out.extend_from_slice(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_truetypefont_entry_and_its_effects() {
        let text = b"x = { truetypefont = { name = \"hoi_16mbs\" fontfiles = \"ubuntu_bold\" size = 12 embolden = 0.15 line_height = 16 baseline = 12 border_color = 0xc7000000 outline = { blur = 0.72 spread = 3.75 } shadow = { offset = { 0.5 1.3 } blur = 0.72 } gradient = { top = 1.0 start = 0.35 bottom = 0.73 } language_override = { languages = { \"l_korean\" } size = 13 } } }";
        let doc = Document::parse(text.to_vec());
        let outer = doc.root.entries().next().and_then(|e| e.value.as_block()).expect("outer");
        let block = outer.entries().next().and_then(|e| e.value.as_block()).expect("font");
        let def = parse_def(&doc, block, "ubuntu_bold".into(), Some([0, 0, 0, 0xc7]));
        assert_eq!(def.size, 12.0);
        assert_eq!(def.line_height, Some(16));
        assert_eq!(def.baseline, Some(12));
        assert_eq!(def.outline_spread, Some(3.75));
        assert_eq!(def.shadow_offset, Some((0.5, 1.3)));
        assert_eq!(def.gradient, Some((1.0, 0.35, 0.73)));
        assert!((def.embolden - 0.15).abs() < 1e-6);
    }

    #[test]
    fn picks_the_english_group_of_a_fontfiles_set() {
        let text = b"fontfiles = { name = \"Ubuntu_Bold\" group = { languages = { \"l_japanese\" } files = { \"gfx/fonts/jp.otf\" } } group = { languages = { \"l_english\" \"l_german\" } files = { \"gfx/fonts/ubuntu/Ubuntu-Bold.ttf\" } } }\nfontfiles = { name = \"only\" group = { languages = { \"l_korean\" } files = { \"a.ttf\" \"b.ttf\" } } }";
        let sets = parse_fontfiles(text.to_vec());
        assert_eq!(sets[0], ("ubuntu_bold".to_string(), vec!["gfx/fonts/ubuntu/Ubuntu-Bold.ttf".to_string()]));
        assert_eq!(sets[1].1, ["a.ttf", "b.ttf"]);
    }

    #[test]
    fn rasterises_a_font_with_its_outline_and_metrics() {
        let def = TrueTypeDef {
            size: 20.0,
            line_height: Some(24),
            baseline: Some(18),
            border_colour: Some([0, 0, 0, 255]),
            outline_spread: Some(4.0),
            ..TrueTypeDef::default()
        };
        let (file, page) = rasterise(synthetic_ttf(), &def).expect("a font");
        assert_eq!((file.line_height, file.base), (24, 18));
        // 600 units at 20 pixels per em advance 12 pixels.
        let a = file.glyphs[&('A' as u32)];
        assert_eq!(a.advance, 12);
        assert_eq!(file.glyphs[&32].width, 0);
        // The square's ink is 8 by 14 pixels, grown by the one-pixel outline and the padding.
        assert!(a.width >= 10 && a.height >= 16, "{a:?}");
        // The glyph's bottom sits on the baseline: top + height - padding = 18.
        let pixel = |x: i32, y: i32| {
            let i = ((a.y + y) as usize * page.width as usize + (a.x + x) as usize) * 4;
            [page.rgba[i], page.rgba[i + 1], page.rgba[i + 2], page.rgba[i + 3]]
        };
        // The middle is white fill, the edge of the outlined square is the black rim.
        let (cx, cy) = (a.width / 2, a.height / 2);
        assert_eq!(pixel(cx, cy), [255, 255, 255, 255]);
        let rim = (0..a.width).map(|x| pixel(x, cy)).find(|p| p[3] > 128).expect("a rim");
        assert!(rim[0] < 64, "{rim:?}");
    }

    #[test]
    fn rejects_bytes_that_are_not_a_font() {
        assert!(rasterise(b"not a font".to_vec(), &TrueTypeDef { size: 12.0, ..TrueTypeDef::default() }).is_none());
    }

    #[test]
    fn dilation_grows_a_dot() {
        let mut grid = vec![0.0; 25];
        grid[12] = 1.0;
        let grown = dilate(&grid, 5, 5, 1.0);
        assert_eq!(grown[11], 1.0);
        assert_eq!(grown[7], 1.0);
        assert_eq!(grown[0], 0.0);
    }
}
