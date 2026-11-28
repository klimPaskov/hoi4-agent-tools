//! Ported from `src/hoi4_agent_tools/map/world-context.ts` (`buildWorldContext`,
//! `WORLD_COUNTRY_TAG_FILE`, `CountryTagCatalog`, `countryTagCatalog`), with the `WorldContext`
//! interface of `src/hoi4_agent_tools/map/world.ts`.
//!
//! `MapWorkspaceIndex.sourceFiles` is `MapIndex::files` (every scanned file, in the order given),
//! `activeFiles.all` is `MapIndex::active` and `activeFiles.byRelativePath` is
//! `MapIndex::active_file`. Each convention file is parsed here, as `parseClausewitz` does in the
//! TS, rather than read from `MapIndex::documents`, which holds only the index's own text files.

use std::collections::HashSet;

use hoi4_core::canonical::compare_code_units;
use hoi4_core::diagnostics::has_blocking;
use hoi4_core::files::ScannedFile;
use hoi4_engine::symbol_index::reader::{Block, Entry, Value};
use serde_json::json;

use super::classify::{TerrainContext, TerrainEntry};
use crate::model::{MapError, MapIndex, OrderedMap, normalized_path};
use crate::parse::bmp::{BmpImage, Rgb};
use crate::parse::script::{assignments, with_script};

/// `WorldContext.palettes`: the palettes of the installed 8-bit bitmaps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Palettes {
    pub terrain: Option<Vec<Rgb>>,
    pub rivers: Option<Vec<Rgb>>,
    pub trees: Option<Vec<Rgb>>,
    pub cities: Option<Vec<Rgb>>,
}

/// One entry of `WorldContext.unrenderedTerrain`.
#[derive(Clone, Debug, PartialEq)]
pub struct UnrenderedTerrain {
    pub name: String,
    pub index: f64,
    /// `type`.
    pub kind: String,
    pub reason: String,
}

/// `WorldContext`: the conventions of the installed sources a generated world follows.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldContext {
    pub palettes: Palettes,
    /// Graphical terrain palette index for each provincial terrain type, as the TS `Map`'s
    /// entries sorted by name (code units).
    pub terrain_index: Option<Vec<(String, f64)>>,
    /// The TS `Set`, as its members in insertion order, which is sorted by code units.
    pub state_categories: Option<Vec<String>>,
    /// Every graphical terrain entry of the active `common/terrain` files, by index.
    pub terrain_entries: Option<Vec<TerrainEntry>>,
    /// Entries never chosen because the engine draws no atlas tile for them (`texture = 255`).
    pub unrendered_terrain: Option<Vec<UnrenderedTerrain>>,
    /// Existing identifiers remain declared for shared portrait and script references.
    pub continent_keys: Option<Vec<String>>,
    pub inherited_country_tags: Option<Vec<String>>,
    pub map_root: String,
    pub states_root: String,
    pub localisation_root: String,
}

impl WorldContext {
    /// The parts the terrain pass reads.
    pub fn terrain_context(&self) -> TerrainContext<'_> {
        TerrainContext { terrain_index: self.terrain_index.as_deref(), terrain_entries: self.terrain_entries.as_deref() }
    }
}

fn invalid(file: &ScannedFile, message: impl Into<String>) -> MapError {
    MapError::new("MAP_WORLD_CONTEXT_INVALID", message, json!({ "file": file.display_path }))
}

/// `documentFor`: parses a convention file and refuses blocking syntax findings, then hands its
/// root to `f`.
fn with_document<R>(file: &ScannedFile, f: impl FnOnce(&Block) -> Result<R, MapError>) -> Result<R, MapError> {
    with_script(&file.bytes, &file.display_path, |script| {
        if has_blocking(&script.diagnostics()) {
            return Err(invalid(file, "Installed world conventions contain malformed Clausewitz syntax."));
        }
        f(script.root())
    })
}

