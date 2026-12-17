//! Interface fonts and text drawn the way the interface draws it, including `§X` colour codes.
//!
//! Two kinds of font exist (see [`crate::font_def`]): BMFont text files (`.fnt`) with glyph pages,
//! which `bitmapfont` entries name up to game 1.20.2, and TrueType or OpenType files, which
//! `truetypefont` entries name from game 1.20.3. TrueType glyphs are rasterized with `ab_glyph` at
//! the entry's size (pixels per em), placed on its declared baseline and line height, and drawn
//! with its outline, shadow, gradient and embolden effects. The game hints glyphs with FreeType;
//! this rasterizer does not hint, so stems can be a little softer than in game.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ab_glyph::{Font as _, FontArc, GlyphId, PxScale, ScaleFont as _, point};
use hoi4_texture::Image;

use crate::canvas::{Canvas, Rect};
use crate::font_def::{Gradient, Outline, Shadow};

#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub x_offset: i32,
    pub y_offset: i32,
    pub advance: i32,
    pub page: usize,
}

/// One `.fnt` file: its glyphs, kerning pairs and page names (texture files beside it).
#[derive(Clone, Debug, Default)]
pub struct FontFile {
    pub line_height: i32,
    pub base: i32,
    pub glyphs: HashMap<u32, Glyph>,
    pub kerning: HashMap<(u32, u32), i32>,
    pub pages: Vec<String>,
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    // Fields are `name=value` or `name="quoted value"`, separated by spaces.
    let mut rest = line;
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().last();
        let after = &rest[at + name.len()..];
        if (before.is_none() || before == Some(' ') || before == Some('\t')) && after.starts_with('=') {
            let value = &after[1..];
            if let Some(quoted) = value.strip_prefix('"') {
                return quoted.split('"').next();
            }
            return value.split_whitespace().next();
        }
        rest = &rest[at + name.len()..];
    }
    None
}

fn number(line: &str, name: &str) -> i32 {
    field(line, name).and_then(|v| v.parse().ok()).unwrap_or(0)
}

impl FontFile {
    /// Parses the BMFont text format. Unknown lines are ignored.
    pub fn parse(text: &str) -> FontFile {
        let mut font = FontFile::default();
        for line in text.lines() {
            let line = line.trim();
            let kind = line.split_whitespace().next().unwrap_or("");
            match kind {
                "common" => {
                    font.line_height = number(line, "lineHeight");
                    font.base = number(line, "base");
                }
                "page" => {
                    let id = number(line, "id").max(0) as usize;
                    if font.pages.len() <= id {
                        font.pages.resize(id + 1, String::new());
                    }
                    font.pages[id] = field(line, "file").unwrap_or("").to_string();
                }
                "char" => {
                    let id = number(line, "id");
                    if id < 0 {
                        continue;
                    }
                    font.glyphs.insert(
                        id as u32,
                        Glyph {
                            x: number(line, "x"),
                            y: number(line, "y"),
                            width: number(line, "width"),
                            height: number(line, "height"),
                            x_offset: number(line, "xoffset"),
                            y_offset: number(line, "yoffset"),
                            advance: number(line, "xadvance"),
                            page: number(line, "page").max(0) as usize,
                        },
                    );
                }
                "kerning" => {
                    let (first, second) = (number(line, "first"), number(line, "second"));
                    if first >= 0 && second >= 0 {
                        font.kerning.insert((first as u32, second as u32), number(line, "amount"));
                    }
                }
                _ => {}
            }
        }
        font
    }
}

/// How a `truetypefont` entry draws: its metrics and effects.
#[derive(Clone, Debug, PartialEq)]
pub struct TrueTypeStyle {
    /// Pixels per em.
    pub size: f32,
    /// Declared line height and baseline (from the line's top), in pixels; `None` takes the
    /// first face's own.
    pub line_height: Option<f32>,
    pub baseline: Option<f32>,
    pub antialias: bool,
    pub embolden: Option<f32>,
    pub outline: Option<Outline>,
    pub shadow: Option<Shadow>,
    pub gradient: Option<Gradient>,
    /// Alpha multiplier of the whole glyph.
    pub opacity: f32,
    /// `linear_advances = no`: every advance is rounded to whole pixels.
    pub linear_advances: bool,
}

impl Default for TrueTypeStyle {
    fn default() -> Self {
        TrueTypeStyle {
            size: 16.0,
            line_height: None,
            baseline: None,
            antialias: true,
            embolden: None,
            outline: None,
            shadow: None,
            gradient: None,
            opacity: 1.0,
            linear_advances: true,
        }
    }
}

