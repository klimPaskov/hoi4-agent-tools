//! Font definitions as the game declares them, in both forms the game has used:
//!
//! * up to game 1.20.2, `bitmapfont` (and `bitmapfont_override`) entries in `interface/*.gfx`
//!   whose `fontfiles` list names BMFont text files (`.fnt`) with their glyph pages;
//! * from game 1.20.3, `truetypefont` entries in the same `bitmapfonts = { }` block, with a
//!   size, line height, baseline, effects and `language_override` blocks, whose `fontfiles`
//!   names a `fontfiles = { name group = { languages files } }` block of a `gfx/fonts/*.font`
//!   file. Each group lists TrueType or OpenType files searched in order for a language.
//!
//! [`FontCatalog::resolve`] turns the definitions into one [`ResolvedFont`] per name and
//! language. The TypeScript window renderer reads the same files with its own reader
//! (`src/hoi4_agent_tools/gui/font-catalog.ts`); both pass the shared cases in
//! `engine/fixtures/fonts/catalog-cases.json`.

use std::collections::{BTreeMap, HashMap};

use hoi4_engine::sprites::normalize_texture_path;
use hoi4_syntax::{Block, Document, Item, Value};
use serde::{Deserialize, Serialize};

/// Which form a definition has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontKind {
    Bitmapfont,
    Truetypefont,
}

/// `outline = { blur spread }`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outline {
    pub blur: f64,
    pub spread: f64,
}

/// `shadow = { offset = { x y } blur spread }`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    pub offset: [f64; 2],
    pub blur: f64,
    pub spread: f64,
}

/// `gradient = { top start bottom }`: the face is `top` bright down to `start` (a fraction of
/// the line), then fades to `bottom` at the line's foot.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gradient {
    pub top: f64,
    pub start: f64,
    pub bottom: f64,
}

/// The fields a `truetypefont` entry and its `language_override` blocks can set.
#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    size: Option<f64>,
    line_height: Option<f64>,
    baseline: Option<f64>,
    antialias: Option<bool>,
    embolden: Option<f64>,
    hinting: Option<String>,
    opacity: Option<f64>,
    linear_advances: Option<bool>,
    colour: Option<[u8; 4]>,
    border_colour: Option<[u8; 4]>,
    outline: Option<Outline>,
    shadow: Option<Shadow>,
    gradient: Option<Gradient>,
}

impl Style {
    fn apply(&mut self, other: &Style) {
        macro_rules! take {
            ($($field:ident),*) => {$(if other.$field.is_some() { self.$field = other.$field.clone(); })*};
        }
        take!(size, line_height, baseline, antialias, embolden, hinting, opacity, linear_advances, colour, border_colour, outline, shadow, gradient);
    }
}

/// One font entry of a `.gfx` file.
#[derive(Clone, Debug, PartialEq)]
pub struct FontDef {
    pub name: String,
    pub kind: FontKind,
    /// `bitmapfont_override`: applies only to its `languages` and inherits the base entry's colours.
    pub override_entry: bool,
    /// `languages` of a bitmap entry; empty means every language.
    pub languages: Vec<String>,
    /// Bitmap entries: the `.fnt` stems (`fontfiles` list, then `path`).
    pub bitmap_files: Vec<String>,
    /// TrueType entries: the name of a `.font` `fontfiles` block.
    pub fontfiles: Option<String>,
    style: Style,
    overrides: Vec<(Vec<String>, Style)>,
    pub text_colours: BTreeMap<char, [u8; 3]>,
    /// `layer:relative path` of the `.gfx` file.
    pub source: String,
}

/// One `fontfiles` block of a `.font` file: groups of files, each for a set of languages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontFilesDef {
    pub groups: Vec<(Vec<String>, Vec<String>)>,
    pub source: String,
}

