//! The border quality input of a scanned map, the measurement scope and the inline summary.
//!
//! Ported from `src/hoi4_agent_tools/map/border-quality-input.ts`, commit `b55a8aad`.

use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use serde::Serialize;
use serde_json::{Value, json};

use super::border::{
    BorderFeaturePlanes, BorderLayerInput, BorderPlane, BorderQualityInput, BorderQualityOptions, BorderQualityReport, BorderQualityResult, BorderTerrainPlane, KIND_LAKE, KIND_LAND, KIND_SEA,
    KIND_UNKNOWN, LabelNames, measure_border_naturalness,
};
use crate::model::{MapError, MapIndex, normalized_path};
use crate::parse::bmp::BmpImage;
use crate::parse::script::{assignments, with_script};

/// Terrain types whose boundaries count as natural lines when the terrain bitmap changes class.
pub const BORDER_OBSTACLE_TERRAIN_TYPES: [&str; 4] = ["mountain", "forest", "jungle", "marsh"];

/// `BorderQualityIndexInput::skipped`: an input that could not be used, with the reason, for
/// example a bitmap of the wrong size.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SkippedInput {
    pub input: String,
    pub reason: String,
}

impl SkippedInput {
    fn new(input: &str, reason: impl Into<String>) -> Self {
        Self { input: input.to_string(), reason: reason.into() }
    }
}

pub struct BorderQualityIndexInput<'a> {
    pub input: BorderQualityInput<'a>,
    pub skipped: Vec<SkippedInput>,
}

/// A pixel box of a scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PixelBox {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// Where a border quality measurement looks: the provinces of the states these countries own or
/// of these states (either list adds provinces), cut to a pixel box. Every part is optional; an
/// empty scope measures the whole map.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BorderQualityScope {
    pub owners: Option<Vec<String>>,
    pub state_ids: Option<Vec<i64>>,
    pub box_: Option<PixelBox>,
}

/// `borderQualityScopeSchema`, read from the request value.
pub fn border_quality_scope_from_value(value: &Value) -> BorderQualityScope {
    let owners = value["owners"].as_array().map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect());
    let state_ids = value["stateIds"].as_array().map(|items| items.iter().filter_map(Value::as_i64).collect());
    let box_ = value.get("box").filter(|b| b.is_object()).map(|b| PixelBox {
        x: b["x"].as_i64().unwrap_or(0),
        y: b["y"].as_i64().unwrap_or(0),
        width: b["width"].as_i64().unwrap_or(0),
        height: b["height"].as_i64().unwrap_or(0),
    });
    BorderQualityScope { owners, state_ids, box_ }
}

/// `borderQualityScopeIsEmpty`.
pub fn border_quality_scope_is_empty(scope: Option<&BorderQualityScope>) -> bool {
    match scope {
        None => true,
        Some(scope) => scope.owners.as_ref().is_none_or(Vec::is_empty) && scope.state_ids.as_ref().is_none_or(Vec::is_empty) && scope.box_.is_none(),
    }
}

fn raster_missing() -> MapError {
    MapError::plain("MAP_BORDER_QUALITY_RASTER_MISSING", "Border naturalness needs a valid province bitmap and definitions")
}

