//! Ported from `src/hoi4_agent_tools/map/world-preview-style.ts`: the political colours and the
//! graphical terrain the offline world preview reads from the active source files
//! (`previewPoliticalPalette`, `previewGraphicalTerrain`).
//!
//! Interpretation stays bounded (file size, total size, file count) and uses only the authorized
//! active source bytes, parsed through the engine's TypeScript-compatible Clausewitz reader.

use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units, sha256_hex};
use hoi4_core::diagnostics::has_blocking;
use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader::{self, Assignment, Block, Entry, Value};

use crate::model::{MapError, MapIndex, OrderedMap, normalized_path};
use crate::parse::bmp::BmpImage;
use crate::parse::script::with_script;

/// A byte RGB colour (`PreviewColor`).
pub type PreviewColor = [u8; 3];

/// `PreviewPoliticalPalette`.
#[derive(Debug, Clone)]
pub struct PreviewPoliticalPalette {
    /// Colour per owner tag, in sorted tag order.
    pub colors: OrderedMap<String, PreviewColor>,
    /// Display path of the country file each colour was read from.
    pub sources: OrderedMap<String, String>,
    /// Tags whose colour comes from the stable hash fallback.
    pub fallback_tags: Vec<String>,
}

/// `PreviewGraphicalTerrain`.
pub struct PreviewGraphicalTerrain {
    pub terrain: Option<BmpImage>,
    pub cities: Option<BmpImage>,
    /// Terrain type per palette index.
    pub types: HashMap<u8, String>,
    /// Palette indices of permanent snow.
    pub snow_indices: BTreeSet<u8>,
    pub source_files: Vec<String>,
}

const PREVIEW_STYLE_FILE_BYTES: usize = 65_536;
const PREVIEW_STYLE_TOTAL_BYTES: usize = 4_194_304;
const PREVIEW_STYLE_FILE_COUNT: usize = 512;

/// `normalized`: forward slashes, no leading `./`, lower case.
fn normalized(value: &str) -> String {
    normalized_path(value)
}

/// `PreviewStyleParser`: bounded parsing of the source files the style reads.
#[derive(Default)]
struct PreviewStyleParser {
    bytes: usize,
    files: usize,
}

impl PreviewStyleParser {
    /// Parses the file and hands the document and its decoded text to `read`. `None` when a bound
    /// stops the read or the document has an error.
    fn parse<R>(&mut self, file: &ScannedFile, read: impl FnOnce(&Block, &str) -> R) -> Option<R> {
        if file.bytes.len() > PREVIEW_STYLE_FILE_BYTES || self.bytes + file.bytes.len() > PREVIEW_STYLE_TOTAL_BYTES || self.files >= PREVIEW_STYLE_FILE_COUNT {
            return None;
        }
        self.bytes += file.bytes.len();
        self.files += 1;
        with_script(&file.bytes, &file.display_path, |script| {
            if has_blocking(&script.diagnostics()) {
                return None;
            }
            let (text, _) = reader::decode(&file.bytes);
            Some(read(script.root(), &text))
        })
    }
}

/// `assignments(block, key)` of the TypeScript source helpers.
fn keyed<'b, 'a>(block: &'b Block<'a>, key: &'b str) -> impl Iterator<Item = &'b Assignment<'a>> {
    block.assignments().filter(move |entry| entry.key.value == key)
}

/// `childBlocks(block, key)`.
fn child_blocks<'b, 'a>(block: &'b Block<'a>, key: &'b str) -> Vec<&'b Block<'a>> {
    keyed(block, key)
        .filter_map(|entry| match &entry.value {
            Value::Block(child) => Some(child),
            Value::Scalar(_) => None,
        })
        .collect()
}

/// `/^\d+$/u`: one or more ASCII digits.
fn digits_only(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// The numbers of a colour block: `flatMap` over its entries, a digit-only scalar as its number
/// and every other entry as `NaN`.
fn colour_numbers(block: &Block) -> Vec<f64> {
    block
        .entries
        .iter()
        .map(|entry| match entry {
            Entry::Scalar(scalar) if digits_only(&scalar.value) => scalar.value.parse::<f64>().unwrap_or(f64::NAN),
            _ => f64::NAN,
        })
        .collect()
}

fn is_byte(value: f64) -> bool {
    value.fract() == 0.0 && (0.0..=255.0).contains(&value)
}

/// `/^common\/country_tags\/[^/]+\.txt$/u` and its siblings: a file of one folder.
fn text_file_in(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|name| name.len() > 4 && name.ends_with(".txt") && !name.contains('/'))
}

