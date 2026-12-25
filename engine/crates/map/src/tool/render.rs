//! Offline map renders: a base layer per province, overlays, the PNG, the catalog JSON and the
//! navigable HTML page.
//!
//! Ported from `src/hoi4_agent_tools/map/render.ts` (`stableColor`, `baseColor`, `setPixel`,
//! `marker`, `line`, `stateCenter`, `valueMarkers`, `mapCoordinateToPixel`, `applyOverlays`,
//! `renderMetadata`, `htmlDocument`, `diffHtmlDocument`, `encodeProvinceHitMap`, `renderMap`),
//! commit `b55a8aad`. Pixels, JSON and HTML follow the TypeScript exactly. The PNG is encoded by
//! the `png` crate where TypeScript used Sharp, so its bytes (and the hashes over them) differ
//! while the decoded pixels are equal.

use std::collections::{BTreeSet, HashMap};

use hoi4_artifacts::image::RenderBudget;
use hoi4_core::canonical::{canonical_json, compare_code_units, sha256_hex};
use serde_json::{Map, Value, json};

use super::catalog::build_catalog;
use super::render_html::{OVERVIEW_PARTS, TILE_PARTS};
use crate::model::{MapError, MapIndex, OrderedMap};
use crate::parse::records::StateRecord;
use crate::quality::paint::paint_border_quality;
use crate::validate::ValidationResult;

pub const BASE_LAYERS: [&str; 10] = ["province", "state", "strategic-region", "terrain", "continent", "owner", "controller", "cores", "claims", "coast"];

#[derive(Clone, Copy)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// `stableColor`: a colour from the SHA-256 of a key.
fn stable_color(key: &str) -> Rgb {
    let hash = sha256_hex(key.as_bytes());
    let byte = |at: usize| u8::from_str_radix(&hash[at..at + 2], 16).unwrap_or(0);
    rgb(48 + byte(0) % 176, 48 + byte(2) % 176, 48 + byte(4) % 176)
}

/// A province's geometry as TypeScript holds it: bounds and the float centre.
#[derive(Clone, Copy)]
struct Center {
    pixel_count: f64,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    center_x: f64,
    center_y: f64,
}

fn province_center(index: &MapIndex, id: f64) -> Option<Center> {
    if id.fract() != 0.0 {
        return None;
    }
    let g = index.raster.as_ref()?.geometry(id as i64)?;
    let count = g.count as f64;
    Some(Center {
        pixel_count: count,
        min_x: f64::from(g.min_x),
        min_y: f64::from(g.min_y),
        max_x: f64::from(g.max_x),
        max_y: f64::from(g.max_y),
        center_x: g.sum_x as f64 / count,
        center_y: g.sum_y as f64 / count,
    })
}

/// `stateCenter`.
fn state_center(index: &MapIndex, state: &StateRecord) -> Option<Center> {
    let (mut pixels, mut wx, mut wy) = (0.0, 0.0, 0.0);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &province in &state.provinces {
        let Some(g) = province_center(index, province as f64) else { continue };
        pixels += g.pixel_count;
        wx += g.center_x * g.pixel_count;
        wy += g.center_y * g.pixel_count;
        min_x = min_x.min(g.min_x);
        min_y = min_y.min(g.min_y);
        max_x = max_x.max(g.max_x);
        max_y = max_y.max(g.max_y);
    }
    (pixels != 0.0).then_some(Center { pixel_count: pixels, min_x, min_y, max_x, max_y, center_x: wx / pixels, center_y: wy / pixels })
}

struct Canvas {
    bytes: Vec<u8>,
    width: i64,
    height: i64,
}

/// `Math.round`: halves round up.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