/// `borderQualityScopeMask`: the pixel mask of a scope over the province raster, refused when it
/// selects no pixel.
pub fn border_quality_scope_mask(index: &MapIndex, scope: &BorderQualityScope) -> Result<Vec<u8>, MapError> {
    let raster = index.raster.as_ref().ok_or_else(raster_missing)?;
    let (width, height) = (raster.width() as i64, raster.height() as i64);
    let province_ids = &raster.inner.province_ids;
    let by_province: Option<Vec<u8>> = if scope.owners.as_ref().is_some_and(|o| !o.is_empty()) || scope.state_ids.as_ref().is_some_and(|s| !s.is_empty()) {
        let highest = index.definitions.iter().fold(0i64, |highest, definition| highest.max(definition.id));
        let mut selected = vec![0u8; highest as usize + 1];
        let owners: HashSet<&str> = scope.owners.iter().flatten().map(String::as_str).collect();
        let state_ids: HashSet<i64> = scope.state_ids.iter().flatten().copied().collect();
        for state in &index.states {
            if state_ids.contains(&state.id) || state.owner.as_deref().is_some_and(|owner| owners.contains(owner)) {
                for &province in &state.provinces {
                    if province >= 0 && (province as usize) < selected.len() {
                        selected[province as usize] = 1;
                    }
                }
            }
        }
        Some(selected)
    } else {
        None
    };
    let (x0, y0, x1, y1) = match &scope.box_ {
        None => (0, 0, width, height),
        Some(b) => (b.x.max(0), b.y.max(0), width.min(b.x + b.width), height.min(b.y + b.height)),
    };
    let mut mask = vec![0u8; (width * height) as usize];
    let mut pixels = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let pixel = (y * width + x) as usize;
            let id = province_ids[pixel];
            if let Some(selected) = &by_province
                && (id < 0 || selected.get(id as usize) != Some(&1))
            {
                continue;
            }
            mask[pixel] = 1;
            pixels += 1;
        }
    }
    if pixels == 0 {
        let mut details = serde_json::Map::new();
        if let Some(owners) = &scope.owners {
            details.insert("owners".into(), json!(owners.iter().take(20).collect::<Vec<_>>()));
        }
        if let Some(ids) = &scope.state_ids {
            details.insert("stateIds".into(), json!(ids.iter().take(20).collect::<Vec<_>>()));
        }
        if let Some(b) = &scope.box_ {
            details.insert("box".into(), json!(b));
        }
        return Err(MapError::new(
            "MAP_BORDER_QUALITY_SCOPE_EMPTY",
            "The border quality scope selects no pixel of the province map: check its owners, stateIds and box",
            Value::Object(details),
        ));
    }
    Ok(mask)
}

/// A bitmap plane of the index, or the reason it was left out.
fn plane_from_file<'a>(index: &'a MapIndex, name: &str, file: Option<usize>, skipped: &mut Vec<SkippedInput>) -> Option<BorderPlane<'a>> {
    let file = &index.files[file?];
    let raster = index.raster.as_ref()?;
    let Ok(image) = BmpImage::decode(&file.bytes) else {
        skipped.push(SkippedInput::new(name, "The bitmap is malformed or unsupported"));
        return None;
    };
    if image.bits_per_pixel != 8 {
        skipped.push(SkippedInput::new(name, "The bitmap is not 8-bit indexed"));
        return None;
    }
    if image.width != raster.width() || image.height != raster.height() {
        skipped.push(SkippedInput::new(name, format!("The bitmap is {}x{}, not the province map size", image.width, image.height)));
        return None;
    }
    BorderPlane::from_bmp(image).ok()
}

/// `terrainClassTable`: the class of each terrain bitmap index from the active `common/terrain`
/// graphical entries. An obstacle terrain type gets its own class, water is ignored, everything
/// else is open ground.
pub fn terrain_class_table(index: &MapIndex) -> Vec<u8> {
    let mut classes = vec![0u8; 256];
    let mut files: Vec<(String, usize)> = index
        .active
        .iter()
        .filter_map(|&f| {
            let path = normalized_path(&index.files[f].relative_path);
            let rest = path.strip_prefix("common/terrain/")?;
            (rest.len() > 4 && !rest.contains('/') && rest.ends_with(".txt")).then_some((path, f))
        })
        .collect();
    files.sort_by(|a, b| compare_code_units(&a.0, &b.0));
    let mut type_of_index: HashMap<usize, String> = HashMap::new();
    for (_, f) in files {
        let file = &index.files[f];
        with_script(&file.bytes, &file.display_path, |script| {
            for section in assignments(script.root(), "terrain") {
                let hoi4_engine::symbol_index::reader::Value::Block(block) = &section.value else { continue };
                for entry in block.assignments() {
                    let hoi4_engine::symbol_index::reader::Value::Block(inner) = &entry.value else { continue };
                    let Some(kind) = inner.first_scalar("type").map(|s| s.value.to_string()) else { continue };
                    for color in inner.child_blocks("color") {
                        for value in color.scalars() {
                            let text = value.value.as_ref();
                            if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
                                let palette_index = text.parse::<f64>().unwrap_or(f64::INFINITY);
                                if palette_index < 256.0 {
                                    type_of_index.insert(palette_index as usize, kind.clone());
                                }
                            }
                        }
                    }
                }
            }
        });
    }
    for (palette_index, kind) in &type_of_index {
        let obstacle = BORDER_OBSTACLE_TERRAIN_TYPES.iter().position(|t| t == kind);
        classes[*palette_index] = match obstacle {
            Some(position) => position as u8 + 1,
            None => {
                let water = index.terrain_categories.as_ref().and_then(|c| c.get(kind)).is_some_and(|c| c.water);
                if water { 255 } else { 0 }
            }
        };
    }
    classes
}

