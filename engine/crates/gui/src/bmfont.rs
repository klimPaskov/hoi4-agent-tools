//! The text form of a BMFont (`.fnt`) file.
//!
//! Adapted from `parseBmFont` in `src/hoi4_agent_tools/gui/assets.ts` (main 2be6b32), with the
//! same ceilings and refusals. The rest of the asset catalog is not ported yet.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use hoi4_engine::symbol_index::reader::is_js_space;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::error::GuiError;
use crate::limits::{
    GUI_BMFONT_MAX_BYTES, GUI_BMFONT_MAX_CHARACTERS, GUI_BMFONT_MAX_FIELDS_PER_RECORD, GUI_BMFONT_MAX_KERNING_PAIRS, GUI_BMFONT_MAX_PAGES,
    GUI_BMFONT_MAX_RECORDS,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BmFontCharacter {
    pub id: u32,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub x_offset: i64,
    pub y_offset: i64,
    pub x_advance: i64,
    pub page: i64,
    pub channel_mask: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BmFontMetrics {
    pub size: i64,
    pub line_height: i64,
    pub base: i64,
    pub base_declared: bool,
    /// Page files in the order of their ids.
    pub pages: Vec<String>,
    pub characters: BTreeMap<u32, BmFontCharacter>,
    /// Keyed by the first and the second character.
    pub kerning: HashMap<(i64, i64), i64>,
    pub channel_roles: Option<[i64; 4]>,
}

enum Field<'t> {
    Text(&'t str),
    Number(i64),
}

static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([A-Za-z][A-Za-z0-9]*)=(?:"([^"]*)"|(-?[0-9]+))"#).expect("a fixed pattern"));

const MAXIMUM_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

struct Fields<'t>(HashMap<&'t str, Field<'t>>);

impl<'t> Fields<'t> {
    fn parse(line: &'t str) -> Result<Self, GuiError> {
        let mut result = HashMap::new();
        for (index, found) in FIELD.captures_iter(line).enumerate() {
            if index >= GUI_BMFONT_MAX_FIELDS_PER_RECORD {
                return Err(blocked(
                    "GUI_FONT_FIELD_BUDGET_BLOCKED",
                    "BMFont record exceeds the fixed field ceiling",
                    vec![("fields", json!(index + 1)), ("maximumFieldsPerRecord", json!(GUI_BMFONT_MAX_FIELDS_PER_RECORD))],
                ));
            }
            let Some(key) = found.get(1).map(|key| key.as_str()) else { continue };
            let value = match (found.get(2), found.get(3)) {
                (Some(quoted), _) => Field::Text(quoted.as_str()),
                (None, numeric) => {
                    let number = numeric.and_then(|numeric| numeric.as_str().parse::<i64>().ok());
                    let Some(number) = number.filter(|number| number.unsigned_abs() <= MAXIMUM_SAFE_INTEGER as u64) else {
                        return Err(blocked("GUI_FONT_FIELD_INVALID", "BMFont numeric fields must be safe integers", vec![("field", json!(key))]));
                    };
                    Field::Number(number)
                }
            };
            result.insert(key, value);
        }
        Ok(Fields(result))
    }

    fn number(&self, key: &str) -> Option<i64> {
        match self.0.get(key)? {
            Field::Number(number) => Some(*number),
            Field::Text(_) => None,
        }
    }

    fn text(&self, key: &str) -> Option<&'t str> {
        match self.0.get(key)? {
            Field::Text(text) => Some(text),
            Field::Number(_) => None,
        }
    }
}

fn blocked(code: &str, message: &str, entries: Vec<(&str, Value)>) -> GuiError {
    let details: Map<String, Value> = entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect();
    GuiError::with_details(code, message, details)
}