/// `/^countries\/(?:[^/:]+\/)*[^/:]+\.txt$/u`: a text file below `countries/`, no segment holding
/// a colon, and no `.` or `..` segment.
fn country_file_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("countries/") else { return false };
    let segments: Vec<&str> = rest.split('/').collect();
    let last = segments.last().copied().unwrap_or("");
    segments.iter().all(|segment| !segment.is_empty() && !segment.contains(':'))
        && last.len() > 4
        && last.ends_with(".txt")
        && !path.split('/').any(|segment| segment == "." || segment == "..")
}

/// `previewPoliticalPalette`: resolve the generated/active tag binding and its byte RGB colour
/// through the shared parser.
pub fn preview_political_palette(index: &MapIndex, owners: &HashSet<String>) -> PreviewPoliticalPalette {
    let mut parser = PreviewStyleParser::default();
    let mut bindings: HashMap<String, String> = HashMap::new();
    for &position in &index.active {
        let file = index.file(position);
        if !text_file_in(&normalized(&file.relative_path), "common/country_tags/") {
            continue;
        }
        parser.parse(file, |root, text| {
            for entry in root.assignments() {
                let Value::Scalar(value) = &entry.value else { continue };
                if !owners.contains(entry.key.value.as_ref()) || text.get(entry.operator.0 as usize..entry.operator.1 as usize) != Some("=") {
                    continue;
                }
                let path = normalized(&value.value);
                if country_file_path(&path) {
                    bindings.insert(entry.key.value.to_string(), format!("common/{path}"));
                } else {
                    bindings.remove(entry.key.value.as_ref());
                }
            }
        });
    }
    let mut colors = OrderedMap::default();
    let mut sources = OrderedMap::default();
    let mut fallback_tags = Vec::new();
    let mut tags: Vec<&String> = owners.iter().collect();
    tags.sort_by(|left, right| compare_code_units(left, right));
    for tag in tags {
        let file = bindings.get(tag).and_then(|binding| index.active_file(binding)).map(|position| index.file(position));
        let values = file
            .and_then(|file| {
                parser.parse(file, |root, _| {
                    let blocks = child_blocks(root, "color");
                    if blocks.len() == 1 && keyed(root, "color").count() == 1 { colour_numbers(blocks[0]) } else { Vec::new() }
                })
            })
            .unwrap_or_default();
        match file {
            Some(file) if values.len() == 3 && values.iter().all(|&value| is_byte(value)) => {
                colors.set(tag.clone(), [values[0] as u8, values[1] as u8, values[2] as u8]);
                sources.set(tag.clone(), file.display_path.clone());
            }
            _ => {
                let digest = sha256_hex(tag.as_bytes());
                let channel = |offset: usize| 72 + (u8::from_str_radix(&digest[offset..offset + 2], 16).unwrap_or(0) % 144);
                colors.set(tag.clone(), [channel(0), channel(2), channel(4)]);
                fallback_tags.push(tag.clone());
            }
        }
    }
    PreviewPoliticalPalette { colors, sources, fallback_tags }
}

/// The vanilla terrain slots a generated world keeps without installed definitions.
const DEFAULT_TERRAIN_SLOTS: [(u8, &str); 10] =
    [(0, "plains"), (1, "forest"), (17, "hills"), (3, "desert"), (6, "mountain"), (9, "marsh"), (13, "urban"), (14, "lakes"), (15, "ocean"), (21, "jungle")];