/// A font as one language sees it: what the renderers draw with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedFont {
    pub kind: FontKind,
    /// Bitmap fonts: `.fnt` stems in search order. TrueType fonts: font files in fallback order.
    pub files: Vec<String>,
    /// The `fontfiles` block a TrueType font names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fontfiles: Option<String>,
    /// TrueType size in pixels per em.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<f64>,
    /// `#rrggbbaa`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_colour: Option<String>,
    /// Colour codes: the `bitmapfonts`-level table, then the entry's own; `#rrggbb`.
    pub text_colours: BTreeMap<String, String>,
    pub antialias: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embolden: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<Outline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Shadow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient: Option<Gradient>,
    /// Alpha multiplier of the whole glyph (`opacity`, also inside `effects`); absent when 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// `linear_advances = no` rounds each advance to whole pixels; absent means the face's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear_advances: Option<bool>,
}

pub fn hex_rgba(c: [u8; 4]) -> String {
    format!("#{:02x}{:02x}{:02x}{:02x}", c[0], c[1], c[2], c[3])
}

pub fn hex_rgb(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Parses a `#rrggbb` or `#rrggbbaa` value back to RGBA.
pub fn parse_hex(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix('#')?;
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    match hex.len() {
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

/// `color = 0xAARRGGBB` (alpha first: `0xff000000` is opaque black), or `0xRRGGBB` opaque.
pub fn parse_colour(text: &str) -> Option<[u8; 4]> {
    let hex = text.trim().strip_prefix("0x").or_else(|| text.trim().strip_prefix("0X"))?;
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some([(value >> 16) as u8, (value >> 8) as u8, value as u8, 255]),
        8 => Some([(value >> 16) as u8, (value >> 8) as u8, value as u8, (value >> 24) as u8]),
        _ => None,
    }
}

fn entries_named<'a>(doc: &'a Document, block: &'a Block, key: &'a str) -> impl Iterator<Item = &'a hoi4_syntax::Entry> + 'a {
    block.entries().filter(move |e| doc.key(e).eq_ignore_ascii_case(key))
}

fn scalar(doc: &Document, block: &Block, key: &str) -> Option<String> {
    entries_named(doc, block, key).filter_map(|e| e.value.as_scalar()).map(|t| doc.text(t).trim().to_string()).last()
}

fn number(doc: &Document, block: &Block, key: &str) -> Option<f64> {
    scalar(doc, block, key).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite())
}

fn boolean(doc: &Document, block: &Block, key: &str) -> Option<bool> {
    scalar(doc, block, key).and_then(|v| match v.to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    })
}

fn sub_block<'a>(doc: &Document, block: &'a Block, key: &str) -> Option<&'a Block> {
    block.entries().filter(|e| doc.key(e).eq_ignore_ascii_case(key)).filter_map(|e| e.value.as_block()).last()
}

/// The bare values of a list block, such as `{ "l_english" "l_german" }` or `{ 2 2 }`.
fn list(doc: &Document, block: &Block) -> Vec<String> {
    block
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Value(Value::Scalar(token)) => Some(doc.text(*token).trim().to_string()),
            _ => None,
        })
        .collect()
}

fn list_of(doc: &Document, block: &Block, key: &str) -> Vec<String> {
    entries_named(doc, block, key).filter_map(|e| e.value.as_block()).flat_map(|b| list(doc, b)).collect()
}

fn numbers(doc: &Document, block: &Block) -> Vec<f64> {
    list(doc, block).iter().filter_map(|v| v.parse::<f64>().ok()).collect()
}

fn outline(doc: &Document, block: &Block) -> Option<Outline> {
    let b = sub_block(doc, block, "outline")?;
    Some(Outline { blur: number(doc, b, "blur").unwrap_or(0.0), spread: number(doc, b, "spread").unwrap_or(0.0) })
}

fn shadow(doc: &Document, block: &Block) -> Option<Shadow> {
    let b = sub_block(doc, block, "shadow")?;
    let offset = sub_block(doc, b, "offset").map(|o| numbers(doc, o)).unwrap_or_default();
    Some(Shadow {
        offset: [offset.first().copied().unwrap_or(0.0), offset.get(1).copied().unwrap_or(0.0)],
        blur: number(doc, b, "blur").unwrap_or(0.0),
        spread: number(doc, b, "spread").unwrap_or(0.0),
    })
}

fn gradient(doc: &Document, block: &Block) -> Option<Gradient> {
    let b = sub_block(doc, block, "gradient")?;
    Some(Gradient { top: number(doc, b, "top").unwrap_or(1.0), start: number(doc, b, "start").unwrap_or(0.0), bottom: number(doc, b, "bottom").unwrap_or(1.0) })
}