/// `parseBmFont`: `None` when the text holds no BMFont record.
pub fn parse_bm_font(text: &str) -> Result<Option<BmFontMetrics>, GuiError> {
    if text.len() > GUI_BMFONT_MAX_BYTES {
        return Err(blocked(
            "GUI_FONT_BYTES_BLOCKED",
            "BMFont source exceeds the fixed 2 MiB admission ceiling",
            vec![("maximumBytes", json!(GUI_BMFONT_MAX_BYTES))],
        ));
    }
    let mut size = 16;
    let mut line_height = 16;
    let mut base = None;
    let mut channel_roles = None;
    let mut pages: BTreeMap<i64, String> = BTreeMap::new();
    let mut characters: BTreeMap<u32, BmFontCharacter> = BTreeMap::new();
    let mut kerning: HashMap<(i64, i64), i64> = HashMap::new();
    let mut recognised = false;
    for (index, raw) in text.split('\n').enumerate() {
        if index >= GUI_BMFONT_MAX_RECORDS {
            return Err(blocked(
                "GUI_FONT_RECORD_BUDGET_BLOCKED",
                "BMFont source exceeds the fixed record ceiling",
                vec![("records", json!(index + 1)), ("maximumRecords", json!(GUI_BMFONT_MAX_RECORDS))],
            ));
        }
        let line = raw.trim_matches(is_js_space);
        if line.starts_with("info ") {
            size = Fields::parse(line)?.number("size").unwrap_or(size).abs();
        } else if line.starts_with("common ") {
            let fields = Fields::parse(line)?;
            line_height = fields.number("lineHeight").unwrap_or(line_height);
            base = fields.number("base").or(base);
            if let (Some(red), Some(green), Some(blue), Some(alpha)) =
                (fields.number("redChnl"), fields.number("greenChnl"), fields.number("blueChnl"), fields.number("alphaChnl"))
            {
                channel_roles = Some([red, green, blue, alpha]);
            }
        } else if line.starts_with("page ") {
            let fields = Fields::parse(line)?;
            let id = fields.number("id").unwrap_or(pages.len() as i64);
            if !(0..GUI_BMFONT_MAX_PAGES as i64).contains(&id) {
                return Err(blocked(
                    "GUI_FONT_PAGE_BUDGET_BLOCKED",
                    "BMFont page id exceeds the fixed page-map ceiling",
                    vec![("pageId", json!(id)), ("maximumPages", json!(GUI_BMFONT_MAX_PAGES))],
                ));
            }
            if let Some(file) = fields.text("file") {
                if !pages.contains_key(&id) && pages.len() >= GUI_BMFONT_MAX_PAGES {
                    return Err(blocked(
                        "GUI_FONT_PAGE_BUDGET_BLOCKED",
                        "BMFont source exceeds the fixed page-map ceiling",
                        vec![("pages", json!(pages.len() + 1)), ("maximumPages", json!(GUI_BMFONT_MAX_PAGES))],
                    ));
                }
                pages.insert(id, file.to_string());
            }
        } else if line.starts_with("char ") {
            let fields = Fields::parse(line)?;
            if let Some(id) = fields.number("id").and_then(|id| u32::try_from(id).ok()).filter(|id| *id <= 0x10_ffff) {
                if !characters.contains_key(&id) && characters.len() >= GUI_BMFONT_MAX_CHARACTERS {
                    return Err(blocked(
                        "GUI_FONT_CHARACTER_BUDGET_BLOCKED",
                        "BMFont source exceeds the fixed character-map ceiling",
                        vec![("characters", json!(characters.len() + 1)), ("maximumCharacters", json!(GUI_BMFONT_MAX_CHARACTERS))],
                    ));
                }
                let or_zero = |key: &str| fields.number(key).unwrap_or(0);
                let character = BmFontCharacter {
                    id,
                    x: or_zero("x"),
                    y: or_zero("y"),
                    width: or_zero("width"),
                    height: or_zero("height"),
                    x_offset: or_zero("xoffset"),
                    y_offset: or_zero("yoffset"),
                    x_advance: fields.number("xadvance").unwrap_or_else(|| or_zero("width")),
                    page: or_zero("page"),
                    channel_mask: fields.number("chnl").unwrap_or(15),
                };
                characters.insert(id, character);
            }
        } else if line.starts_with("kerning ") {
            let fields = Fields::parse(line)?;
            if let (Some(first), Some(second)) = (fields.number("first"), fields.number("second")) {
                let key = (first, second);
                if !kerning.contains_key(&key) && kerning.len() >= GUI_BMFONT_MAX_KERNING_PAIRS {
                    return Err(blocked(
                        "GUI_FONT_KERNING_BUDGET_BLOCKED",
                        "BMFont source exceeds the fixed kerning-map ceiling",
                        vec![("kerningPairs", json!(kerning.len() + 1)), ("maximumKerningPairs", json!(GUI_BMFONT_MAX_KERNING_PAIRS))],
                    ));
                }
                kerning.insert(key, fields.number("amount").unwrap_or(0));
            }
        } else {
            continue;
        }
        recognised = true;
    }
    Ok(recognised.then(|| BmFontMetrics {
        size: size.max(1),
        line_height: line_height.max(1),
        base: base.unwrap_or_else(|| size.min(line_height)).max(0),
        base_declared: base.is_some(),
        pages: pages.into_values().collect(),
        characters,
        kerning,
        channel_roles,
    }))
}