/// `previewGraphicalTerrain`: read graphical terrain and city footprints without changing combat
/// province definitions.
pub fn preview_graphical_terrain(index: &MapIndex) -> Result<PreviewGraphicalTerrain, MapError> {
    let mut parser = PreviewStyleParser::default();
    let mut types: HashMap<u8, String> = HashMap::new();
    let mut snow_indices: BTreeSet<u8> = BTreeSet::new();
    let mut source_files: Vec<String> = Vec::new();
    for &position in &index.active {
        let file = index.file(position);
        if !text_file_in(&normalized(&file.relative_path), "common/terrain/") {
            continue;
        }
        let parsed = parser.parse(file, |root, _| {
            for block in child_blocks(root, "terrain") {
                for entry in block.assignments() {
                    let Value::Block(definition) = &entry.value else { continue };
                    let kind = definition.first_scalar("type").map(|scalar| scalar.value.to_string());
                    let colour_blocks = child_blocks(definition, "color");
                    let Some(kind) = kind else { continue };
                    if colour_blocks.len() != 1 {
                        continue;
                    }
                    let values = colour_numbers(colour_blocks[0]);
                    if values.is_empty() || values.iter().any(|&value| !is_byte(value)) {
                        continue;
                    }
                    let snow = definition.first_scalar("perm_snow").is_some_and(|scalar| scalar.value == "yes");
                    for value in values {
                        let palette_index = value as u8;
                        types.insert(palette_index, kind.clone());
                        if snow {
                            snow_indices.insert(palette_index);
                        } else {
                            snow_indices.remove(&palette_index);
                        }
                    }
                }
            }
        });
        if parsed.is_some() {
            source_files.push(file.display_path.clone());
        }
    }
    if source_files.is_empty() {
        for (palette_index, kind) in DEFAULT_TERRAIN_SLOTS {
            types.insert(palette_index, kind.to_string());
        }
    }
    // Generated worlds retain the vanilla mountain/snow-plain slots without installed definitions.
    for palette_index in [16u8, 19] {
        if !types.contains_key(&palette_index) {
            snow_indices.insert(palette_index);
        }
    }
    let mut bitmap = |name: &str| -> Result<Option<BmpImage>, MapError> {
        let Some(raster) = &index.raster else { return Ok(None) };
        let selector = index.selector(name, &format!("{name}.bmp"))?;
        let Some(position) = index.roots.map.iter().find_map(|root| index.active_file(&normalized(&format!("{root}/{selector}")))) else {
            return Ok(None);
        };
        let file = index.file(position);
        Ok(match BmpImage::decode(&file.bytes) {
            Ok(image) if image.bits_per_pixel == 8 && image.width == raster.width() && image.height == raster.height() => {
                source_files.push(file.display_path.clone());
                Some(image)
            }
            _ => None,
        })
    };
    let terrain = bitmap("terrain")?;
    let cities = bitmap("cities")?;
    Ok(PreviewGraphicalTerrain { terrain, cities, types, snow_indices, source_files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SourceRoots;
    use hoi4_core::files::RootKind;

    fn file(path: &str, text: &str) -> ScannedFile {
        let bytes = text.as_bytes().to_vec();
        ScannedFile {
            absolute_path: format!("/synthetic/{path}"),
            display_path: format!("mod:{path}"),
            relative_path: path.to_string(),
            root_kind: RootKind::Mod,
            load_order: 1,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: sha256_hex(&bytes),
            bytes,
            shadowed_by: None,
        }
    }

    fn index(files: Vec<ScannedFile>) -> MapIndex {
        MapIndex::build(files, SourceRoots::default()).unwrap()
    }

    fn owners(tags: &[&str]) -> HashSet<String> {
        tags.iter().map(|tag| tag.to_string()).collect()
    }

    #[test]
    fn a_country_file_gives_the_tag_its_colour_and_other_tags_get_a_stable_fallback() {
        let index = index(vec![
            file("common/country_tags/00_countries.txt", "AAA = \"countries/Aster.txt\"\nBBB = \"countries/Boreal.txt\"\nCCC = \"countries/Missing.txt\""),
            file("common/countries/Aster.txt", "color = { 10 20 30 }"),
            file("common/countries/Boreal.txt", "color = { 10 20 300 }"),
        ]);
        let palette = preview_political_palette(&index, &owners(&["AAA", "BBB", "CCC", "DDD"]));
        assert_eq!(palette.colors.get(&"AAA".to_string()), Some(&[10, 20, 30]));
        assert_eq!(palette.sources.get(&"AAA".to_string()).map(String::as_str), Some("mod:common/countries/Aster.txt"));
        // Out of range, missing and unbound tags use the digest of their name: 72 + byte % 144.
        assert_eq!(palette.fallback_tags, ["BBB", "CCC", "DDD"]);
        for tag in ["BBB", "CCC", "DDD"] {
            let digest = sha256_hex(tag.as_bytes());
            let expected: Vec<u8> = [0usize, 2, 4].iter().map(|&o| 72 + (u8::from_str_radix(&digest[o..o + 2], 16).unwrap() % 144)).collect();
            assert_eq!(palette.colors.get(&tag.to_string()).unwrap().to_vec(), expected, "{tag}");
        }
        assert_eq!(palette.colors.keys().cloned().collect::<Vec<_>>(), ["AAA", "BBB", "CCC", "DDD"]);
    }

    #[test]
    fn a_binding_must_be_a_plain_equals_to_a_countries_path() {
        let index = index(vec![
            file(
                "common/country_tags/00_countries.txt",
                "AAA = \"countries/../Aster.txt\"\nBBB = \"countries/sub/Boreal.txt\"\nCCC < \"countries/Cee.txt\"\nDDD = { x = 1 }",
            ),
            file("common/countries/Aster.txt", "color = { 1 2 3 }"),
            file("common/countries/sub/Boreal.txt", "color = { 4 5 6 }"),
            file("common/countries/Cee.txt", "color = { 7 8 9 }"),
        ]);
        let palette = preview_political_palette(&index, &owners(&["AAA", "BBB", "CCC", "DDD"]));
        assert_eq!(palette.colors.get(&"BBB".to_string()), Some(&[4, 5, 6]));
        assert_eq!(palette.fallback_tags, ["AAA", "CCC", "DDD"]);
    }

    #[test]
    fn a_later_binding_wins_and_a_bad_later_binding_removes_the_earlier_one() {
        let index = index(vec![
            file("common/country_tags/00_a.txt", "AAA = \"countries/One.txt\"\nBBB = \"countries/Bee.txt\""),
            file("common/country_tags/01_b.txt", "AAA = \"countries/Two.txt\"\nBBB = \"elsewhere/Bee.txt\""),
            file("common/countries/One.txt", "color = { 1 1 1 }"),
            file("common/countries/Two.txt", "color = { 2 2 2 }"),
            file("common/countries/Bee.txt", "color = { 3 3 3 }"),
        ]);
        let palette = preview_political_palette(&index, &owners(&["AAA", "BBB"]));
        assert_eq!(palette.colors.get(&"AAA".to_string()), Some(&[2, 2, 2]));
        assert_eq!(palette.fallback_tags, ["BBB"]);
    }

    #[test]
    fn a_colour_block_must_be_the_only_one_and_hold_three_bytes() {
        let index = index(vec![
            file("common/country_tags/00.txt", "AAA = \"countries/A.txt\"\nBBB = \"countries/B.txt\"\nCCC = \"countries/C.txt\"\nDDD = \"countries/D.txt\""),
            file("common/countries/A.txt", "color = { 1 2 3 }\ncolor = { 4 5 6 }"),
            file("common/countries/B.txt", "color = { 1 2 }"),
            file("common/countries/C.txt", "color = { 1 2 x }"),
            file("common/countries/D.txt", "color = { 255 0 0 }"),
        ]);
        let palette = preview_political_palette(&index, &owners(&["AAA", "BBB", "CCC", "DDD"]));
        assert_eq!(palette.fallback_tags, ["AAA", "BBB", "CCC"]);
        assert_eq!(palette.colors.get(&"DDD".to_string()), Some(&[255, 0, 0]));
    }

    #[test]
    fn a_file_with_a_syntax_error_is_not_used() {
        let index = index(vec![file("common/country_tags/00.txt", "AAA = \"countries/A.txt\""), file("common/countries/A.txt", "color = { 1 2 3")]);
        let palette = preview_political_palette(&index, &owners(&["AAA"]));
        assert_eq!(palette.fallback_tags, ["AAA"]);
    }

    #[test]
    fn terrain_definitions_give_types_and_snow() {
        let index = index(vec![file(
            "common/terrain/00_terrain.txt",
            "categories = { plains = { color = { 9 } } }\nterrain = {\n a = { type = plains color = { 0 2 } perm_snow = no }\n b = { type = mountain color = { 5 } perm_snow = yes }\n c = { type = bad color = { 300 } }\n d = { color = { 7 } }\n e = { type = hills color = { 5 } }\n}",
        )]);
        let graphical = preview_graphical_terrain(&index).unwrap();
        assert_eq!(graphical.source_files, ["mod:common/terrain/00_terrain.txt"]);
        assert_eq!(graphical.types.get(&0).map(String::as_str), Some("plains"));
        assert_eq!(graphical.types.get(&2).map(String::as_str), Some("plains"));
        // The later definition of palette index 5 replaces the earlier one and clears its snow.
        assert_eq!(graphical.types.get(&5).map(String::as_str), Some("hills"));
        assert!(graphical.snow_indices.is_subset(&BTreeSet::from([16, 19])));
        assert!(!graphical.types.contains_key(&7));
        assert!(graphical.terrain.is_none() && graphical.cities.is_none());
    }

    #[test]
    fn without_definitions_the_vanilla_slots_apply_and_snow_stays_on_the_unclaimed_slots() {
        let graphical = preview_graphical_terrain(&index(Vec::new())).unwrap();
        assert!(graphical.source_files.is_empty());
        assert_eq!(graphical.types.get(&17).map(String::as_str), Some("hills"));
        assert_eq!(graphical.types.get(&21).map(String::as_str), Some("jungle"));
        assert_eq!(graphical.snow_indices.iter().copied().collect::<Vec<_>>(), [16, 19]);
        // A definition that claims slot 16 keeps it out of the snow slots.
        let claimed = preview_graphical_terrain(&index(vec![file("common/terrain/00.txt", "terrain = { a = { type = hills color = { 16 } } }")])).unwrap();
        assert_eq!(claimed.snow_indices.iter().copied().collect::<Vec<_>>(), [19]);
    }

    #[test]
    fn the_bounds_stop_an_oversized_file() {
        let big = format!("AAA = \"countries/A.txt\"\n# {}\n", "x".repeat(PREVIEW_STYLE_FILE_BYTES));
        let index = index(vec![file("common/country_tags/00.txt", &big), file("common/countries/A.txt", "color = { 1 2 3 }")]);
        let palette = preview_political_palette(&index, &owners(&["AAA"]));
        assert_eq!(palette.fallback_tags, ["AAA"]);
    }
}
