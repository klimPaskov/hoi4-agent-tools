//! The look layer of `hoi4.map_inspect`, ported from `src/hoi4_agent_tools/map/look.ts`: picks the
//! files (the mod's with the base game's as fallback), builds the province table and the owner
//! colours of the box and draws it with [`crate::render::look`] in this process. The textures are
//! only located here and read once, by the renderer.

use std::collections::{BTreeMap, BTreeSet};

use hoi4_core::canonical::{canonical_json, sha256_hex};
use regex::Regex;
use serde_json::{Value, json};

use super::render::{resolve_tile, tile_value};
use super::scan::{FoundFile, MapWorkspace, normalize_source_root};
use crate::model::{MapError, MapIndex};
use crate::render::look::{Files, LookRequest, Region, Tune, render_ids};

const LOOK_DEFAULT_WIDTH: u64 = 1920;
const LOOK_MARGIN: u32 = 12;
const LOOK_MAX_PIXELS: u64 = 40_000_000;

/// One look render: the PNG, its record and what was drawn.
pub struct LookBundle {
    pub width: u64,
    pub height: u64,
    pub tile: [u32; 4],
    pub png: Vec<u8>,
    /// `map-look.v1`, before the source hashes are added.
    pub record: Value,
    /// `MapLookDetails`.
    pub details: Value,
}

fn engine_failed(message: &str) -> MapError {
    MapError::new("MAP_LOOK_ENGINE_FAILED", format!("hoi4-engine map-look failed: {message}"), json!({ "reason": "engine_failed" }))
}

/// `lookFilePatterns`.
fn look_file_patterns(map_roots: &[String]) -> Vec<String> {
    let mut patterns: BTreeSet<String> = ["common/terrain/*.txt", "common/countries/colors.txt"].iter().map(|s| (*s).to_string()).collect();
    for root in map_roots {
        let base = normalize_source_root(root);
        for name in ["terrain.bmp", "heightmap.bmp", "rivers.bmp", "world_normal.bmp"] {
            patterns.insert(format!("{base}/{name}"));
        }
        patterns.insert(format!("{base}/terrain/*.dds"));
    }
    patterns.into_iter().collect()
}

fn relative_lower(file: &FoundFile) -> String {
    file.relative_path.replace('\\', "/").to_lowercase()
}

/// The text of the unshadowed files `wanted` selects, later load order last, without comments.
fn script_texts(files: &[FoundFile], wanted: &dyn Fn(&str) -> bool) -> Result<Vec<String>, MapError> {
    let mut selected: Vec<&FoundFile> = files.iter().filter(|f| !f.shadowed && wanted(&relative_lower(f))).collect();
    selected.sort_by_key(|f| f.load_order);
    let comment = pattern("#[^\n]*")?;
    selected
        .into_iter()
        .map(|file| {
            let bytes = std::fs::read(&file.absolute_path)
                .map_err(|e| MapError::new("SOURCE_READ_FAILED", format!("cannot read {}: {e}", file.display_path), json!({ "path": file.display_path })))?;
            Ok(comment.replace_all(&String::from_utf8_lossy(&bytes), "").into_owned())
        })
        .collect()
}

fn pattern(source: &str) -> Result<Regex, MapError> {
    Regex::new(source).map_err(|e| MapError::plain("MAP_ENGINE_REQUEST_INVALID", e.to_string()))
}