/// `labelsFor`: a label per province id for the land provinces, -1 for the rest.
fn labels_for(kinds: &[u8], label: impl Fn(usize) -> i32) -> Vec<i32> {
    (0..kinds.len()).map(|id| if kinds[id] == KIND_LAND { label(id) } else { -1 }).collect()
}

/// `borderQualityInputFromIndex`: the border quality input of a scanned map: the province
/// raster, province kinds, the province, state, strategic-region and country groupings the
/// workspace defines, and the height, river and terrain bitmaps when they are present and the
/// size of the province map.
pub fn border_quality_input_from_index<'a>(index: &'a MapIndex, scope: Option<&BorderQualityScope>) -> Result<BorderQualityIndexInput<'a>, MapError> {
    let raster = index.raster.as_ref().ok_or_else(raster_missing)?;
    let mut skipped = Vec::new();
    let highest = index.definitions.iter().fold(0i64, |highest, definition| highest.max(definition.id));
    let mut kinds = vec![KIND_UNKNOWN; highest as usize + 1];
    for definition in &index.definitions {
        if definition.id < 0 {
            continue;
        }
        kinds[definition.id as usize] = match definition.kind.as_str() {
            "land" => KIND_LAND,
            "sea" => KIND_SEA,
            "lake" => KIND_LAKE,
            _ => KIND_UNKNOWN,
        };
    }
    kinds[0] = KIND_UNKNOWN;
    let mut layers = vec![BorderLayerInput { name: "province".into(), labels: labels_for(&kinds, |id| id as i32), names: LabelNames::Number }];
    let state_labels = labels_for(&kinds, |id| {
        let states = index.states_of(id as i64);
        if states.len() == 1 { index.states[states[0]].id as i32 } else { -1 }
    });
    if state_labels.iter().any(|&l| l >= 0) {
        layers.push(BorderLayerInput { name: "state".into(), labels: state_labels, names: LabelNames::Number });
    }
    let mut regions_of: HashMap<i64, Vec<usize>> = HashMap::new();
    for (at, region) in index.regions.iter().enumerate() {
        for &province in &region.provinces {
            regions_of.entry(province).or_default().push(at);
        }
    }
    let region_labels = labels_for(&kinds, |id| match regions_of.get(&(id as i64)) {
        Some(regions) if regions.len() == 1 => index.regions[regions[0]].id as i32,
        _ => -1,
    });
    if region_labels.iter().any(|&l| l >= 0) {
        layers.push(BorderLayerInput { name: "region".into(), labels: region_labels, names: LabelNames::Number });
    }
    let owners: Vec<String> = {
        let unique: BTreeSet<String> = index.states.iter().filter_map(|s| s.owner.clone()).collect();
        let mut owners: Vec<String> = unique.into_iter().collect();
        owners.sort_by(|a, b| compare_code_units(a, b));
        owners
    };
    let owner_index: HashMap<&str, usize> = owners.iter().enumerate().map(|(at, tag)| (tag.as_str(), at)).collect();
    let country_labels = labels_for(&kinds, |id| {
        let states = index.states_of(id as i64);
        let owner = if states.len() == 1 { index.states[states[0]].owner.as_deref() } else { None };
        owner.and_then(|o| owner_index.get(o)).map_or(-1, |&at| at as i32)
    });
    if country_labels.iter().any(|&l| l >= 0) {
        layers.push(BorderLayerInput { name: "country".into(), labels: country_labels, names: LabelNames::Names(owners.clone()) });
    }
    let mut features = BorderFeaturePlanes::default();
    let heights = plane_from_file(index, "heightmap", index.heightmap_file, &mut skipped);
    if heights.is_some() {
        features.heights = heights;
    } else if index.heightmap_file.is_none() {
        skipped.push(SkippedInput::new("heightmap", "No heightmap was scanned"));
    }
    let rivers = plane_from_file(index, "rivers", index.rivers_file, &mut skipped);
    if rivers.is_some() {
        features.rivers = rivers;
    } else if index.rivers_file.is_none() {
        skipped.push(SkippedInput::new("rivers", "No rivers bitmap was scanned"));
    }
    let terrain_plane = plane_from_file(index, "terrain", index.terrain_bitmap_file, &mut skipped);
    if let Some(plane) = terrain_plane {
        features.terrain = Some(BorderTerrainPlane { plane, classes: terrain_class_table(index) });
    } else if index.terrain_bitmap_file.is_none() {
        skipped.push(SkippedInput::new("terrain", "No terrain bitmap was scanned"));
    }
    let scope_mask = if border_quality_scope_is_empty(scope) { None } else { Some(border_quality_scope_mask(index, scope.expect("a non-empty scope"))?) };
    Ok(BorderQualityIndexInput {
        input: BorderQualityInput {
            width: raster.width() as usize,
            height: raster.height() as usize,
            province_ids: &raster.inner.province_ids,
            province_kinds: kinds,
            layers,
            features,
            scope: scope_mask,
        },
        skipped,
    })
}