impl Canvas {
    fn set(&mut self, x: i64, y: i64, color: Rgb) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let at = ((y * self.width + x) * 4) as usize;
        self.bytes[at] = color.r;
        self.bytes[at + 1] = color.g;
        self.bytes[at + 2] = color.b;
        self.bytes[at + 3] = 255;
    }

    /// `marker`: a filled disc around the rounded point.
    fn marker(&mut self, x: f64, y: f64, color: Rgb, radius: i64) {
        let (cx, cy) = (js_round(x) as i64, js_round(y) as i64);
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dy * dy <= radius * radius {
                    self.set(cx + dx, cy + dy, color);
                }
            }
        }
    }

    /// `line`: Bresenham between two province centres, drawn with radius-1 markers.
    fn line(&mut self, from: Center, to: Center, color: Rgb) {
        let (mut x0, mut y0) = (js_round(from.center_x) as i64, js_round(from.center_y) as i64);
        let (x1, y1) = (js_round(to.center_x) as i64, js_round(to.center_y) as i64);
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;
        loop {
            self.marker(x0 as f64, y0 as f64, color, 1);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let doubled = error * 2;
            if doubled >= dy {
                error += dy;
                x0 += sx;
            }
            if doubled <= dx {
                error += dx;
                y0 += sy;
            }
        }
    }

    /// `valueMarkers`: one marker per value, around the centre, sized by the value.
    fn value_markers(&mut self, center: Center, values: &OrderedMap<String, f64>, namespace: &str, phase: usize) {
        let mut entries: Vec<(&String, &f64)> = values.iter().collect();
        entries.sort_by(|a, b| compare_code_units(a.0, b.0));
        for (index, (key, value)) in entries.into_iter().enumerate() {
            let angle = ((index + phase) % 8) as f64 * (std::f64::consts::PI / 4.0);
            let ring = 3.0 + ((index + phase) / 8) as f64 * 3.0;
            let radius = (value.max(0.0) + 1.0).log2().ceil().clamp(1.0, 4.0) as i64;
            self.marker(center.center_x + angle.cos() * ring, center.center_y + angle.sin() * ring, stable_color(&format!("{namespace}:{key}")), radius);
        }
    }
}

fn single<T: Copy>(values: &[T]) -> Option<T> {
    if values.len() == 1 { values.first().copied() } else { None }
}

fn sorted_join(values: &[String]) -> String {
    // `[...values].sort()` compares UTF-16 code units.
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| compare_code_units(a, b));
    sorted.join(",")
}

/// `baseColor`.
fn base_color(index: &MapIndex, province: i64, layer: &str) -> Rgb {
    let Some(definition) = index.definition(province) else { return rgb(255, 0, 255) };
    let state = single(index.states_of(province)).map(|s| &index.states[s]);
    // `statesById` keeps the first state of an id.
    let state = state.and_then(|s| index.state(s.id));
    match layer {
        "province" => rgb(definition.color.r, definition.color.g, definition.color.b),
        "state" => stable_color(&state.map_or_else(|| "state:none".to_string(), |s| format!("state:{}", s.id))),
        "strategic-region" => {
            let region = single(index.regions_of(province)).map(|r| index.regions[r].id);
            stable_color(&region.map_or_else(|| "region:none".to_string(), |r| format!("region:{r}")))
        }
        "terrain" => stable_color(&format!("terrain:{}", definition.terrain)),
        "continent" => stable_color(&format!("continent:{}", definition.continent)),
        "owner" => stable_color(&format!("owner:{}", state.and_then(|s| s.owner.as_deref()).unwrap_or("none"))),
        "controller" => stable_color(&format!("controller:{}", state.and_then(|s| s.controller.as_deref().or(s.owner.as_deref())).unwrap_or("none"))),
        "cores" | "claims" => {
            let list = state.map_or_else(Vec::new, |s| if layer == "cores" { s.cores.clone() } else { s.claims.clone() });
            let joined = sorted_join(&list);
            stable_color(&format!("{layer}:{}", if joined.is_empty() { "none" } else { &joined }))
        }
        _ => {
            if index.coastal(province) {
                if definition.kind == "land" { rgb(227, 186, 65) } else { rgb(44, 158, 202) }
            } else {
                rgb(45, 51, 58)
            }
        }
    }
}