/// `/^[a-zA-Z_][a-zA-Z0-9_]*$/u`.
fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `/^[A-Z][A-Z0-9]{2}$/u`.
fn is_country_tag(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 3 && bytes[0].is_ascii_uppercase() && bytes[1..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// `/^\d+$/u`: ASCII digits only, as `\d` is under the `u` flag.
fn is_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// `/^terrain_\d+$/u`.
fn is_numbered_terrain(value: &str) -> bool {
    value.strip_prefix("terrain_").is_some_and(is_digits)
}

/// `/^<directory>\/[^/]+\.txt$/u` on a normalized path.
fn is_txt_in(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_suffix(".txt"))
        .is_some_and(|stem| !stem.is_empty() && !stem.contains('/'))
}

/// `Number(value)` of a string of ASCII digits.
fn digits_number(value: &str) -> f64 {
    value.parse::<f64>().unwrap_or(f64::NAN)
}

/// `Number.isSafeInteger`.
fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// `[...set].sort(compareCodeUnits)` of the members collected in `values`.
fn sorted_unique(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut unique: Vec<String> = values.into_iter().filter(|v| seen.insert(v.clone())).collect();
    unique.sort_by(|a, b| compare_code_units(a, b));
    unique
}

/// The active files whose normalized path passes `matches`, sorted by normalized path.
fn active_sorted(base: &MapIndex, matches: impl Fn(&str) -> bool) -> Vec<&ScannedFile> {
    let mut files: Vec<&ScannedFile> = base.active.iter().map(|&i| base.file(i)).filter(|f| matches(&normalized_path(&f.relative_path))).collect();
    files.sort_by(|a, b| compare_code_units(&normalized_path(&a.relative_path), &normalized_path(&b.relative_path)));
    files
}

const BITMAPS: [(&str, usize); 4] = [("terrain", 22), ("rivers", 256), ("trees", 30), ("cities", 16)];

/// A representative candidate of one terrain category in one file.
#[derive(Clone, Copy)]
struct Candidate {
    index: f64,
    rank: u32,
}

/// Build conventions exclusively from authorized, already-scanned active sources. Missing
/// conventions retain the generator's defaults; present but invalid conventions are refused.
/// Source bitmap bytes and script files are never modified or copied into generated mod files.
pub fn build_world_context(base: &MapIndex) -> Result<WorldContext, MapError> {
    let mut context = WorldContext {
        palettes: Palettes::default(),
        map_root: base.roots.map.first().cloned().unwrap_or_else(|| "map".into()),
        states_root: base.roots.states.first().cloned().unwrap_or_else(|| "history/states".into()),
        localisation_root: base.roots.localisation.first().cloned().unwrap_or_else(|| "localisation".into()),
        terrain_index: None,
        state_categories: None,
        terrain_entries: None,
        unrendered_terrain: None,
        continent_keys: None,
        inherited_country_tags: None,
    };

    let mut continent_keys = Vec::new();
    for file in base.files.iter().filter(|file| {
        let path = normalized_path(&file.relative_path);
        base.roots.map.iter().any(|root| path == normalized_path(&format!("{root}/continent.txt")))
    }) {
        with_document(file, |root| {
            for block in root.child_blocks("continents") {
                for entry in &block.entries {
                    match entry {
                        Entry::Scalar(scalar) if is_identifier(&scalar.value) => continent_keys.push(scalar.value.to_string()),
                        _ => return Err(invalid(file, "Continent identifiers must be simple scalar keys.")),
                    }
                }
            }
            Ok(())
        })?;
    }
    if !continent_keys.is_empty() {
        context.continent_keys = Some(sorted_unique(continent_keys));
    }

    let mut inherited = Vec::new();
    for file in base.active.iter().map(|&i| base.file(i)).filter(|f| is_txt_in(&normalized_path(&f.relative_path), "common/country_tags")) {
        with_document(file, |root| {
            for entry in root.assignments() {
                if is_country_tag(&entry.key.value) && matches!(entry.value, Value::Scalar(_)) {
                    inherited.push(entry.key.value.to_string());
                }
            }
            Ok(())
        })?;
    }
    if !inherited.is_empty() {
        context.inherited_country_tags = Some(sorted_unique(inherited));
    }

    for (name, minimum_entries) in BITMAPS {
        let Some(file) = base.roots.map.iter().find_map(|root| base.active_file(&format!("{root}/{name}.bmp"))).map(|i| base.file(i)) else {
            continue;
        };
        let bitmap = BmpImage::decode(&file.bytes).map_err(|_| invalid(file, format!("The installed {name} bitmap is malformed or unsupported.")))?;
        if bitmap.bits_per_pixel != 8 || bitmap.palette.len() < minimum_entries {
            return Err(invalid(file, format!("The installed {name} bitmap requires an 8-bit palette with at least {minimum_entries} entries.")));
        }
        let palette = Some(bitmap.palette.clone());
        match name {
            "terrain" => context.palettes.terrain = palette,
            "rivers" => context.palettes.rivers = palette,
            "trees" => context.palettes.trees = palette,
            _ => context.palettes.cities = palette,
        }
    }

    let terrain_files = active_sorted(base, |path| is_txt_in(path, "common/terrain"));
    let mut terrain_index: OrderedMap<String, f64> = OrderedMap::default();
    let mut unrendered: Vec<UnrenderedTerrain> = Vec::new();
    let mut entries: Vec<TerrainEntry> = Vec::new();
    let terrain_palette_len = context.palettes.terrain.as_ref().map(Vec::len);
    for file in terrain_files {
        let mut candidates: OrderedMap<String, Candidate> = OrderedMap::default();
        with_document(file, |root| {
            let terrain: Vec<_> = assignments(root, "terrain").collect();
            if terrain.iter().any(|section| !matches!(section.value, Value::Block(_))) {
                return Err(invalid(file, "Graphical terrain sections must be blocks."));
            }
            for section in &terrain {
                let Value::Block(block) = &section.value else { continue };
                if block.entries.iter().any(|entry| !matches!(entry, Entry::Assignment(_))) {
                    return Err(invalid(file, "Graphical terrain sections require named entries."));
                }
                for entry in block.assignments() {
                    let Value::Block(value) = &entry.value else {
                        return Err(invalid(file, "Graphical terrain entries must be blocks."));
                    };
                    let kind = value.first_scalar("type").map(|s| s.value.to_string());
                    let colors: Vec<&Block> = value.child_blocks("color").collect();
                    let kind = match kind {
                        Some(kind)
                            if !kind.is_empty()
                                && assignments(value, "type").count() == 1
                                && assignments(value, "color").count() == 1
                                && colors.len() == 1
                                && !colors[0].entries.is_empty() =>
                        {
                            kind
                        }
                        _ => return Err(invalid(file, "Graphical terrain requires a type and a nonempty color-index block.")),
                    };
                    let mut index = 256.0_f64;
                    for color in &colors[0].entries {
                        let Entry::Scalar(color) = color else {
                            return Err(invalid(file, "Graphical terrain colors must be integer palette indices."));
                        };
                        if !is_digits(&color.value) {
                            return Err(invalid(file, "Graphical terrain colors must be integer palette indices."));
                        }
                        let number = digits_number(&color.value);
                        if !is_safe_integer(number) || number > 255.0 {
                            return Err(invalid(file, "Graphical terrain palette indices must be between 0 and 255."));
                        }
                        if terrain_palette_len.is_some_and(|len| number >= len as f64) {
                            return Err(invalid(file, "Graphical terrain refers to a missing terrain palette entry."));
                        }
                        index = index.min(number);
                    }
                    let name = entry.key.value.to_string();
                    let texture_value = value.first_scalar("texture").map(|s| s.value.to_string());
                    let perm_snow = value.first_scalar("perm_snow").is_some_and(|s| s.value == "yes");
                    entries.push(TerrainEntry {
                        name: name.clone(),
                        index,
                        kind: kind.clone(),
                        texture: texture_value.as_deref().filter(|t| is_digits(t)).map(digits_number),
                        perm_snow,
                    });
                    // Texture 255 names no atlas tile: the engine draws nothing useful for that
                    // index, so it is never chosen to represent a category (the base game's
                    // `lakes` entry is one).
                    if texture_value.as_deref() == Some("255") {
                        unrendered.push(UnrenderedTerrain { name, index, kind, reason: "texture = 255 selects no atlas tile".into() });
                        continue;
                    }
                    // Prefer ordinary category variants over cross-category names or permanent
                    // snow. Within an equal rank, the lowest declared index is the stable
                    // representative.
                    let mut rank = if name == kind {
                        0
                    } else if name.starts_with(&format!("{kind}_")) || is_numbered_terrain(&name) {
                        1
                    } else {
                        2
                    };
                    if perm_snow {
                        rank += 4;
                    }
                    let replace = match candidates.get(&kind) {
                        None => true,
                        Some(previous) => rank < previous.rank || (rank == previous.rank && index < previous.index),
                    };
                    if replace {
                        candidates.set(kind, Candidate { index, rank });
                    }
                }
            }
            Ok(())
        })?;
        // Later active filenames replace an earlier file's representative for that category.
        for (kind, candidate) in candidates.iter() {
            terrain_index.set(kind.clone(), candidate.index);
        }
    }
    if !entries.is_empty() {
        entries.sort_by(|a, b| a.index.total_cmp(&b.index).then_with(|| compare_code_units(&a.name, &b.name)));
        context.terrain_entries = Some(entries);
    }
    let gaps: Vec<UnrenderedTerrain> = unrendered.into_iter().filter(|entry| !terrain_index.contains(&entry.kind)).collect();
    if !gaps.is_empty() {
        context.unrendered_terrain = Some(gaps);
    }
    if !terrain_index.is_empty() {
        let mut sorted: Vec<(String, f64)> = terrain_index.iter().map(|(k, &v)| (k.clone(), v)).collect();
        sorted.sort_by(|a, b| compare_code_units(&a.0, &b.0));
        context.terrain_index = Some(sorted);
    }

    let category_files = active_sorted(base, |path| is_txt_in(path, "common/state_category"));
    if !category_files.is_empty() {
        let mut categories = Vec::new();
        for &file in &category_files {
            with_document(file, |root| {
                let blocks: Vec<&Block> = root.child_blocks("state_categories").collect();
                if blocks.is_empty() {
                    return Err(invalid(file, "State category conventions require a state_categories block."));
                }
                for block in blocks {
                    if block.entries.iter().any(|entry| !matches!(entry, Entry::Assignment(_))) {
                        return Err(invalid(file, "State category conventions require named entries."));
                    }
                    for entry in block.assignments() {
                        if !matches!(entry.value, Value::Block(_)) {
                            return Err(invalid(file, "State category definitions must be blocks."));
                        }
                        categories.push(entry.key.value.to_string());
                    }
                }
                Ok(())
            })?;
        }
        if categories.is_empty() {
            return Err(invalid(category_files[0], "Installed state category conventions define no categories."));
        }
        context.state_categories = Some(sorted_unique(categories));
    }
    Ok(context)
}

/// The tag file a generated world writes for the countries it creates.
pub const WORLD_COUNTRY_TAG_FILE: &str = "common/country_tags/zz_world_countries.txt";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CountryTagCatalog {
    /// Tags declared by active tag files other than the world's own, sorted.
    pub r#static: Vec<String>,
    /// Tags declared by active tag files marked `dynamic_tags = yes`, sorted.
    pub dynamic: Vec<String>,
}

/// Country tags the active sources declare, apart from those of a previously generated world.
pub fn country_tag_catalog(base: &MapIndex) -> Result<CountryTagCatalog, MapError> {
    let mut declared = Vec::new();
    let mut dynamic = Vec::new();
    for file in base.active.iter().map(|&i| base.file(i)) {
        let name = normalized_path(&file.relative_path);
        if !is_txt_in(&name, "common/country_tags") || name == WORLD_COUNTRY_TAG_FILE {
            continue;
        }
        with_document(file, |root| {
            let is_dynamic = root.assignments().any(|entry| entry.key.value == "dynamic_tags" && matches!(&entry.value, Value::Scalar(s) if s.value == "yes"));
            for entry in root.assignments() {
                if is_country_tag(&entry.key.value) && matches!(entry.value, Value::Scalar(_)) {
                    (if is_dynamic { &mut dynamic } else { &mut declared }).push(entry.key.value.to_string());
                }
            }
            Ok(())
        })?;
    }
    let declared = sorted_unique(declared);
    let declared_set: HashSet<&String> = declared.iter().collect();
    let dynamic = sorted_unique(dynamic).into_iter().filter(|tag| !declared_set.contains(tag)).collect();
    Ok(CountryTagCatalog { r#static: declared, dynamic })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SourceRoots;
    use crate::parse::bmp::encode_bmp;
    use hoi4_core::files::RootKind;

    fn file(relative: &str, load_order: u32, bytes: &[u8]) -> ScannedFile {
        ScannedFile {
            absolute_path: String::new(),
            display_path: format!("mod{load_order}:{relative}"),
            relative_path: relative.to_string(),
            root_kind: RootKind::Mod,
            load_order,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: hoi4_core::canonical::sha256_hex(bytes),
            bytes: bytes.to_vec(),
            shadowed_by: None,
        }
    }

    fn index(files: Vec<ScannedFile>) -> MapIndex {
        MapIndex::build(files, SourceRoots::default()).unwrap()
    }

    fn palette(len: usize) -> Vec<Rgb> {
        (0..len).map(|i| Rgb { r: i as u8, g: 1, b: 2 }).collect()
    }

    #[test]
    fn empty_sources_keep_the_defaults() {
        let context = build_world_context(&index(vec![])).unwrap();
        assert_eq!(context.map_root, "map");
        assert_eq!(context.states_root, "history/states");
        assert_eq!(context.localisation_root, "localisation");
        assert_eq!(context.palettes, Palettes::default());
        assert!(context.terrain_index.is_none() && context.terrain_entries.is_none() && context.state_categories.is_none());
        assert!(context.continent_keys.is_none() && context.inherited_country_tags.is_none() && context.unrendered_terrain.is_none());
    }

    #[test]
    fn terrain_conventions_choose_representatives_and_sort() {
        let a = b"categories = { plains = { } }\nterrain = {\n  forest_2 = { type = forest color = { 9 4 } }\n  forest = { type = forest color = { 7 } texture = 3 }\n  lakes = { type = lakes color = { 15 } texture = 255 }\n  snowy = { type = plains color = { 1 } perm_snow = yes }\n  plains = { type = plains color = { 0 } }\n}\n";
        let b = b"terrain = { terrain_8 = { type = forest color = { 2 } } }\n";
        let terrain_bmp = encode_bmp(2, 2, 8, &palette(22), |_, _| [0, 0, 0]);
        let context = build_world_context(&index(vec![
            file("common/terrain/00_graphical.txt", 1, a),
            file("common/terrain/01_more.txt", 1, b),
            file("map/terrain.bmp", 1, &terrain_bmp),
        ]))
        .unwrap();
        assert_eq!(context.palettes.terrain.as_deref(), Some(palette(22).as_slice()));
        // 01_more.txt replaces forest's representative; plains keeps its rank-0 entry.
        assert_eq!(context.terrain_index, Some(vec![("forest".into(), 2.0), ("plains".into(), 0.0)]));
        let names: Vec<(&str, f64)> = context.terrain_entries.as_ref().unwrap().iter().map(|e| (e.name.as_str(), e.index)).collect();
        assert_eq!(names, vec![("plains", 0.0), ("snowy", 1.0), ("terrain_8", 2.0), ("forest_2", 4.0), ("forest", 7.0), ("lakes", 15.0)]);
        let forest = context.terrain_entries.as_ref().unwrap().iter().find(|e| e.name == "forest").unwrap();
        assert_eq!(forest.texture, Some(3.0));
        assert!(context.terrain_entries.as_ref().unwrap().iter().find(|e| e.name == "snowy").unwrap().perm_snow);
        assert_eq!(
            context.unrendered_terrain,
            Some(vec![UnrenderedTerrain { name: "lakes".into(), index: 15.0, kind: "lakes".into(), reason: "texture = 255 selects no atlas tile".into() }])
        );
        let terrain = context.terrain_context();
        assert_eq!(terrain.terrain_index.map(<[_]>::len), Some(2));
    }

    #[test]
    fn invalid_terrain_conventions_are_refused() {
        let cases: [(&[u8], &str); 6] = [
            (b"terrain = yes\n", "Graphical terrain sections must be blocks."),
            (b"terrain = { loose }\n", "Graphical terrain sections require named entries."),
            (b"terrain = { a = 1 }\n", "Graphical terrain entries must be blocks."),
            (b"terrain = { a = { type = x } }\n", "Graphical terrain requires a type and a nonempty color-index block."),
            (b"terrain = { a = { type = x color = { -1 } } }\n", "Graphical terrain colors must be integer palette indices."),
            (b"terrain = { a = { type = x color = { 256 } } }\n", "Graphical terrain palette indices must be between 0 and 255."),
        ];
        for (source, message) in cases {
            let error = build_world_context(&index(vec![file("common/terrain/a.txt", 1, source)])).unwrap_err();
            assert_eq!((error.code.as_str(), error.message.as_str()), ("MAP_WORLD_CONTEXT_INVALID", message));
            assert_eq!(error.details, json!({ "file": "mod1:common/terrain/a.txt" }));
        }
        let terrain_bmp = encode_bmp(1, 1, 8, &palette(22), |_, _| [0, 0, 0]);
        let error = build_world_context(&index(vec![
            file("common/terrain/a.txt", 1, b"terrain = { a = { type = x color = { 30 } } }\n"),
            file("map/terrain.bmp", 1, &terrain_bmp),
        ]))
        .unwrap_err();
        assert_eq!(error.message, "Graphical terrain refers to a missing terrain palette entry.");
        let error = build_world_context(&index(vec![file("common/terrain/a.txt", 1, b"terrain = { a = { \n")])).unwrap_err();
        assert_eq!(error.message, "Installed world conventions contain malformed Clausewitz syntax.");
    }

    #[test]
    fn bitmaps_are_checked() {
        let small = encode_bmp(1, 1, 8, &palette(10), |_, _| [0, 0, 0]);
        let error = build_world_context(&index(vec![file("map/trees.bmp", 1, &small)])).unwrap_err();
        assert_eq!(error.message, "The installed trees bitmap requires an 8-bit palette with at least 30 entries.");
        let error = build_world_context(&index(vec![file("map/cities.bmp", 1, b"not a bitmap")])).unwrap_err();
        assert_eq!(error.message, "The installed cities bitmap is malformed or unsupported.");
        let rgb = encode_bmp(1, 1, 24, &[], |_, _| [0, 0, 0]);
        let error = build_world_context(&index(vec![file("map/rivers.bmp", 1, &rgb)])).unwrap_err();
        assert_eq!(error.message, "The installed rivers bitmap requires an 8-bit palette with at least 256 entries.");
    }

    #[test]
    fn continents_tags_and_categories() {
        let context = build_world_context(&index(vec![
            file("map/continent.txt", 1, b"continents = { europe asia _x }\n"),
            file("map/continent.txt", 2, b"continents = { europe africa }\n"),
            file("common/country_tags/00_countries.txt", 1, b"GER = \"countries/Germany.txt\"\nENG = x\nlower = y\nAB1 = { }\n"),
            file("common/state_category/b.txt", 1, b"state_categories = { town = { } city = { } }\n"),
            file("common/state_category/a.txt", 1, b"state_categories = { city = { } wasteland = { } }\n"),
        ]))
        .unwrap();
        // Every continent file of the map roots counts, the shadowed one included.
        assert_eq!(context.continent_keys, Some(vec!["_x".into(), "africa".into(), "asia".into(), "europe".into()]));
        assert_eq!(context.inherited_country_tags, Some(vec!["ENG".into(), "GER".into()]));
        assert_eq!(context.state_categories, Some(vec!["city".into(), "town".into(), "wasteland".into()]));

        let error = build_world_context(&index(vec![file("map/continent.txt", 1, b"continents = { 1abc }\n")])).unwrap_err();
        assert_eq!(error.message, "Continent identifiers must be simple scalar keys.");
        let error = build_world_context(&index(vec![file("common/state_category/a.txt", 1, b"other = { }\n")])).unwrap_err();
        assert_eq!(error.message, "State category conventions require a state_categories block.");
        let error = build_world_context(&index(vec![file("common/state_category/a.txt", 1, b"state_categories = { }\n")])).unwrap_err();
        assert_eq!(error.message, "Installed state category conventions define no categories.");
        let error = build_world_context(&index(vec![file("common/state_category/a.txt", 1, b"state_categories = { a = 1 }\n")])).unwrap_err();
        assert_eq!(error.message, "State category definitions must be blocks.");
    }

    #[test]
    fn catalog_separates_static_and_dynamic_tags() {
        let catalog = country_tag_catalog(&index(vec![
            file("common/country_tags/00_countries.txt", 1, b"GER = a\nSOV = b\n"),
            file("common/country_tags/01_dynamic.txt", 1, b"dynamic_tags = yes\nD01 = x\nGER = y\n"),
            file(WORLD_COUNTRY_TAG_FILE, 1, b"WWW = z\n"),
            file("common/country_tags/sub/02.txt", 1, b"SUB = z\n"),
        ]))
        .unwrap();
        assert_eq!(catalog, CountryTagCatalog { r#static: vec!["GER".into(), "SOV".into()], dynamic: vec!["D01".into()] });
    }

    #[test]
    fn path_patterns_match_the_regexes() {
        assert!(is_txt_in("common/terrain/a.txt", "common/terrain"));
        assert!(!is_txt_in("common/terrain/.txt", "common/terrain"));
        assert!(!is_txt_in("common/terrain/x/a.txt", "common/terrain"));
        assert!(!is_txt_in("common/terrainx/a.txt", "common/terrain"));
        assert!(is_identifier("_a1") && !is_identifier("1a") && !is_identifier(""));
        assert!(is_country_tag("A01") && !is_country_tag("a01") && !is_country_tag("AB"));
        assert!(is_numbered_terrain("terrain_12") && !is_numbered_terrain("terrain_"));
    }
}