fn style(doc: &Document, block: &Block) -> Style {
    // Effects stand directly in the entry or inside an `effects = { }` block.
    let effects = sub_block(doc, block, "effects");
    fn effect<T>(doc: &Document, block: &Block, effects: Option<&Block>, read: fn(&Document, &Block) -> Option<T>) -> Option<T> {
        effects.and_then(|e| read(doc, e)).or_else(|| read(doc, block))
    }
    Style {
        size: number(doc, block, "size"),
        line_height: number(doc, block, "line_height"),
        baseline: number(doc, block, "baseline"),
        antialias: boolean(doc, block, "antialias"),
        embolden: number(doc, block, "embolden"),
        hinting: scalar(doc, block, "hinting"),
        opacity: effects.and_then(|e| number(doc, e, "opacity")).or_else(|| number(doc, block, "opacity")),
        linear_advances: boolean(doc, block, "linear_advances"),
        colour: scalar(doc, block, "color").and_then(|c| parse_colour(&c)),
        border_colour: scalar(doc, block, "border_color").and_then(|c| parse_colour(&c)),
        outline: effect(doc, block, effects, outline),
        shadow: effect(doc, block, effects, shadow),
        gradient: effect(doc, block, effects, gradient),
    }
}

/// A `textcolors = { X = { r g b } }` table.
pub fn text_colours(doc: &Document, block: &Block) -> BTreeMap<char, [u8; 3]> {
    let mut out = BTreeMap::new();
    let Some(colours) = sub_block(doc, block, "textcolors") else { return out };
    for colour in colours.entries() {
        let key = doc.key(colour);
        let mut chars = key.chars();
        let (Some(code), None) = (chars.next(), chars.next()) else { continue };
        let Some(rgb) = colour.value.as_block() else { continue };
        if let [r, g, b, ..] = numbers(doc, rgb)[..] {
            out.insert(code, [r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8]);
        }
    }
    out
}

/// The fonts of one `.gfx` file, and its `bitmapfonts`-level colour codes.
#[derive(Clone, Debug, Default)]
pub struct GfxFonts {
    pub fonts: Vec<FontDef>,
    pub text_colours: BTreeMap<char, [u8; 3]>,
}

/// Reads every font entry of a parsed `.gfx` file.
pub fn read_gfx_fonts(doc: &Document, source: &str) -> GfxFonts {
    let mut out = GfxFonts::default();
    for top in doc.root.entries() {
        if !doc.key(top).eq_ignore_ascii_case("bitmapfonts") {
            continue;
        }
        let Some(list_block) = top.value.as_block() else { continue };
        out.text_colours.extend(text_colours(doc, list_block));
        for entry in list_block.entries() {
            let key = doc.key(entry).to_ascii_lowercase();
            let Some(block) = entry.value.as_block() else { continue };
            let Some(name) = scalar(doc, block, "name").filter(|n| !n.is_empty()) else { continue };
            let base = FontDef {
                name,
                kind: FontKind::Bitmapfont,
                override_entry: false,
                languages: Vec::new(),
                bitmap_files: Vec::new(),
                fontfiles: None,
                style: Style::default(),
                overrides: Vec::new(),
                text_colours: text_colours(doc, block),
                source: source.to_string(),
            };
            match key.as_str() {
                "bitmapfont" | "bitmapfont_override" => {
                    let mut files: Vec<String> = list_of(doc, block, "fontfiles").iter().map(|f| normalize_texture_path(f)).collect();
                    if let Some(path) = scalar(doc, block, "path") {
                        files.push(normalize_texture_path(&path));
                    }
                    out.fonts.push(FontDef {
                        override_entry: key == "bitmapfont_override",
                        languages: list_of(doc, block, "languages"),
                        bitmap_files: files,
                        style: Style {
                            colour: scalar(doc, block, "color").and_then(|c| parse_colour(&c)),
                            border_colour: scalar(doc, block, "border_color").and_then(|c| parse_colour(&c)),
                            ..Style::default()
                        },
                        ..base
                    });
                }
                "truetypefont" => {
                    let overrides = entries_named(doc, block, "language_override")
                        .filter_map(|e| e.value.as_block())
                        .map(|o| (list_of(doc, o, "languages"), style(doc, o)))
                        .collect();
                    out.fonts.push(FontDef {
                        kind: FontKind::Truetypefont,
                        fontfiles: scalar(doc, block, "fontfiles"),
                        style: style(doc, block),
                        overrides,
                        ..base
                    });
                }
                _ => {}
            }
        }
    }
    out
}