fn map_coordinate_to_pixel(index: &MapIndex, x: f64, z: f64) -> Option<(f64, f64)> {
    let raster = index.raster.as_ref()?;
    let (px, py) = (x.floor(), f64::from(raster.height()) - 1.0 - z.floor());
    (px >= 0.0 && py >= 0.0 && px < f64::from(raster.width()) && py < f64::from(raster.height())).then_some((px, py))
}

fn states_by_id(index: &MapIndex) -> Vec<&StateRecord> {
    let mut states: Vec<&StateRecord> = index.states.iter().collect();
    states.sort_by_key(|s| s.id);
    states
}

/// `applyOverlays`.
fn apply_overlays(index: &MapIndex, canvas: &mut Canvas, overlays: &BTreeSet<String>) -> Result<(), MapError> {
    let Some(raster) = index.raster.as_ref() else { return Ok(()) };
    let has = |name: &str| overlays.contains(name);
    if has("border-quality") {
        paint_border_quality(index, &mut |x, y, [r, g, b]| canvas.set(x as i64, y as i64, rgb(r, g, b)))?;
    }
    if has("coastlines") {
        let (width, height) = (raster.width() as usize, raster.height() as usize);
        let kind = |id: i32| index.definition(i64::from(id)).map(|d| d.kind.as_str());
        for y in 0..height {
            for x in 0..width {
                if kind(raster.id_at(y * width + x)) != Some("land") {
                    continue;
                }
                let neighbours = [
                    raster.id_at(y * width + if x == 0 { width - 1 } else { x - 1 }),
                    raster.id_at(y * width + if x == width - 1 { 0 } else { x + 1 }),
                    if y == 0 { -1 } else { raster.id_at((y - 1) * width + x) },
                    if y == height - 1 { -1 } else { raster.id_at((y + 1) * width + x) },
                ];
                if neighbours.iter().any(|&n| kind(n) == Some("sea")) {
                    canvas.set(x as i64, y as i64, rgb(65, 223, 255));
                }
            }
        }
    }
    if has("ports") {
        for state in &index.states {
            for (&province, buildings) in state.province_buildings.iter() {
                if buildings.get(&"naval_base".to_string()).copied().unwrap_or(0.0) <= 0.0 {
                    continue;
                }
                if let Some(c) = province_center(index, province as f64) {
                    canvas.marker(c.center_x, c.center_y, rgb(46, 221, 255), 3);
                }
            }
        }
    }
    if has("victory-points") {
        for state in &index.states {
            for point in &state.victory_points {
                if let Some(c) = province_center(index, point.province_id as f64) {
                    canvas.marker(c.center_x, c.center_y, rgb(255, 223, 72), (point.value / 10.0).ceil().clamp(2.0, 5.0) as i64);
                }
            }
        }
    }
    if has("resources") {
        for state in states_by_id(index) {
            if let Some(c) = state_center(index, state) {
                canvas.value_markers(c, &state.resources, "resource", 0);
            }
        }
    }
    if has("state-buildings") {
        for state in states_by_id(index) {
            if let Some(c) = state_center(index, state) {
                canvas.value_markers(c, &state.state_buildings, "state-building", 2);
            }
        }
    }
    if has("province-buildings") {
        for state in states_by_id(index) {
            let mut provinces: Vec<(&i64, &OrderedMap<String, f64>)> = state.province_buildings.iter().collect();
            provinces.sort_by_key(|(id, _)| **id);
            for (&province, buildings) in provinces {
                if let Some(c) = province_center(index, province as f64) {
                    canvas.value_markers(c, buildings, "province-building", 4);
                }
            }
        }
    }
    if has("supply-nodes") {
        for node in &index.supply_nodes {
            if let Some(c) = province_center(index, node.province_id as f64) {
                canvas.marker(c.center_x, c.center_y, rgb(241, 76, 76), 3);
            }
        }
    }
    if has("railways") {
        for railway in &index.railways {
            for pair in railway.provinces.windows(2) {
                if let (Some(from), Some(to)) = (province_center(index, pair[0] as f64), province_center(index, pair[1] as f64)) {
                    canvas.line(from, to, rgb(94, 233, 121));
                }
            }
        }
    }
    if has("adjacencies") {
        for adjacency in &index.adjacencies {
            if let (Some(from), Some(to)) = (province_center(index, adjacency.from), province_center(index, adjacency.to)) {
                canvas.line(from, to, if adjacency.kind == "impassable" { rgb(255, 72, 72) } else { rgb(211, 102, 255) });
            }
        }
    }
    if has("building-positions") {
        for p in &index.building_positions {
            if let Some((x, y)) = map_coordinate_to_pixel(index, p.x, p.z) {
                canvas.marker(x, y, rgb(255, 153, 51), 2);
            }
        }
    }
    if has("unit-positions") {
        for p in &index.unit_positions {
            if let Some((x, y)) = map_coordinate_to_pixel(index, p.x, p.z) {
                canvas.marker(x, y, rgb(255, 255, 255), 2);
            }
        }
    }
    if has("weather-positions") {
        for p in &index.weather_positions {
            if let Some((x, y)) = map_coordinate_to_pixel(index, p.x, p.z) {
                canvas.marker(x, y, rgb(88, 174, 255), if p.size == "big" { 4 } else { 2 });
            }
        }
    }
    Ok(())
}