/// The glyph sources of a font.
pub enum Faces {
    /// `.fnt` files searched in order, each with its decoded pages.
    Bitmap(Vec<(FontFile, Vec<Option<Arc<Image>>>)>),
    /// Font files searched in order (the `fontfiles` group of the language), and the style.
    TrueType { faces: Vec<FontArc>, style: TrueTypeStyle },
}

/// A TrueType glyph rasterized with its effects, relative to the pen on the baseline.
struct Raster {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    face: Vec<u8>,
    outline: Vec<u8>,
    shadow: Vec<u8>,
}

/// A font as an entry defines it: glyph sources, colours and colour codes.
pub struct Font {
    pub faces: Faces,
    pub colour: [u8; 4],
    /// `border_color`: the colour of the outline and shadow effects.
    pub border_colour: Option<[u8; 4]>,
    pub text_colours: HashMap<char, [u8; 3]>,
    rasters: Mutex<RasterCache>,
}

/// Rasterized glyphs by face index and glyph id; `None` for a glyph with no outline.
type RasterCache = HashMap<(usize, u16), Option<Arc<Raster>>>;

/// Colour codes every font knows: the `bitmapfonts`-level `textcolors` of the game's
/// `interface/core.gfx`, used when a workspace defines none.
pub fn default_text_colours() -> HashMap<char, [u8; 3]> {
    [
        ('C', [35, 206, 255]),
        ('L', [195, 176, 145]),
        ('W', [255, 255, 255]),
        ('B', [0, 0, 255]),
        ('G', [0, 159, 3]),
        ('R', [255, 50, 50]),
        ('b', [0, 0, 0]),
        ('g', [176, 176, 176]),
        ('Y', [255, 189, 0]),
        ('H', [255, 189, 0]),
        ('T', [255, 255, 255]),
        ('O', [255, 112, 25]),
    ]
    .into_iter()
    .collect()
}

/// A run of text in one colour.
struct Run {
    colour: [u8; 4],
    chars: Vec<char>,
}

/// One placed character: where its glyph comes from and where the pen stands.
enum Placed<'a> {
    Bitmap { glyph: &'a Glyph, page: Option<&'a Arc<Image>>, x: i32 },
    TrueType { face: usize, id: GlyphId, x: i32 },
    Missing,
}

impl Font {
    pub fn bitmap(files: Vec<(FontFile, Vec<Option<Arc<Image>>>)>, colour: [u8; 4], text_colours: HashMap<char, [u8; 3]>) -> Font {
        Font { faces: Faces::Bitmap(files), colour, border_colour: None, text_colours, rasters: Mutex::new(HashMap::new()) }
    }

    pub fn truetype(faces: Vec<FontArc>, style: TrueTypeStyle, colour: [u8; 4], border_colour: Option<[u8; 4]>, text_colours: HashMap<char, [u8; 3]>) -> Font {
        Font { faces: Faces::TrueType { faces, style }, colour, border_colour, text_colours, rasters: Mutex::new(HashMap::new()) }
    }

    fn scale_of(face: &FontArc, size: f32) -> PxScale {
        // `PxScale` is the height from descent to ascent; the entry's size is pixels per em.
        let em = face.units_per_em().unwrap_or(1000.0);
        PxScale::from(size * face.height_unscaled() / em)
    }

    fn truetype_glyph(faces: &[FontArc], c: char) -> Option<(usize, GlyphId)> {
        faces.iter().enumerate().find_map(|(index, face)| {
            let id = face.glyph_id(c);
            (id.0 != 0).then_some((index, id))
        })
    }

    /// True when some file of the font has a glyph for `c`.
    pub fn has_glyph(&self, c: char) -> bool {
        match &self.faces {
            Faces::Bitmap(files) => files.iter().any(|(file, _)| file.glyphs.contains_key(&(c as u32))),
            Faces::TrueType { faces, .. } => Font::truetype_glyph(faces, c).is_some(),
        }
    }

    fn bitmap_glyph(files: &[(FontFile, Vec<Option<Arc<Image>>>)], c: char) -> Option<(&Glyph, Option<&Arc<Image>>)> {
        for (file, pages) in files {
            if let Some(glyph) = file.glyphs.get(&(c as u32)) {
                return Some((glyph, pages.get(glyph.page).and_then(Option::as_ref)));
            }
        }
        None
    }