/// `[terrain.bmp index, atlas texture]` of every `terrain = { ... }` entry, later files win.
fn terrain_textures(files: &[FoundFile]) -> Result<Vec<[i32; 2]>, MapError> {
    let texts = script_texts(files, &|path| path.strip_prefix("common/terrain/").is_some_and(|name| !name.contains('/') && name.ends_with(".txt")))?;
    let block = pattern(r"(^|\n)\s*terrain\s*=\s*\{")?;
    let entry = pattern(r"(?-u:[\w-])+\s*=\s*\{([^{}]*?)color\s*=\s*\{\s*([0-9]+)\s*\}([^{}]*)\}")?;
    let texture = pattern(r"texture\s*=\s*([0-9]+)")?;
    let mut table: Vec<[i32; 2]> = Vec::new();
    for text in texts {
        let Some(start) = block.find(&text) else { continue };
        for found in entry.captures_iter(&text[start.end()..]) {
            let group = |i: usize| found.get(i).map_or("", |m| m.as_str());
            let around = format!("{} {}", group(1), group(3));
            let Some(value) = texture.captures(&around).and_then(|c| c.get(1)) else { continue };
            let (Ok(color), Ok(value)) = (group(2).parse::<i32>(), value.as_str().parse::<i32>()) else {
                return Err(engine_failed("a terrain colour or texture number is out of range"));
            };
            match table.iter_mut().find(|row| row[0] == color) {
                Some(row) => row[1] = value,
                None => table.push([color, value]),
            }
        }
    }
    Ok(table)
}

/// `hsvToRgb`.
fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [f64; 3] {
    let f = |n: f64| {
        let k = (n + h * 6.0) % 6.0;
        v - v * s * f64::max(0.0, k.min(4.0 - k).min(1.0))
    };
    [(f(5.0) * 255.0 + 0.5).floor(), (f(3.0) * 255.0 + 0.5).floor(), (f(1.0) * 255.0 + 0.5).floor()]
}

/// The map colour of each country tag from `common/countries/colors.txt`.
fn country_colors(files: &[FoundFile]) -> Result<BTreeMap<String, [f64; 3]>, MapError> {
    let texts = script_texts(files, &|path| path == "common/countries/colors.txt")?;
    let entry = pattern(r"(?i)([A-Za-z0-9_]{3})\s*=\s*\{[^{}]*?(?-u:\b)color\s*=\s*(rgb|hsv)?\s*\{\s*([0-9.]+)\s+([0-9.]+)\s+([0-9.]+)\s*\}")?;
    let mut colors = BTreeMap::new();
    for text in texts {
        for found in entry.captures_iter(&text) {
            let group = |i: usize| found.get(i).map_or("", |m| m.as_str());
            let [a, b, c] = [3, 4, 5].map(|i| group(i).parse::<f64>().unwrap_or(f64::NAN));
            let color = if group(2).eq_ignore_ascii_case("hsv") {
                hsv_to_rgb(a, b, c)
            } else if a <= 1.0 && b <= 1.0 && c <= 1.0 && group(3).contains('.') {
                [a, b, c].map(|v| (v * 255.0 + 0.5).floor())
            } else {
                [a, b, c]
            };
            colors.insert(group(1).to_string(), color);
        }
    }
    Ok(colors)
}

fn fallback_color(tag: &str) -> [u8; 3] {
    let hash = sha256_hex(format!("owner:{tag}").as_bytes());
    [0, 2, 4].map(|at| 48 + u8::from_str_radix(&hash[at..at + 2], 16).unwrap_or(0) % 176)
}

/// A colour as the renderer's request accepts it: three whole numbers of a byte.
fn byte_color(color: [f64; 3]) -> Result<[u8; 3], MapError> {
    if color.iter().any(|&v| !(0.0..=255.0).contains(&v) || v.fract() != 0.0) {
        return Err(engine_failed("invalid request: a country colour is not a byte"));
    }
    Ok(color.map(|v| v as u8))
}