/// Standard base64, as `Buffer.toString('base64')` writes it.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

fn encode_png(rgba: &[u8], width: u32, height: u32, channels: u8) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(if channels == 4 { png::ColorType::Rgba } else { png::ColorType::Rgb });
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(rgba).expect("PNG data matches the header");
    }
    out
}

/// `encodePng` with the nearest-neighbour scale.
fn scaled_png(raw: &[u8], width: u32, height: u32, scale: u32) -> Vec<u8> {
    if scale == 1 {
        return encode_png(raw, width, height, 4);
    }
    let (ow, oh) = (width * scale, height * scale);
    let mut out = vec![0u8; (ow as usize) * (oh as usize) * 4];
    for y in 0..oh as usize {
        let sy = y / scale as usize;
        for x in 0..ow as usize {
            let sx = x / scale as usize;
            let from = (sy * width as usize + sx) * 4;
            let to = (y * ow as usize + x) * 4;
            out[to..to + 4].copy_from_slice(&raw[from..from + 4]);
        }
    }
    encode_png(&out, ow, oh, 4)
}

/// `encodeProvinceHitMap`: each pixel's province id plus one, as RGB.
fn province_hit_map(index: &MapIndex) -> Vec<u8> {
    let raster = index.raster.as_ref().expect("a render has a raster");
    let mut raw = Vec::with_capacity(raster.inner.province_ids.len() * 3);
    for &id in &raster.inner.province_ids {
        let encoded = (i64::from(id) + 1) as u32;
        raw.extend_from_slice(&[(encoded >> 16) as u8, (encoded >> 8) as u8, encoded as u8]);
    }
    encode_png(&raw, raster.width(), raster.height(), 3)
}

fn escape_title(title: &str) -> String {
    title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn fill(parts: &[&str], values: &[&str]) -> String {
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        out.push_str(part);
        if let Some(value) = values.get(i) {
            out.push_str(value);
        }
    }
    out
}

/// The options of one render.
pub struct RenderOptions {
    pub layer: String,
    pub overlays: Vec<String>,
    pub scale: u32,
    pub tile: Option<[u32; 4]>,
    pub area: Option<Value>,
    pub position_records_counts: bool,
}