    pub fn line_height(&self) -> i32 {
        match &self.faces {
            Faces::Bitmap(files) => files.first().map_or(16, |(f, _)| f.line_height.max(1)),
            Faces::TrueType { faces, style } => match (style.line_height, faces.first()) {
                (Some(height), _) => height.round().max(1.0) as i32,
                (None, Some(face)) => {
                    let scaled = face.as_scaled(Font::scale_of(face, style.size));
                    (scaled.height() + scaled.line_gap()).round().max(1.0) as i32
                }
                (None, None) => style.size.round().max(1.0) as i32,
            },
        }
    }

    /// Distance from a line's top to its baseline.
    pub fn baseline(&self) -> i32 {
        match &self.faces {
            Faces::Bitmap(files) => files.first().map_or(12, |(f, _)| f.base),
            Faces::TrueType { faces, style } => match (style.baseline, faces.first()) {
                (Some(baseline), _) => baseline.round() as i32,
                (None, Some(face)) => face.as_scaled(Font::scale_of(face, style.size)).ascent().round() as i32,
                (None, None) => (style.size * 0.8).round() as i32,
            },
        }
    }

    /// Places every character of `chars` from pen position 0, with kerning; returns the
    /// placements and the pen's end.
    fn place<'a>(&'a self, chars: &[char]) -> (Vec<Placed<'a>>, i32) {
        let mut placed = Vec::with_capacity(chars.len());
        match &self.faces {
            Faces::Bitmap(files) => {
                let mut pen = 0;
                let first = files.first().map(|(f, _)| f);
                for (index, &c) in chars.iter().enumerate() {
                    if index > 0
                        && let Some(file) = first
                    {
                        pen += file.kerning.get(&(chars[index - 1] as u32, c as u32)).copied().unwrap_or(0);
                    }
                    match Font::bitmap_glyph(files, c) {
                        Some((glyph, page)) => {
                            placed.push(Placed::Bitmap { glyph, page, x: pen });
                            pen += glyph.advance;
                        }
                        None => placed.push(Placed::Missing),
                    }
                }
                (placed, pen)
            }
            Faces::TrueType { faces, style } => {
                let mut pen = 0.0_f32;
                let mut previous: Option<(usize, GlyphId)> = None;
                for &c in chars {
                    let Some((face_index, id)) = Font::truetype_glyph(faces, c) else {
                        placed.push(Placed::Missing);
                        previous = None;
                        continue;
                    };
                    let face = &faces[face_index];
                    let scaled = face.as_scaled(Font::scale_of(face, style.size));
                    if let Some((previous_face, previous_id)) = previous
                        && previous_face == face_index
                    {
                        pen += scaled.kern(previous_id, id);
                    }
                    // Glyphs stand on whole pixels, as hinted game text does.
                    placed.push(Placed::TrueType { face: face_index, id, x: pen.round() as i32 });
                    pen += if style.linear_advances { scaled.h_advance(id) } else { scaled.h_advance(id).round() };
                    previous = Some((face_index, id));
                }
                (placed, pen.round() as i32)
            }
        }
    }

    /// Width of plain text in pixels.
    pub fn measure(&self, text: &str) -> i32 {
        let chars: Vec<char> = strip_codes(text).chars().collect();
        self.place(&chars).1
    }

    /// Splits text into lines no wider than `max_width`, breaking at spaces (and at `\n`).
    pub fn wrap(&self, text: &str, max_width: i32) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut line = String::new();
            for word in paragraph.split(' ') {
                let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
                if !line.is_empty() && self.measure(&candidate) > max_width {
                    lines.push(std::mem::take(&mut line));
                    line = word.to_string();
                } else {
                    line = candidate;
                }
            }
            lines.push(line);
        }
        lines
    }

    fn colour_for(&self, code: char) -> [u8; 4] {
        if code == '!' {
            return self.colour;
        }
        match self.text_colours.get(&code).copied().or_else(|| default_text_colours().get(&code).copied()) {
            Some(rgb) => [rgb[0], rgb[1], rgb[2], 255],
            None => self.colour,
        }
    }

    fn runs(&self, text: &str) -> Vec<Run> {
        let mut runs = vec![Run { colour: self.colour, chars: Vec::new() }];
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '§' {
                let Some(code) = chars.next() else { break };
                runs.push(Run { colour: self.colour_for(code), chars: Vec::new() });
            } else if let Some(run) = runs.last_mut() {
                run.chars.push(c);
            }
        }
        runs
    }

    /// Draws one line with its top-left at (`x`, `y`). Characters the font lacks are skipped
    /// and returned.
    pub fn draw_line(&self, canvas: &mut Canvas, text: &str, x: i32, y: i32) -> Vec<char> {
        let runs = self.runs(text);
        let chars: Vec<char> = runs.iter().flat_map(|r| r.chars.iter().copied()).collect();
        let colours: Vec<[u8; 4]> = runs.iter().flat_map(|r| std::iter::repeat_n(r.colour, r.chars.len())).collect();
        let (placed, _) = self.place(&chars);
        let mut missing = Vec::new();
        for (c, p) in chars.iter().zip(&placed) {
            if matches!(p, Placed::Missing) && !c.is_whitespace() {
                missing.push(*c);
            }
        }
        match &self.faces {
            Faces::Bitmap(_) => {
                for (p, colour) in placed.iter().zip(&colours) {
                    if let Placed::Bitmap { glyph, page: Some(page), x: pen } = p {
                        draw_bitmap_glyph(canvas, page, glyph, x + pen, y, *colour);
                    }
                }
            }
            Faces::TrueType { faces, style } => {
                let baseline = y + self.baseline();
                let rasters: Vec<Option<Arc<Raster>>> = placed
                    .iter()
                    .map(|p| match p {
                        Placed::TrueType { face, id, .. } => self.raster(faces, style, *face, *id),
                        _ => None,
                    })
                    .collect();
                let border = self.border_colour.unwrap_or([0, 0, 0, 255]);
                // Effects of the whole line go below every face, as the game draws them.
                for layer in [Layer::Shadow, Layer::Outline, Layer::Face] {
                    for ((p, raster), colour) in placed.iter().zip(&rasters).zip(&colours) {
                        let (Placed::TrueType { x: pen, .. }, Some(raster)) = (p, raster) else { continue };
                        let tint = if layer == Layer::Face { *colour } else { border };
                        self.draw_raster(canvas, raster, layer, x + pen, baseline, y, tint, style);
                    }
                }
            }
        }
        missing
    }

    fn raster(&self, faces: &[FontArc], style: &TrueTypeStyle, face: usize, id: GlyphId) -> Option<Arc<Raster>> {
        let key = (face, id.0);
        if let Some(found) = self.rasters.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return found.clone();
        }
        let made = rasterize(&faces[face], style, id).map(Arc::new);
        self.rasters.lock().unwrap_or_else(|e| e.into_inner()).insert(key, made.clone());
        made
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_raster(&self, canvas: &mut Canvas, raster: &Raster, layer: Layer, pen_x: i32, baseline: i32, line_top: i32, tint: [u8; 4], style: &TrueTypeStyle) {
        let alpha = match layer {
            Layer::Face => &raster.face,
            Layer::Outline => &raster.outline,
            Layer::Shadow => &raster.shadow,
        };
        if alpha.is_empty() {
            return;
        }
        let line_height = self.line_height().max(1) as f64;
        for row in 0..raster.height {
            let py = baseline + raster.top + row as i32;
            let mut colour = tint;
            if layer == Layer::Face
                && let Some(g) = style.gradient
            {
                let t = (f64::from(py - line_top) + 0.5) / line_height;
                let factor = if t <= g.start { g.top } else { g.top + (g.bottom - g.top) * ((t - g.start) / (1.0 - g.start).max(1e-6)).min(1.0) };
                for channel in colour.iter_mut().take(3) {
                    *channel = (f64::from(*channel) * factor.clamp(0.0, 1.0)).round() as u8;
                }
            }
            for column in 0..raster.width {
                let a = alpha[row * raster.width + column];
                if a == 0 {
                    continue;
                }
                let a = (f32::from(a) * style.opacity).round() as u32;
                canvas.blend(pen_x + raster.left + column as i32, py, colour, a);
            }
        }
    }

    /// Draws text in a box the way an `instantTextBoxType` with `format = center` and
    /// `vertical_alignment = center` does: wrapped at the box width, every line centred.
    pub fn draw_centered(&self, canvas: &mut Canvas, text: &str, area: Rect) -> Vec<char> {
        let lines = self.wrap(text, area.width);
        let height = self.line_height() * lines.len() as i32;
        let mut y = area.y + (area.height - height) / 2;
        let mut missing = Vec::new();
        for line in lines {
            let width = self.measure(&line);
            missing.extend(self.draw_line(canvas, &line, area.x + (area.width - width) / 2, y));
            y += self.line_height();
        }
        missing
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    Shadow,
    Outline,
    Face,
}