/// `renderLook`. `arguments` are the view arguments of the request (`tile`, `area`, `look`).
pub fn render_look(workspace: &MapWorkspace, index: &MapIndex, arguments: &Value, tile: Option<[u32; 4]>) -> Result<LookBundle, MapError> {
    let Some(raster) = index.raster.as_ref() else {
        return Err(MapError::plain("MAP_RENDER_RASTER_MISSING", "Cannot render without a valid province bitmap and definitions"));
    };
    let area = arguments.get("area").filter(|a| !a.is_null());
    let tile = resolve_tile(index, tile, area)?.unwrap_or([0, 0, raster.width(), raster.height()]);
    let [x, y, width, height] = tile;
    if u64::from(x) + u64::from(width) > u64::from(raster.width()) || u64::from(y) + u64::from(height) > u64::from(raster.height()) {
        return Err(MapError::new(
            "MAP_TILE_OUT_OF_BOUNDS",
            "Map tile extends beyond the province raster",
            json!({ "tile": tile_value(tile), "rasterWidth": raster.width(), "rasterHeight": raster.height() }),
        ));
    }
    let out_width = arguments["look"]["width"].as_u64().unwrap_or(LOOK_DEFAULT_WIDTH);
    let out_height = (f64::from(height) * out_width as f64 / f64::from(width) + 0.5).floor().max(1.0) as u64;
    if out_width.saturating_mul(out_height) > LOOK_MAX_PIXELS {
        return Err(MapError::new(
            "MAP_LOOK_TOO_LARGE",
            "The look render would exceed 40 million pixels; choose a smaller box or a smaller width",
            json!({ "outWidth": out_width, "outHeight": out_height }),
        ));
    }
    let mode = arguments["look"]["mode"].as_str().unwrap_or("terrain").to_string();
    let files = workspace.find_files(&look_file_patterns(&workspace.source_roots.map))?;
    let mut missing: Vec<String> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    let mut pick = |name: &str| -> Option<String> {
        let wanted = format!("/{}", name.to_lowercase());
        match files.iter().find(|f| !f.shadowed && relative_lower(f).ends_with(&wanted)) {
            Some(file) => {
                used.push(file.display_path.clone());
                Some(file.absolute_path.clone())
            }
            None => {
                missing.push(format!("{name} was found neither in the mod nor in the base game"));
                None
            }
        }
    };
    let atlas: Vec<String> = ["terrain/atlas0.dds", "terrain/atlas1.dds", "terrain/atlas2.dds"].iter().filter_map(|n| pick(n)).collect();
    let atlas_normal: Vec<String> =
        ["terrain/atlas_normal0.dds", "terrain/atlas_normal1.dds", "terrain/atlas_normal2.dds"].iter().filter_map(|n| pick(n)).collect();
    let paths = Files {
        terrain: pick("terrain.bmp"),
        heights: pick("heightmap.bmp"),
        rivers: pick("rivers.bmp"),
        normals: pick("world_normal.bmp"),
        colormap: pick("terrain/colormap_rgb_cityemissivemask_a.dds"),
        water: pick("terrain/colormap_water_0.dds"),
        atlas,
        atlas_normal,
        underwater: pick("terrain/underwater_terrain_0.dds"),
        snow: pick("terrain/snow_normal_rgb_diffuse_a.dds"),
        snow_noise: pick("terrain/citylights_rgb_snowmask_a_0.dds"),
        border_country: pick("terrain/border_country_0.dds"),
        border_state: pick("terrain/border_state_0.dds"),
        border_province: pick("terrain/border_province_0.dds"),
        border_sea: pick("terrain/border_sea_0.dds"),
        border_sea_region: pick("terrain/border_sea_region_0.dds"),
    };
    let textures = terrain_textures(&files)?;

    // The province ids of the box and its margin, -1 outside the map.
    let margin = i64::from(LOOK_MARGIN);
    let (grid_width, grid_height) = (width as usize + 2 * LOOK_MARGIN as usize, height as usize + 2 * LOOK_MARGIN as usize);
    let mut ids = vec![-1_i32; grid_width * grid_height];
    let mut present = BTreeSet::new();
    let (raster_width, raster_height) = (i64::from(raster.width()), i64::from(raster.height()));
    for row in 0..grid_height {
        let map_y = i64::from(y) - margin + row as i64;
        if !(0..raster_height).contains(&map_y) {
            continue;
        }
        for column in 0..grid_width {
            let map_x = i64::from(x) - margin + column as i64;
            if !(0..raster_width).contains(&map_x) {
                continue;
            }
            let id = raster.id_at((map_y * raster_width + map_x) as usize);
            ids[row * grid_width + column] = id;
            if id >= 0 {
                present.insert(id);
            }
        }
    }
    let colors = country_colors(&files)?;
    let mut owner_index: BTreeMap<&str, i64> = BTreeMap::new();
    let mut owners: Vec<[u8; 3]> = Vec::new();
    let mut provinces: Vec<[i64; 5]> = Vec::new();
    for id in present.into_iter().map(i64::from) {
        let Some(definition) = index.definition(id) else { continue };
        let kind = match definition.kind.as_str() {
            "land" => 0,
            "lake" => 2,
            _ => 1,
        };
        let (mut state_id, mut owner_id, mut region_id) = (-1, -1, -1);
        if kind == 0 {
            if let [only] = index.states_of(id) {
                let state = &index.states[*only];
                state_id = state.id;
                if let Some(owner) = state.owner.as_deref() {
                    owner_id = match owner_index.get(owner) {
                        Some(&slot) => slot,
                        None => {
                            let slot = owners.len() as i64;
                            owner_index.insert(owner, slot);
                            owners.push(match colors.get(owner) {
                                Some(&color) => byte_color(color)?,
                                None => fallback_color(owner),
                            });
                            slot
                        }
                    };
                }
            }
        } else if let [only] = index.regions_of(id) {
            region_id = index.regions[*only].id;
        }
        provinces.push([id, kind, state_id, owner_id, region_id]);
    }
    // Political mode with land and no owner would quietly return the terrain picture.
    let land = provinces.iter().filter(|row| row[1] == 0).count();
    if mode == "political" && land > 0 && owners.is_empty() {
        return Err(MapError::new(
            "MAP_LOOK_NO_OWNERS",
            format!(
                "Political mode found no owner for any of the {land} land provinces in the box, so it would draw the terrain picture. The state files were not read or name no owner: check history/states in the mod and the base game (a folder reached through a junction or symbolic link is not indexed), or ask for mode \"terrain\"."
            ),
            json!({ "landProvinces": land, "statesIndexed": index.states.len() }),
        ));
    }

    let mut tune = Tune::default();
    if let Some(snow) = arguments["look"]["snow"].as_f64() {
        tune.snow = snow as f32;
    }
    let request = LookRequest {
        region: Region { x, y, width, height },
        out_width: u32::try_from(out_width).unwrap_or(u32::MAX),
        out_height: u32::try_from(out_height).unwrap_or(u32::MAX),
        mode: mode.clone(),
        files: paths,
        terrain_textures: textures,
        provinces,
        owners,
        ids_file: String::new(),
        margin: LOOK_MARGIN,
        tune,
    };
    let (png, report) = render_ids(&request, &ids).map_err(|message| engine_failed(&message))?;
    missing.extend(report.missing);
    // The scale is a single precision number: its shortest text is what the TypeScript reads.
    let scale: Value = serde_json::from_str(&serde_json::to_string(&report.scale).unwrap_or_default()).unwrap_or(Value::Null);
    let details = json!({ "mode": mode, "scale": scale, "notDrawn": report.not_drawn, "missing": missing, "files": used });
    let mut record = details.clone();
    record["schemaVersion"] = json!("map-look.v1");
    record["layer"] = json!("look");
    record["tile"] = tile_value(tile);
    record["output"] = json!({ "width": out_width, "height": out_height });
    record["raster"] = json!({ "width": raster.width(), "height": raster.height() });
    Ok(LookBundle { width: out_width, height: out_height, tile, png, record, details })
}

/// The record text with the complete source hashes (`mapBundleWithSourceHashes`).
pub fn record_text(record: &Value, source_hashes: &Value) -> String {
    let mut record = record.clone();
    record["sourceHashes"] = source_hashes.clone();
    format!("{}\n", canonical_json(&record))
}