/// One render: the image and its JSON and HTML, with their hashes.
pub struct RenderBundle {
    pub width: u64,
    pub height: u64,
    pub tile: Option<[u32; 4]>,
    pub png: Vec<u8>,
    pub json: String,
    pub html: String,
}

impl RenderBundle {
    pub fn hashes(&self) -> Value {
        json!({ "png": sha256_hex(&self.png), "json": sha256_hex(self.json.as_bytes()), "html": sha256_hex(self.html.as_bytes()) })
    }
}

fn err(code: &str, message: &str, details: Value) -> MapError {
    MapError::new(code, message, details)
}

/// The tile an entity area covers (`renderMap`, `options.area`).
fn area_tile(index: &MapIndex, area: &Value) -> Result<[u32; 4], MapError> {
    let raster = index.raster.as_ref().expect("checked");
    let mut ids: Vec<i64> = Vec::new();
    let add = |id: i64, ids: &mut Vec<i64>| {
        if !ids.contains(&id) {
            ids.push(id);
        }
    };
    for id in area["provinceIds"].as_array().into_iter().flatten().filter_map(Value::as_i64) {
        add(id, &mut ids);
    }
    for state_id in area["stateIds"].as_array().into_iter().flatten().filter_map(Value::as_i64) {
        let state = index.state(state_id).ok_or_else(|| err("MAP_AREA_STATE_MISSING", "Map area state ID is missing", json!({ "stateId": state_id })))?;
        for &id in &state.provinces {
            add(id, &mut ids);
        }
    }
    for region_id in area["regionIds"].as_array().into_iter().flatten().filter_map(Value::as_i64) {
        let region =
            index.region(region_id).ok_or_else(|| err("MAP_AREA_REGION_MISSING", "Map area region ID is missing", json!({ "regionId": region_id })))?;
        for &id in &region.provinces {
            add(id, &mut ids);
        }
    }
    if ids.is_empty() {
        return Err(err("MAP_AREA_EMPTY", "Map area has no provinces", json!({})));
    }
    let mut geometry = Vec::new();
    for id in ids {
        geometry.push(
            raster.geometry(id).ok_or_else(|| err("MAP_AREA_PROVINCE_MISSING", "Map area province ID has no raster geometry", json!({ "provinceId": id })))?,
        );
    }
    let padding = area["padding"].as_i64().unwrap_or(32);
    let x = (geometry.iter().map(|g| i64::from(g.min_x)).min().unwrap_or(0) - padding).max(0);
    let y = (geometry.iter().map(|g| i64::from(g.min_y)).min().unwrap_or(0) - padding).max(0);
    let right = (geometry.iter().map(|g| i64::from(g.max_x)).max().unwrap_or(0) + padding + 1).min(i64::from(raster.width()));
    let bottom = (geometry.iter().map(|g| i64::from(g.max_y)).max().unwrap_or(0) + padding + 1).min(i64::from(raster.height()));
    let tile = [x as u32, y as u32, (right - x) as u32, (bottom - y) as u32];
    if tile[2] > 2_048 || tile[3] > 2_048 {
        return Err(err("MAP_AREA_TOO_LARGE", "Map area exceeds the tile limit; select fewer entities", json!({ "tile": tile_value(tile) })));
    }
    Ok(tile)
}

pub fn tile_value(tile: [u32; 4]) -> Value {
    json!({ "x": tile[0], "y": tile[1], "width": tile[2], "height": tile[3] })
}

fn budget_error(error: hoi4_artifacts::error::StoreError) -> MapError {
    MapError::new(error.code, error.message, error.details.unwrap_or_else(|| json!({})))
}

/// `resolveRenderTile`: the requested tile, or the box of the requested area, or none. The index
/// must hold a raster.
pub(super) fn resolve_tile(index: &MapIndex, tile: Option<[u32; 4]>, area: Option<&Value>) -> Result<Option<[u32; 4]>, MapError> {
    let Some(area) = area else { return Ok(tile) };
    if tile.is_some() {
        return Err(err("MAP_RENDER_AREA_CONFLICT", "Choose a map tile or entity area", json!({})));
    }
    Ok(Some(area_tile(index, area)?))
}