/// Reads the `fontfiles` blocks of a parsed `.font` file.
pub fn read_font_files(doc: &Document, source: &str) -> Vec<(String, FontFilesDef)> {
    let mut out = Vec::new();
    for top in doc.root.entries() {
        if !doc.key(top).eq_ignore_ascii_case("fontfiles") {
            continue;
        }
        let Some(block) = top.value.as_block() else { continue };
        let Some(name) = scalar(doc, block, "name").filter(|n| !n.is_empty()) else { continue };
        let groups = entries_named(doc, block, "group")
            .filter_map(|e| e.value.as_block())
            .map(|g| (list_of(doc, g, "languages"), list_of(doc, g, "files").iter().map(|f| normalize_texture_path(f)).collect()))
            .collect();
        out.push((name, FontFilesDef { groups, source: source.to_string() }));
    }
    out
}

fn has_language(languages: &[String], language: &str) -> bool {
    languages.iter().any(|l| l.eq_ignore_ascii_case(language))
}

/// Every font definition and `fontfiles` block of a workspace, in load order.
#[derive(Clone, Debug, Default)]
pub struct FontCatalog {
    /// By lower-case name, in load order (game first, mod last; within a layer by file path,
    /// then by position in the file).
    pub fonts: HashMap<String, Vec<FontDef>>,
    /// By lower-case name; the last definition in load order wins.
    pub font_files: HashMap<String, FontFilesDef>,
    /// `bitmapfonts`-level colour codes; later files overwrite earlier codes.
    pub text_colours: BTreeMap<char, [u8; 3]>,
}

impl FontCatalog {
    /// Adds one `.gfx` file's fonts. Call in load order.
    pub fn add_gfx(&mut self, fonts: &GfxFonts) {
        self.text_colours.extend(fonts.text_colours.iter().map(|(k, v)| (*k, *v)));
        for font in &fonts.fonts {
            self.fonts.entry(font.name.to_ascii_lowercase()).or_default().push(font.clone());
        }
    }