/// A separable Gaussian blur of an alpha mask (`sigma` in pixels), in place.
fn blur(mask: &mut [f32], width: usize, height: usize, sigma: f64) {
    if sigma <= 0.0 {
        return;
    }
    let radius = (sigma * 3.0).ceil() as i32;
    let kernel: Vec<f32> = (-radius..=radius).map(|i| (-(f64::from(i * i)) / (2.0 * sigma * sigma)).exp() as f32).collect();
    let total: f32 = kernel.iter().sum();
    let kernel: Vec<f32> = kernel.iter().map(|k| k / total).collect();
    let mut temp = vec![0.0_f32; mask.len()];
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (k, weight) in kernel.iter().enumerate() {
                let sx = x as i32 + k as i32 - radius;
                if sx >= 0 && (sx as usize) < width {
                    sum += mask[y * width + sx as usize] * weight;
                }
            }
            temp[y * width + x] = sum;
        }
    }
    for y in 0..height {
        for x in 0..width {
            let mut sum = 0.0;
            for (k, weight) in kernel.iter().enumerate() {
                let sy = y as i32 + k as i32 - radius;
                if sy >= 0 && (sy as usize) < height {
                    sum += temp[sy as usize * width + x] * weight;
                }
            }
            mask[y * width + x] = sum;
        }
    }
}