/// `renderMap`. `validation` is the full validation of the same index, which the overview JSON
/// embeds.
pub fn render_map(index: &MapIndex, options: &RenderOptions, budget: &mut RenderBudget, validation: &ValidationResult) -> Result<RenderBundle, MapError> {
    let Some(raster) = index.raster.as_ref() else {
        if let Some(d) = index.diagnostics.iter().find(|d| d.code.starts_with("RENDER_")) {
            return Err(MapError::new(&d.code, d.message.clone(), d.details.clone().map_or_else(|| json!({}), Value::Object)));
        }
        return Err(err("MAP_RENDER_RASTER_MISSING", "Cannot render without a valid province bitmap and definitions", json!({})));
    };
    let overlays: BTreeSet<String> = options.overlays.iter().cloned().collect();
    let mut overlay_list: Vec<String> = overlays.iter().cloned().collect();
    overlay_list.sort_by(|a, b| compare_code_units(a, b));
    if !(1..=16).contains(&options.scale) {
        return Err(err("MAP_RENDER_SCALE_INVALID", "Map render scale must be an integer from 1 through 16", json!({})));
    }
    hoi4_artifacts::image::assert_render_dimensions(u64::from(raster.width()), u64::from(raster.height()), "map RGBA source plane").map_err(budget_error)?;
    let tile = resolve_tile(index, options.tile, options.area.as_ref())?;
    if let Some(t) = tile
        && (u64::from(t[0]) + u64::from(t[2]) > u64::from(raster.width()) || u64::from(t[1]) + u64::from(t[3]) > u64::from(raster.height()))
    {
        return Err(err(
            "MAP_TILE_OUT_OF_BOUNDS",
            "Map tile extends beyond the province raster",
            json!({ "tile": tile_value(t), "rasterWidth": raster.width(), "rasterHeight": raster.height() }),
        ));
    }
    let (out_w, out_h) = tile.map_or((raster.width(), raster.height()), |t| (t[2], t[3]));
    let (out_w, out_h) = (u64::from(out_w) * u64::from(options.scale), u64::from(out_h) * u64::from(options.scale));
    budget.reserve(out_w, out_h, "map PNG output").map_err(budget_error)?;

    let (width, height) = (raster.width() as usize, raster.height() as usize);
    let mut canvas = Canvas { bytes: vec![0u8; width * height * 4], width: width as i64, height: height as i64 };
    let mut colors: HashMap<i32, Rgb> = HashMap::new();
    for (offset, &id) in raster.inner.province_ids.iter().enumerate() {
        let color = *colors.entry(id).or_insert_with(|| base_color(index, i64::from(id), &options.layer));
        let at = offset * 4;
        canvas.bytes[at..at + 4].copy_from_slice(&[color.r, color.g, color.b, 255]);
    }
    apply_overlays(index, &mut canvas, &overlays)?;
    let scale_check = |w: u64, h: u64, label: &str| hoi4_artifacts::image::assert_render_dimensions(w, h, label).map_err(budget_error);

    if let Some(t) = tile {
        let (tx, ty, tw, th) = (t[0] as usize, t[1] as usize, t[2] as usize, t[3] as usize);
        let mut tile_raw = vec![0u8; tw * th * 4];
        let mut ids = BTreeSet::new();
        for row in 0..th {
            let from = ((ty + row) * width + tx) * 4;
            tile_raw[row * tw * 4..(row + 1) * tw * 4].copy_from_slice(&canvas.bytes[from..from + tw * 4]);
            for column in 0..tw {
                let id = raster.id_at((ty + row) * width + tx + column);
                if id >= 0 {
                    ids.insert(id);
                }
            }
        }
        scale_check(tw as u64, th as u64, "map Sharp source raster")?;
        scale_check(out_w, out_h, "map Sharp output raster")?;
        let png = scaled_png(&tile_raw, t[2], t[3], options.scale);
        let json_text = format!(
            "{}\n",
            canonical_json(&json!({
                "schemaVersion": "map-tile.v1",
                "layer": options.layer,
                "overlays": overlay_list,
                "scale": options.scale,
                "tile": tile_value(t),
                "raster": { "width": raster.width(), "height": raster.height() },
                "provinceIds": ids.into_iter().collect::<Vec<_>>(),
            }))
        );
        let title = escape_title(&format!("HOI4 map tile - {}", options.layer));
        let escaped_json = json_text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let html = fill(&TILE_PARTS, &[&title, &title, &title, &base64(&png), &escaped_json]);
        return Ok(RenderBundle { width: out_w, height: out_h, tile: Some(t), png, json: json_text, html });
    }
    scale_check(width as u64, height as u64, "map Sharp source raster")?;
    scale_check(out_w, out_h, "map Sharp output raster")?;
    let png = scaled_png(&canvas.bytes, raster.width(), raster.height(), options.scale);
    let metadata = render_metadata(index, options, &overlay_list, validation);
    let json_text = format!("{}\n", canonical_json(&metadata));
    let hit = province_hit_map(index);
    let title = escape_title(&format!("HOI4 map - {}", options.layer));
    let script_json = json_text.replace('<', "\\u003c");
    let html = fill(&OVERVIEW_PARTS, &[&title, &title, &title, &base64(&png), &base64(&hit), &script_json, &options.scale.to_string()]);
    Ok(RenderBundle { width: out_w, height: out_h, tile: None, png, json: json_text, html })
}