/// `measureIndexBorderNaturalness`: measures the borders of a scanned map workspace.
pub fn measure_index_border_naturalness<'a>(
    index: &'a MapIndex,
    options: &BorderQualityOptions,
    scope: Option<&BorderQualityScope>,
) -> Result<(BorderQualityResult<'a>, Vec<SkippedInput>), MapError> {
    let BorderQualityIndexInput { input, skipped } = border_quality_input_from_index(index, scope)?;
    let result = measure_border_naturalness(&input, options)?;
    Ok((result, skipped))
}

/// `BORDER_QUALITY_INLINE_RUNS`.
pub const BORDER_QUALITY_INLINE_RUNS: usize = 3;

fn utf16_prefix(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        used += ch.len_utf16();
        if used > units {
            break;
        }
        out.push(ch);
    }
    out
}

/// `summarizeBorderQuality`: a compact, schema-stable summary of a border quality report for
/// inline tool results.
pub fn summarize_border_quality(report: &BorderQualityReport, skipped: &[SkippedInput]) -> Value {
    let mut summary = json!({
        "inputs": report.inputs,
        "skippedInputs": skipped,
        "layers": report.layers.iter().map(|layer| json!({
            "layer": layer.layer,
            "status": layer.status,
            "groups": layer.groups,
            "borderEdges": layer.border_edges,
            "coastEdges": layer.coast_edges,
            "alignment": layer.barrier.alignment,
            "baseRate": layer.barrier.base_rate,
            "enrichment": layer.barrier.enrichment,
            "naturalShare": layer.natural.share,
            "naturalShareWithCoast": layer.natural.share_with_coast,
            "straightFraction": layer.straightness.fraction,
            "longRunShare": layer.long_runs.share,
            "artificialRuns": layer.artificial_runs.count,
            "longestArtificialRunEdges": layer.artificial_runs.longest_edges,
            "worstRuns": layer.worst_runs.iter().take(BORDER_QUALITY_INLINE_RUNS).map(|run| json!({
                "sides": [utf16_prefix(&run.sides[0], 64), utf16_prefix(&run.sides[1], 64)],
                "from": run.from,
                "to": run.to,
                "edges": run.edges,
                "chord": run.chord,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    if let Some(pixels) = report.scope_pixels {
        summary["scopePixels"] = json!(pixels);
    }
    summary
}