/// Samples a mask at a fractional position, bilinearly; outside is empty.
fn sample(mask: &[f32], width: usize, height: usize, x: f64, y: f64) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
    let at = |ix: f64, iy: f64| -> f32 {
        if ix < 0.0 || iy < 0.0 || ix >= width as f64 || iy >= height as f64 { 0.0 } else { mask[iy as usize * width + ix as usize] }
    };
    let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1.0, y0) * fx;
    let bottom = at(x0, y0 + 1.0) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0) * fx;
    top * (1.0 - fy) + bottom * fy
}

fn to_bytes(mask: &[f32]) -> Vec<u8> {
    mask.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect()
}

/// Rasterizes one glyph with the style's effects. An effect's `blur` is a Gaussian sigma in
/// pixels and its `spread` multiplies the blurred coverage, so a small blur with a large spread
/// gives a hard edge and a large blur with a small one a soft glow.
fn rasterize(face: &FontArc, style: &TrueTypeStyle, id: GlyphId) -> Option<Raster> {
    let glyph = id.with_scale_and_position(Font::scale_of(face, style.size), point(0.0, 0.0));
    let outlined = face.outline_glyph(glyph)?;
    let bounds = outlined.px_bounds();
    let (gw, gh) = (bounds.width().max(0.0) as usize, bounds.height().max(0.0) as usize);
    if gw == 0 || gh == 0 {
        return None;
    }
    let embolden = f64::from(style.embolden.unwrap_or(0.0)) * f64::from(style.size) / 6.0;
    let effect_reach = |blur: f64, offset: f64| (blur * 3.0 + offset.abs()).ceil() as usize + 1;
    let mut pad = embolden.ceil() as usize + 1;
    if let Some(o) = style.outline {
        pad = pad.max(effect_reach(o.blur, 0.0) + embolden.ceil() as usize);
    }
    if let Some(s) = style.shadow {
        pad = pad.max(effect_reach(s.blur, s.offset[0].abs().max(s.offset[1].abs())) + embolden.ceil() as usize);
    }
    let (width, height) = (gw + pad * 2, gh + pad * 2);
    let mut coverage = vec![0.0_f32; width * height];
    outlined.draw(|x, y, c| {
        coverage[(y as usize + pad) * width + x as usize + pad] = c.min(1.0);
    });
    if embolden > 0.0 {
        // Grow the face by `embolden` pixels on every side (a max filter with a soft edge).
        let reach = embolden.ceil() as i32;
        let source = coverage.clone();
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let mut best = source[y as usize * width + x as usize];
                for dy in -reach..=reach {
                    for dx in -reach..=reach {
                        let (sx, sy) = (x + dx, y + dy);
                        if sx < 0 || sy < 0 || sx >= width as i32 || sy >= height as i32 {
                            continue;
                        }
                        let distance = f64::from(dx * dx + dy * dy).sqrt();
                        let weight = (embolden + 0.5 - distance).clamp(0.0, 1.0) as f32;
                        best = best.max(source[sy as usize * width + sx as usize] * weight);
                    }
                }
                coverage[y as usize * width + x as usize] = best;
            }
        }
    }
    if !style.antialias {
        for value in &mut coverage {
            *value = if *value >= 0.5 { 1.0 } else { 0.0 };
        }
    }
    let outline = style.outline.map(|o| {
        let mut mask = coverage.clone();
        blur(&mut mask, width, height, o.blur);
        for value in &mut mask {
            *value = (*value * o.spread.max(1.0) as f32).min(1.0);
        }
        to_bytes(&mask)
    });
    let shadow = style.shadow.map(|s| {
        let mut mask = vec![0.0_f32; width * height];
        for y in 0..height {
            for x in 0..width {
                mask[y * width + x] = sample(&coverage, width, height, x as f64 - s.offset[0], y as f64 - s.offset[1]);
            }
        }
        blur(&mut mask, width, height, s.blur);
        for value in &mut mask {
            *value = (*value * s.spread.max(1.0) as f32).min(1.0);
        }
        to_bytes(&mask)
    });
    Some(Raster {
        left: bounds.min.x as i32 - pad as i32,
        top: bounds.min.y as i32 - pad as i32,
        width,
        height,
        face: to_bytes(&coverage),
        outline: outline.unwrap_or_default(),
        shadow: shadow.unwrap_or_default(),
    })
}