/// `renderMetadata`: the catalog with the render settings and the validation.
fn render_metadata(index: &MapIndex, options: &RenderOptions, overlays: &[String], validation: &ValidationResult) -> Value {
    let catalog = build_catalog(index);
    let mut object: Map<String, Value> = catalog.as_object().cloned().unwrap_or_default();
    if options.position_records_counts {
        object.insert("buildingPositions".into(), json!([]));
        object.insert("unitPositions".into(), json!([]));
        object.insert("weatherPositions".into(), json!([]));
        object.insert("positionRecords".into(), json!("counts"));
    }
    let definitions: Vec<Value> = catalog["provinces"].as_array().map_or_else(Vec::new, |provinces| {
        provinces
            .iter()
            .map(|p| {
                let mut entry = Map::new();
                entry.insert("id".into(), p["id"].clone());
                if let Some(definition) = p["definition"].as_object() {
                    for (k, v) in definition {
                        entry.insert(k.clone(), v.clone());
                    }
                }
                Value::Object(entry)
            })
            .collect()
    });
    let raster = index.raster.as_ref();
    object.insert("renderer".into(), json!("hoi4-agent-tools-map-workbench"));
    object.insert("layer".into(), json!(options.layer));
    object.insert("overlays".into(), json!(overlays));
    object.insert("scale".into(), json!(options.scale));
    object.insert("width".into(), json!(raster.map_or(0, |r| r.width())));
    object.insert("height".into(), json!(raster.map_or(0, |r| r.height())));
    object.insert("definitions".into(), Value::Array(definitions));
    object.insert("regions".into(), catalog["strategicRegions"].clone());
    object.insert("adjacencies".into(), catalog["specialAdjacencies"].clone());
    object.insert("validation".into(), serde_json::to_value(validation).unwrap_or(Value::Null));
    Value::Object(object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_node() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn stable_colours_come_from_the_key_hash() {
        // sha256("state:none") starts 0x5b... in every implementation; check the formula only.
        let c = stable_color("x");
        assert!((48..224).contains(&c.r) && (48..224).contains(&c.g) && (48..224).contains(&c.b));
        assert_eq!(js_round(2.5), 3.0);
        assert_eq!(js_round(-2.5), -2.0);
    }
}