    /// Adds one `.font` file's blocks. Call in load order.
    pub fn add_font_files(&mut self, blocks: &[(String, FontFilesDef)]) {
        for (name, def) in blocks {
            self.font_files.insert(name.to_ascii_lowercase(), def.clone());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
    }

    /// The font `name` as `language` (`l_english`, ...) sees it, or why there is none.
    ///
    /// The entry is the last one in load order that applies to the language, preferring one whose
    /// `languages` name it. A `bitmapfont_override` inherits the colours of the last base entry and
    /// adds its colour codes to the base's. A TrueType entry applies every `language_override`
    /// that names the language, in order, and takes the files of the first `fontfiles` group
    /// that names it (or the `l_english` group, or the first group, when none does).
    pub fn resolve(&self, name: &str, language: &str) -> Result<ResolvedFont, String> {
        let defs = self.fonts.get(&name.to_ascii_lowercase()).ok_or_else(|| format!("font {name} is not defined"))?;
        let eligible: Vec<&FontDef> = defs.iter().filter(|d| d.languages.is_empty() || has_language(&d.languages, language)).collect();
        let chosen = eligible
            .iter()
            .rev()
            .find(|d| has_language(&d.languages, language))
            .or_else(|| eligible.iter().rev().find(|d| !d.override_entry))
            .or_else(|| eligible.last())
            .copied()
            .ok_or_else(|| format!("font {name} has no definition for {language}"))?;
        let mut text_colours: BTreeMap<char, [u8; 3]> = self.text_colours.clone();
        let mut style = Style::default();
        if chosen.override_entry
            && let Some(base) = eligible.iter().rev().find(|d| !d.override_entry && d.languages.is_empty())
        {
            style.colour = base.style.colour;
            style.border_colour = base.style.border_colour;
            text_colours.extend(base.text_colours.iter().map(|(k, v)| (*k, *v)));
        }
        style.apply(&chosen.style);
        text_colours.extend(chosen.text_colours.iter().map(|(k, v)| (*k, *v)));
        for (languages, o) in &chosen.overrides {
            if has_language(languages, language) {
                style.apply(o);
            }
        }
        let files = match chosen.kind {
            FontKind::Bitmapfont => chosen.bitmap_files.clone(),
            FontKind::Truetypefont => {
                let block_name = chosen.fontfiles.as_deref().ok_or_else(|| format!("font {name} names no fontfiles"))?;
                let block = self
                    .font_files
                    .get(&block_name.to_ascii_lowercase())
                    .ok_or_else(|| format!("font {name}: fontfiles {block_name} is not defined in any gfx/fonts/*.font file"))?;
                block
                    .groups
                    .iter()
                    .find(|(languages, _)| has_language(languages, language))
                    .or_else(|| block.groups.iter().find(|(languages, _)| has_language(languages, "l_english")))
                    .or_else(|| block.groups.first())
                    .map(|(_, files)| files.clone())
                    .unwrap_or_default()
            }
        };
        Ok(ResolvedFont {
            kind: chosen.kind,
            files,
            fontfiles: chosen.fontfiles.clone(),
            size: style.size,
            line_height: style.line_height,
            baseline: style.baseline,
            colour: style.colour.map(hex_rgba),
            border_colour: style.border_colour.map(hex_rgba),
            text_colours: text_colours.into_iter().map(|(k, v)| (k.to_string(), hex_rgb(v))).collect(),
            antialias: style.antialias.unwrap_or(true),
            embolden: style.embolden.filter(|e| *e > 0.0),
            opacity: style.opacity.filter(|o| *o < 1.0).map(|o| o.clamp(0.0, 1.0)),
            linear_advances: style.linear_advances,
            outline: style.outline,
            shadow: style.shadow,
            gradient: style.gradient,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_1203_effect_keys_are_read() {
        let text = "bitmapfonts = {\n truetypefont = {\n name = \"hoi_x\"\n fontfiles = \"f\"\n size = 14\n linear_advances = yes\n color_pages = yes\n supersample = 3\n language_override = {\n languages = { \"l_korean\" }\n linear_advances = no\n effects = {\n opacity = 0.5\n outline = { blur = 0.4 spread = 10 }\n gradient = { top = 0.0 bottom = 0.0 }\n }\n }\n }\n}\n";
        let mut catalog = FontCatalog::default();
        catalog.add_gfx(&read_gfx_fonts(&Document::parse(text.as_bytes().to_vec()), "t:core.gfx"));
        let font = "fontfiles = {\n name = \"f\"\n group = {\n languages = { \"l_english\" }\n files = { \"gfx/fonts/f.ttf\" }\n }\n}\n";
        catalog.add_font_files(&read_font_files(&Document::parse(font.as_bytes().to_vec()), "t:f.font"));
        let english = catalog.resolve("hoi_x", "l_english").unwrap();
        assert_eq!((english.opacity, english.linear_advances, english.outline), (None, Some(true), None));
        let korean = catalog.resolve("hoi_x", "l_korean").unwrap();
        assert_eq!(korean.opacity, Some(0.5));
        assert_eq!(korean.linear_advances, Some(false));
        assert_eq!(korean.outline, Some(Outline { blur: 0.4, spread: 10.0 }));
        assert_eq!(korean.gradient, Some(Gradient { top: 0.0, start: 0.0, bottom: 0.0 }));
    }

    #[test]
    fn colours_are_alpha_first() {
        assert_eq!(parse_colour("0xff000000"), Some([0, 0, 0, 255]));
        assert_eq!(parse_colour("0xc7000000"), Some([0, 0, 0, 0xc7]));
        assert_eq!(parse_colour("0xffbbbbbb"), Some([0xbb, 0xbb, 0xbb, 255]));
        assert_eq!(parse_colour("0x7799ff"), Some([0x77, 0x99, 0xff, 255]));
        assert_eq!(parse_colour("white"), None);
        assert_eq!(parse_hex("#11223344"), Some([0x11, 0x22, 0x33, 0x44]));
    }
}