/// Text without `§X` colour codes.
pub fn strip_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '§' {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

fn draw_bitmap_glyph(canvas: &mut Canvas, page: &Image, glyph: &Glyph, x: i32, y: i32, colour: [u8; 4]) {
    // The page's alpha is the glyph's coverage; its colour tints the text colour.
    for gy in 0..glyph.height {
        for gx in 0..glyph.width {
            let (sx, sy) = (glyph.x + gx, glyph.y + gy);
            if sx < 0 || sy < 0 || sx >= page.width as i32 || sy >= page.height as i32 {
                continue;
            }
            let index = (sy as usize * page.width as usize + sx as usize) * 4;
            let texel = &page.rgba[index..index + 4];
            if texel[3] == 0 {
                continue;
            }
            let tinted = [
                (u32::from(texel[0]) * u32::from(colour[0]) / 255) as u8,
                (u32::from(texel[1]) * u32::from(colour[1]) / 255) as u8,
                (u32::from(texel[2]) * u32::from(colour[2]) / 255) as u8,
                (u32::from(texel[3]) * u32::from(colour[3]) / 255) as u8,
            ];
            canvas.blend(x + glyph.x_offset + gx, y + glyph.y_offset + gy, tinted, 255);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FNT: &str = "info face=\"Test\" size=16\ncommon lineHeight=16 base=13 scaleW=8 scaleH=8 pages=1\npage id=0 file=\"test.dds\"\nchars count=2\nchar id=65 x=0 y=0 width=2 height=2 xoffset=0 yoffset=1 xadvance=3 page=0 chnl=15\nchar id=32 x=0 y=0 width=0 height=0 xoffset=0 yoffset=0 xadvance=4 page=0 chnl=15\nkerning first=65 second=65 amount=-1\n";

    #[test]
    fn parses_and_measures() {
        let file = FontFile::parse(FNT);
        assert_eq!(file.line_height, 16);
        assert_eq!(file.pages, ["test.dds"]);
        assert_eq!(file.glyphs[&65].advance, 3);
        let font = Font::bitmap(vec![(file, vec![None])], [255; 4], default_text_colours());
        assert_eq!(font.measure("AA"), 5);
        assert_eq!(font.measure("§YA A§!"), 10);
        assert_eq!(font.wrap("A A A", 10), ["A A", "A"]);
        assert_eq!(font.wrap("A A A", 7), ["A", "A", "A"]);
        assert!(font.has_glyph('A'));
        assert!(!font.has_glyph('B'));
    }

    #[test]
    fn colour_codes_prefer_the_font_then_the_game_table() {
        let mut own = HashMap::new();
        own.insert('Y', [1, 2, 3]);
        let font = Font::bitmap(Vec::new(), [9, 9, 9, 255], own);
        assert_eq!(font.colour_for('Y'), [1, 2, 3, 255]);
        assert_eq!(font.colour_for('R'), [255, 50, 50, 255]);
        assert_eq!(font.colour_for('!'), [9, 9, 9, 255]);
        assert_eq!(font.colour_for('?'), [9, 9, 9, 255]);
    }
}
