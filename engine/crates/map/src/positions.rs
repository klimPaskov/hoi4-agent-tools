//! Per-province map positions, ported from `src/hoi4_agent_tools/map/derived.ts` (`planMapPositions`).
//!
//! Map data derived from geometry rather than written by hand: building, unit and weather model
//! positions. The same planners serve the repair operations of an existing map and the generation
//! of a new one; they return complete file contents and never touch source themselves. Also holds
//! the helpers `derived.ts` shares with the supply planner ([`crate::supply`]) and the number
//! formatting (`toFixed`) the relief writers share, plus `MapWorkspaceIndex.heightAt` and
//! `ownersByState` of `model.ts`, which the Rust index does not carry.

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use hoi4_core::files::ScannedFile;
use serde::Deserialize;

use crate::model::{MapError, MapIndex, Raster, as_id};
use crate::parse::bmp::BmpImage;
use crate::parse::records::{DocumentId, StateRecord, derived_state_capital};
use crate::parse::text::{TextDocument, js_number, string};
use crate::relief::math::{js_round, to_int32};

// ---------------------------------------------------------------------------------------------
// JavaScript number helpers

/// `Number.prototype.toFixed(digits)`: the exact decimal value rounded to `digits` places, a tie
/// going to the larger magnitude (Rust's formatting rounds an exact tie to even). The sign is
/// taken first, so `-0` prints without one and a small negative value as `-0.00`.
pub(crate) fn to_fixed(value: f64, digits: usize) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value.abs() >= 1e21 {
        return js_number(value);
    }
    let (sign, x) = (if value < 0.0 { "-" } else { "" }, value.abs());
    // A tie has at most `digits + 1` decimals, and a double below 1e21 with a 5 in that place
    // differs from the tie by far more than 10^-(digits + 25), so these digits decide it.
    let long = format!("{x:.precision$}", precision = digits + 25);
    let point = long.find('.').unwrap_or(long.len());
    let tail = &long[point + 1 + digits..];
    let tie = tail.starts_with('5') && tail[1..].bytes().all(|b| b == b'0');
    if !tie {
        return format!("{sign}{x:.digits$}");
    }
    let kept = if digits == 0 { &long[..point] } else { &long[..point + 1 + digits] };
    let mut bytes = kept.as_bytes().to_vec();
    let mut carry = true;
    for byte in bytes.iter_mut().rev() {
        if !carry {
            break;
        }
        match *byte {
            b'.' => {}
            b'9' => *byte = b'0',
            digit => {
                *byte = digit + 1;
                carry = false;
            }
        }
    }
    let mut text = String::from_utf8(bytes).unwrap_or_default();
    if carry {
        text.insert(0, '1');
    }
    format!("{sign}{text}")
}

/// `Math.max` of two numbers: NaN wins.
pub(crate) fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}

/// A numeric comparator result `a - b` read as TS reads it before `||`: NaN and 0 fall through.
pub(crate) fn by_difference(difference: f64) -> std::cmp::Ordering {
    if difference < 0.0 {
        std::cmp::Ordering::Less
    } else if difference > 0.0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

// ---------------------------------------------------------------------------------------------
// Shared with the supply planner

/// `DerivedFile`: a complete file the planners propose. The planners never write it.
/// `before_sha256` is the SHA-256 of the active file at `relative_path` when the index has one,
/// for the caller's stale-source check (the TS caller looks it up itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DerivedFile {
    pub relative_path: String,
    pub before_sha256: Option<String>,
    pub content: Vec<u8>,
}

impl DerivedFile {
    pub(crate) fn new(index: &MapIndex, relative_path: String, content: Vec<u8>) -> Self {
        let before_sha256 = index.active_file(&relative_path).map(|file| index.file(file).sha256.clone());
        DerivedFile { relative_path, before_sha256, content }
    }
}

/// `mapRoot`.
pub(crate) fn map_root(index: &MapIndex) -> &str {
    index.roots.map.first().map_or("map", String::as_str)
}

/// `requireRaster`.
pub(crate) fn require_raster(index: &MapIndex) -> Result<&Raster, MapError> {
    index.raster.as_ref().ok_or_else(|| MapError::plain("MAP_PROVINCE_BITMAP_REQUIRED", "Generated positions and supply need a readable province bitmap"))
}

/// `ProvinceGeometry.pixelCount` (0 without geometry, as `?.pixelCount ?? 0`).
pub(crate) fn pixel_count(raster: &Raster, id: i64) -> f64 {
    raster.geometry(id).map_or(0.0, |g| g.count as f64)
}

/// `ProvinceGeometry.centerX` and `centerY`.
fn center(raster: &Raster, id: i64) -> Option<(f64, f64)> {
    raster.geometry(id).map(|g| (g.sum_x as f64 / g.count as f64, g.sum_y as f64 / g.count as f64))
}

/// `MapWorkspaceIndex.ownersByState.get(id)`: the owner of the last state record with this id
/// that names one.
pub(crate) fn owner_of_state(index: &MapIndex, id: i64) -> Option<&str> {
    index.states.iter().rev().find(|state| state.id == id && state.owner.is_some()).and_then(|state| state.owner.as_deref())
}

/// The scanned file of a parsed document (`document.file`): the active file with its display
/// path, else any scanned one.
pub(crate) fn document_file(index: &MapIndex, document: DocumentId) -> Option<&ScannedFile> {
    let path = &index.documents.get(document)?.path;
    index
        .active
        .iter()
        .map(|&file| index.file(file))
        .find(|file| &file.display_path == path)
        .or_else(|| index.files.iter().find(|file| &file.display_path == path))
}

/// The newline of a document's text (`detectNewline`).
fn detect_newline(document: &TextDocument) -> &'static str {
    let text = &document.text;
    let (cr, lf) = (u16::from(b'\r'), u16::from(b'\n'));
    let first_lf = text.iter().position(|&u| u == lf);
    let first_crlf = text.windows(2).position(|w| w[0] == cr && w[1] == lf);
    let first_cr = text.iter().position(|&u| u == cr);
    if first_crlf.is_some_and(|crlf| first_lf.is_none_or(|lf| crlf <= lf)) {
        "\r\n"
    } else if first_lf.is_some() {
        "\n"
    } else if first_cr.is_some() {
        "\r"
    } else {
        "\n"
    }
}

/// `rewriteLines`: rewrite a delimited data file: keep unselected lines, drop replaced ones
/// (one-based line numbers), append new ones. Written as UTF-8, as the TS `Buffer.from`.
pub(crate) fn rewrite_lines(document: Option<&TextDocument>, drop: &HashSet<usize>, added: &[String]) -> Vec<u8> {
    let newline = document.map_or("\n", detect_newline);
    let mut kept: Vec<String> = match document {
        None => Vec::new(),
        Some(document) => document.lines.iter().filter(|line| !drop.contains(&(line.index + 1))).map(|line| string(document.line_text(line))).collect(),
    };
    if kept.last().is_some_and(String::is_empty) {
        kept.pop();
    }
    kept.extend(added.iter().cloned());
    format!("{}{newline}", kept.join(newline)).into_bytes()
}

/// `MapWorkspaceIndex.heightAt`: map height (the Y coordinate) at a bitmap pixel, the heightmap
/// value divided by ten, as the game reads it. Without a readable 8-bit heightmap of the province
/// map's size, sea level (9.5).
pub(crate) struct HeightSampler {
    heightmap: Option<BmpImage>,
}

impl HeightSampler {
    pub(crate) fn new(index: &MapIndex) -> Self {
        let heightmap = index
            .heightmap_file
            .and_then(|file| BmpImage::decode(&index.file(file).bytes).ok())
            .filter(|decoded| decoded.bits_per_pixel == 8 && index.raster.as_ref().is_some_and(|r| decoded.width == r.width() && decoded.height == r.height()));
        HeightSampler { heightmap }
    }

    pub(crate) fn at(&self, x: f64, y: f64) -> f64 {
        let Some(map) = &self.heightmap else { return 9.5 };
        let px = x.floor().max(0.0).min(f64::from(map.width) - 1.0) as u32;
        let py = y.floor().max(0.0).min(f64::from(map.height) - 1.0) as u32;
        let index = map.palette_index_at(px, py);
        f64::from(map.palette.get(usize::from(index)).map_or(index, |color| color.r)) / 10.0
    }
}

// ---------------------------------------------------------------------------------------------
// Positions

/// Which position tables to plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PositionKind {
    Buildings,
    Units,
    Weather,
}

/// `PositionsRequest.mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PositionsMode {
    Missing,
    Replace,
}

/// `PositionsRequest`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PositionsRequest {
    #[serde(default)]
    pub positions: Option<Vec<PositionKind>>,
    #[serde(default)]
    pub state_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub province_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub region_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub mode: Option<PositionsMode>,
}

impl PositionsRequest {
    fn explicit(&self) -> bool {
        self.state_ids.is_some() || self.province_ids.is_some() || self.region_ids.is_some()
    }
}

const TWO_PI: f64 = std::f64::consts::PI * 2.0;

/// `fixed`: two decimals after rounding to hundredths.
pub(crate) fn fixed(value: f64) -> String {
    to_fixed(js_round(value * 100.0) / 100.0, 2)
}

/// `unitHash`: a deterministic value in [0, 1) from integers, so repeated runs place models
/// identically.
pub(crate) fn unit_hash(values: &[f64]) -> f64 {
    let mut hash: u32 = 2_166_136_261;
    for &value in values {
        // `value & 0xffffffff` is ToInt32; the bit pattern is the same as an unsigned word.
        hash ^= to_int32(value) as u32;
        hash = hash.wrapping_mul(16_777_619);
        hash ^= hash >> 13;
    }
    f64::from(hash) / 4_294_967_296.0
}

/// `ProvinceShape`: pixels of one province with each pixel's 4-step distance to the province
/// border.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProvinceShape {
    pub id: i64,
    pub xs: Vec<i32>,
    pub ys: Vec<i32>,
    pub depth: Vec<i32>,
    pub deepest: usize,
}

/// `provinceShape`.
pub(crate) fn province_shape(raster: &Raster, id: i64) -> Option<ProvinceShape> {
    let geometry = raster.geometry(id)?;
    if geometry.count == 0 {
        return None;
    }
    let (min_x, min_y) = (geometry.min_x as i32, geometry.min_y as i32);
    let width = (geometry.max_x - geometry.min_x + 1) as i32;
    let height = (geometry.max_y - geometry.min_y + 1) as i32;
    let raster_width = raster.width() as usize;
    let mut local = vec![-1i32; (width * height) as usize];
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for y in geometry.min_y..=geometry.max_y {
        for x in geometry.min_x..=geometry.max_x {
            if i64::from(raster.id_at(y as usize * raster_width + x as usize)) == id {
                local[((y as i32 - min_y) * width + (x as i32 - min_x)) as usize] = xs.len() as i32;
                xs.push(x as i32);
                ys.push(y as i32);
            }
        }
    }
    let count = xs.len();
    let mut depth = vec![-1i32; count];
    let mut queue = vec![0usize; count];
    let (mut head, mut tail) = (0, 0);
    let neighbor = |pixel: usize, dx: i32, dy: i32| -> i32 {
        let x = xs[pixel] + dx - min_x;
        let y = ys[pixel] + dy - min_y;
        if x < 0 || y < 0 || x >= width || y >= height {
            return -1;
        }
        local[(y * width + x) as usize]
    };
    for (pixel, pixel_depth) in depth.iter_mut().enumerate() {
        if neighbor(pixel, 1, 0) < 0 || neighbor(pixel, -1, 0) < 0 || neighbor(pixel, 0, 1) < 0 || neighbor(pixel, 0, -1) < 0 {
            *pixel_depth = 0;
            queue[tail] = pixel;
            tail += 1;
        }
    }
    while head < tail {
        let pixel = queue[head];
        head += 1;
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let next = neighbor(pixel, dx, dy);
            if next >= 0 && depth[next as usize] == -1 {
                depth[next as usize] = depth[pixel] + 1;
                queue[tail] = next as usize;
                tail += 1;
            }
        }
    }
    let mut deepest = 0;
    for pixel in 1..count {
        if depth[pixel] > depth[deepest] {
            deepest = pixel;
        }
    }
    Some(ProvinceShape { id, xs, ys, depth, deepest })
}

/// `spreadPoints`: spread points inside a province: the deepest pixel first, then pixels far from
/// the points already chosen while staying away from the border.
pub(crate) fn spread_points(shape: &ProvinceShape, count: f64) -> Vec<(i32, i32)> {
    let total = shape.xs.len();
    let stride = 1usize.max(total / 4000);
    let minimum_depth = 2.min(shape.depth[shape.deepest]);
    let mut candidates: Vec<usize> = (0..total).step_by(stride).filter(|&pixel| shape.depth[pixel] >= minimum_depth).collect();
    if candidates.is_empty() {
        candidates.push(shape.deepest);
    }
    let mut chosen = vec![shape.deepest];
    while (chosen.len() as f64) < count {
        let mut best: Option<usize> = None;
        let mut best_score = -1.0;
        for &candidate in &candidates {
            let mut nearest = f64::INFINITY;
            for &point in &chosen {
                let dx = f64::from(shape.xs[candidate] - shape.xs[point]);
                let dy = f64::from(shape.ys[candidate] - shape.ys[point]);
                nearest = nearest.min(dx * dx + dy * dy);
            }
            let score = nearest.sqrt().min(2.0 + f64::from(shape.depth[candidate]) * 3.0);
            if score > best_score {
                best_score = score;
                best = Some(candidate);
            }
        }
        chosen.push(best.unwrap_or(shape.deepest));
    }
    chosen.iter().map(|&pixel| (shape.xs[pixel], shape.ys[pixel])).collect()
}

/// A coastal contact of `coastPoint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CoastPoint {
    pub x: i32,
    pub y: i32,
    pub dx: i32,
    pub dy: i32,
    pub sea: i64,
}

/// `coastPoint`: a coastal pixel of a land province facing the sea province it borders most.
pub(crate) fn coast_point(raster: &Raster, shape: &ProvinceShape, is_sea: &dyn Fn(i64) -> bool) -> Option<CoastPoint> {
    let (width, height) = (raster.width() as i32, raster.height() as i32);
    // Each sea's contacts as (x, y, dx, dy), in first-touch order of the seas.
    type Contacts = Vec<(i32, i32, i32, i32)>;
    let mut contacts: Vec<(i64, Contacts)> = Vec::new();
    let mut slot: HashMap<i64, usize> = HashMap::new();
    for pixel in 0..shape.xs.len() {
        if shape.depth[pixel] != 0 {
            continue;
        }
        let (x, y) = (shape.xs[pixel], shape.ys[pixel]);
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let nx = (x + dx + width) % width;
            let ny = y + dy;
            if ny < 0 || ny >= height {
                continue;
            }
            let other = i64::from(raster.id_at((ny * width + nx) as usize));
            if other < 0 || !is_sea(other) {
                continue;
            }
            let at = *slot.entry(other).or_insert_with(|| {
                contacts.push((other, Vec::new()));
                contacts.len() - 1
            });
            contacts[at].1.push((x, y, dx, dy));
        }
    }
    contacts.sort_by(|(left_id, left), (right_id, right)| right.len().cmp(&left.len()).then(left_id.cmp(right_id)));
    let (sea, points) = contacts.first()?;
    let (x, y, dx, dy) = points[points.len() / 2];
    Some(CoastPoint { x, y, dx, dy, sea: *sea })
}

/// `floatingHarborPoint`: a sea pixel next to the landing province, staying inside narrow inlets
/// and map edges.
pub(crate) fn floating_harbor_point(raster: &Raster, coast: &CoastPoint) -> Result<(i32, i32), MapError> {
    let (width, height) = (raster.width() as i32, raster.height() as i32);
    for distance in [2, 1] {
        let x = (coast.x + coast.dx * distance + width) % width;
        let y = coast.y + coast.dy * distance;
        if y < 0 || y >= height {
            continue;
        }
        // Keep the same sea association selected from the real coastal contact.
        if i64::from(raster.id_at((y * width + x) as usize)) == coast.sea {
            return Ok((x, y));
        }
    }
    Err(MapError::plain("MAP_FLOATING_HARBOR_WATER_UNAVAILABLE", "The selected coastal contact has no adjacent sea pixel for a floating harbor"))
}

/// `rotationFor`: bitmap y grows downward; map z grows upward.
pub(crate) fn rotation_for(dx: f64, dy: f64) -> f64 {
    (-dy).atan2(dx)
}

/// `BuildingSlot`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BuildingSlot {
    pub name: String,
    pub per_province: bool,
    pub count: f64,
    pub coastal: bool,
}

/// `buildingSlots`: which building models each state and province needs, from definitions or
/// base-game defaults.
pub(crate) fn building_slots(index: &MapIndex) -> Vec<BuildingSlot> {
    let mut slots = Vec::new();
    if !index.building_definitions.is_empty() {
        for (name, definition) in index.building_definitions.iter() {
            if definition.spawn_point.is_some() || definition.show_on_map <= 0.0 {
                continue;
            }
            slots.push(BuildingSlot {
                name: name.clone(),
                per_province: definition.provincial,
                count: definition.show_on_map,
                coastal: definition.only_coastal,
            });
        }
        for (name, point) in index.building_spawn_points.iter() {
            if point.auto_nudged {
                slots.push(BuildingSlot { name: name.clone(), per_province: point.provincial, count: point.max, coastal: point.only_coastal });
            }
        }
    } else {
        for (name, count) in [
            ("arms_factory", 6.0),
            ("industrial_complex", 6.0),
            ("air_base", 1.0),
            ("anti_air_building", 3.0),
            ("synthetic_refinery", 1.0),
            ("fuel_silo", 1.0),
            ("radar_station", 1.0),
            ("nuclear_reactor_spawn", 1.0),
            ("rocket_site_spawn", 1.0),
        ] {
            slots.push(BuildingSlot { name: name.into(), per_province: false, count, coastal: false });
        }
        slots.push(BuildingSlot { name: "dockyard".into(), per_province: false, count: 1.0, coastal: true });
        for name in ["bunker", "supply_node", "special_project_facility_spawn"] {
            slots.push(BuildingSlot { name: name.into(), per_province: true, count: 1.0, coastal: false });
        }
        for name in ["coastal_bunker", "naval_base_spawn", "naval_headquarters", "naval_supply_hub"] {
            slots.push(BuildingSlot { name: name.into(), per_province: true, count: 1.0, coastal: true });
        }
    }
    // Floating harbours are placed like buildings although no definition declares them.
    slots.push(BuildingSlot { name: "floating_harbor".into(), per_province: true, count: 1.0, coastal: true });
    slots.sort_by(|left, right| compare_code_units(&left.name, &right.name));
    slots
}

/// `selectedStates`: indices into `index.states`.
pub(crate) fn selected_states(index: &MapIndex, request: &PositionsRequest) -> Vec<usize> {
    if !request.explicit() {
        return (0..index.states.len()).collect();
    }
    let mut ids: HashSet<i64> = request.state_ids.iter().flatten().copied().collect();
    for &province in request.province_ids.iter().flatten() {
        for &state in index.states_of(province) {
            ids.insert(index.states[state].id);
        }
    }
    (0..index.states.len()).filter(|&state| ids.contains(&index.states[state].id)).collect()
}

/// `selectedProvinces`: ascending ids with geometry.
pub(crate) fn selected_provinces(index: &MapIndex, request: &PositionsRequest) -> Vec<i64> {
    let mut ids: HashSet<i64> = HashSet::new();
    if !request.explicit() {
        ids.extend(index.definitions.iter().filter(|d| d.id > 0).map(|d| d.id));
    } else {
        ids.extend(request.province_ids.iter().flatten().copied());
        for &state_id in request.state_ids.iter().flatten() {
            if let Some(state) = index.state(state_id) {
                ids.extend(state.provinces.iter().copied());
            }
        }
        for &region_id in request.region_ids.iter().flatten() {
            // `regionsById` keeps the first region of an id.
            if let Some(region) = index.regions.iter().find(|region| region.id == region_id) {
                ids.extend(region.provinces.iter().copied());
            }
        }
    }
    let mut ids: Vec<i64> = ids.into_iter().filter(|&id| index.raster.as_ref().is_some_and(|r| r.geometry(id).is_some())).collect();
    ids.sort_unstable();
    ids
}

/// `isSeaProvince`.
pub(crate) fn is_sea_province(index: &MapIndex, id: i64) -> bool {
    index.definition(id).is_some_and(|d| d.kind == "sea")
}

/// Fields of one position row, joined with `;`.
fn row(fields: &[String]) -> String {
    fields.join(";")
}

/// `planBuildingPositions`.
pub(crate) fn plan_building_positions(index: &MapIndex, request: &PositionsRequest, heights: &HeightSampler) -> Result<DerivedFile, MapError> {
    let raster = require_raster(index)?;
    let raster_height = f64::from(raster.height());
    let replace = request.mode == Some(PositionsMode::Replace);
    let states = selected_states(index, request);
    let state_ids: HashSet<i64> = states.iter().map(|&s| index.states[s].id).collect();
    let mut existing: HashMap<(i64, &str), f64> = HashMap::new();
    for record in &index.building_positions {
        *existing.entry((record.state_id, record.building.as_str())).or_insert(0.0) += 1.0;
    }
    let document_id = index.building_positions.first().map(|record| record.document);
    let document = document_id.and_then(|id| index.documents.get(id));
    let mut drop = HashSet::new();
    if replace {
        for record in &index.building_positions {
            if state_ids.contains(&record.state_id) {
                drop.insert(record.line);
            }
        }
    }
    let slots = building_slots(index);
    let mut shapes: HashMap<i64, Option<ProvinceShape>> = HashMap::new();
    let is_sea = |id: i64| is_sea_province(index, id);
    let mut added: Vec<String> = Vec::new();
    let mut sorted = states.clone();
    sorted.sort_by_key(|&s| index.states[s].id);
    for state_index in sorted {
        let state: &StateRecord = &index.states[state_index];
        let mut provinces: Vec<i64> = state.provinces.iter().copied().filter(|&id| !is_sea(id) && raster.geometry(id).is_some()).collect();
        provinces.sort_by(|&left, &right| by_difference(pixel_count(raster, right) - pixel_count(raster, left)).then(left.cmp(&right)));
        if provinces.is_empty() {
            continue;
        }
        let coastal: Vec<i64> = provinces.iter().copied().filter(|&id| index.coastal(id)).collect();
        let capital = state.capital.or_else(|| derived_state_capital(&state.victory_points)).unwrap_or(provinces[0]);
        for slot in &slots {
            let owners: Vec<Option<i64>> = if slot.per_province {
                if slot.coastal { coastal.iter().map(|&id| Some(id)).collect() } else { provinces.iter().map(|&id| Some(id)).collect() }
            } else {
                vec![if slot.coastal { coastal.first().copied() } else { Some(capital) }]
            };
            if !slot.per_province && slot.coastal && coastal.is_empty() {
                continue;
            }
            let have = if replace { 0.0 } else { existing.get(&(state.id, slot.name.as_str())).copied().unwrap_or(0.0) };
            let wanted = slot.count * owners.len() as f64;
            if have >= wanted {
                continue;
            }
            let mut produced = 0.0;
            for province_id in owners.into_iter().flatten() {
                let shape = shapes.entry(province_id).or_insert_with(|| province_shape(raster, province_id));
                let Some(shape) = shape.as_ref() else { continue };
                let per_owner = slot.count;
                if slot.coastal {
                    let Some(coast) = coast_point(raster, shape, &is_sea) else { continue };
                    let mut copy = 0.0;
                    while copy < per_owner && produced < wanted - have {
                        let floating = slot.name == "floating_harbor";
                        // Prefer two pixels offshore, with a verified adjacent-water fallback.
                        let (x, y) = if floating { floating_harbor_point(raster, &coast)? } else { (coast.x, coast.y) };
                        let (fx, fy) = (f64::from(x), f64::from(y));
                        let association = if floating {
                            province_id
                        } else if slot.name.starts_with("naval_base") {
                            coast.sea
                        } else {
                            0
                        };
                        added.push(row(&[
                            state.id.to_string(),
                            slot.name.clone(),
                            fixed(fx),
                            fixed(if floating { 9.5 } else { heights.at(fx, fy) }),
                            fixed(raster_height - 1.0 - fy),
                            fixed(rotation_for(f64::from(coast.dx), f64::from(coast.dy))),
                            association.to_string(),
                        ]));
                        copy += 1.0;
                        produced += 1.0;
                    }
                    continue;
                }
                let points = spread_points(shape, per_owner);
                for (copy, &(x, y)) in points.iter().enumerate() {
                    if produced >= wanted - have {
                        break;
                    }
                    let (fx, fy) = (f64::from(x), f64::from(y));
                    let name_length = slot.name.encode_utf16().count() as f64;
                    added.push(row(&[
                        state.id.to_string(),
                        slot.name.clone(),
                        fixed(fx),
                        fixed(heights.at(fx, fy)),
                        fixed(raster_height - 1.0 - fy),
                        fixed(unit_hash(&[state.id as f64, province_id as f64, copy as f64, name_length]) * TWO_PI),
                        "0".to_string(),
                    ]));
                    produced += 1.0;
                }
            }
        }
    }
    let relative_path =
        document_id.and_then(|id| document_file(index, id)).map_or_else(|| format!("{}/buildings.txt", map_root(index)), |file| file.relative_path.clone());
    // The native building-position reader treats a trailing newline as an empty CSV record.
    let mut content = rewrite_lines(document, &drop, &added);
    if content.ends_with(b"\r\n") {
        content.truncate(content.len() - 2);
    } else if content.ends_with(b"\n") {
        content.truncate(content.len() - 1);
    }
    Ok(DerivedFile::new(index, relative_path, content))
}

/// `planUnitPositions`.
pub(crate) fn plan_unit_positions(index: &MapIndex, request: &PositionsRequest, heights: &HeightSampler) -> Result<DerivedFile, MapError> {
    let raster = require_raster(index)?;
    let (raster_width, raster_height) = (f64::from(raster.width()), f64::from(raster.height()));
    let replace = request.mode == Some(PositionsMode::Replace);
    let provinces = selected_provinces(index, request);
    let selected: HashSet<i64> = provinces.iter().copied().collect();
    let covered: HashSet<i64> = index.unit_positions.iter().filter_map(|record| as_id(record.province_id)).collect();
    let document_id = index.unit_positions.first().map(|record| record.document);
    let document = document_id.and_then(|id| index.documents.get(id));
    let mut drop = HashSet::new();
    if replace {
        for record in &index.unit_positions {
            if as_id(record.province_id).is_some_and(|id| selected.contains(&id)) {
                drop.insert(record.line);
            }
        }
    }
    let mut added: Vec<String> = Vec::new();
    for &id in &provinces {
        if !replace && covered.contains(&id) {
            continue;
        }
        let Some(definition) = index.definition(id) else { continue };
        if definition.kind == "lake" {
            continue;
        }
        let Some(shape) = province_shape(raster, id) else { continue };
        let sea = definition.kind == "sea";
        let cx = f64::from(shape.xs[shape.deepest]);
        let cy = f64::from(shape.ys[shape.deepest]);
        let reach = 1f64.max(6f64.min(f64::from(shape.depth[shape.deepest]) * 0.6));
        let mut neighbors: Vec<i64> = raster.ordered_neighbours(id).to_vec();
        neighbors.sort_unstable();
        let toward = |other: i64| -> (f64, f64) {
            // Every neighbour of the raster has geometry; TS would throw on a missing one.
            let (center_x, center_y) = center(raster, other).unwrap_or((cx, cy));
            let dx = center_x - cx;
            let dy = center_y - cy;
            let length = dx.hypot(dy);
            let length = if length == 0.0 || length.is_nan() { 1.0 } else { length };
            (dx / length, dy / length)
        };
        let offset = fixed(0.2 + unit_hash(&[id as f64]) * 1.0);
        let line = |kind: usize, x: f64, y: f64, rotation: f64| -> String {
            row(&[
                id.to_string(),
                kind.to_string(),
                fixed(x),
                fixed(if sea { 9.5 } else { heights.at(x, y) }),
                fixed(raster_height - 1.0 - y),
                fixed(rotation),
                offset.clone(),
            ])
        };
        let moving: Vec<i64> = neighbors.iter().copied().take(8).collect();
        let landing: Vec<i64> = neighbors.iter().copied().filter(|&other| is_sea_province(index, other) != sea).take(8).collect();
        // Step from the centre toward a direction and stop before leaving the province, so every
        // model stands on its own province even in narrow shapes.
        let place = |added: &mut Vec<String>, kind: usize, dx: f64, dy: f64, distance: f64, rotation: f64| {
            let (mut x, mut y) = (cx, cy);
            let mut travelled = 0.5;
            while travelled <= distance {
                let px = (cx + dx * travelled).floor();
                let py = (cy + dy * travelled).floor();
                if px < 0.0 || py < 0.0 || px >= raster_width || py >= raster_height {
                    break;
                }
                if i64::from(raster.id_at(py as usize * raster.width() as usize + px as usize)) != id {
                    break;
                }
                // Whole pixels: the game and the validator read a position by the pixel it falls in.
                x = px;
                y = py;
                travelled += 0.5;
            }
            added.push(line(kind, x, y, rotation));
        };
        added.push(line(0, cx, cy, 0.0));
        for (position, &other) in moving.iter().enumerate() {
            let (dx, dy) = toward(other);
            place(&mut added, 1 + position, dx, dy, reach, rotation_for(dx, dy));
        }
        let first = moving.first().map_or((1.0, 0.0), |&other| toward(other));
        place(&mut added, 9, -first.0, -first.1, reach * 0.5, rotation_for(first.0, first.1));
        place(&mut added, 10, first.0, first.1, reach * 0.5, rotation_for(-first.0, -first.1));
        for (position, &other) in landing.iter().enumerate() {
            let (dx, dy) = toward(other);
            place(&mut added, 11 + position, dx, dy, reach, rotation_for(dx, dy));
        }
        added.push(line(21, cx, cy, 0.0));
        for (position, &other) in moving.iter().enumerate() {
            let (dx, dy) = toward(other);
            place(&mut added, 22 + position, dx, dy, reach, rotation_for(dx, dy));
        }
        for (position, &other) in landing.iter().enumerate() {
            let (dx, dy) = toward(other);
            place(&mut added, 30 + position, dx, dy, reach, rotation_for(dx, dy));
        }
        place(&mut added, 38, -first.0, -first.1, reach * 0.5, rotation_for(first.0, first.1));
    }
    let relative_path =
        document_id.and_then(|id| document_file(index, id)).map_or_else(|| format!("{}/unitstacks.txt", map_root(index)), |file| file.relative_path.clone());
    let content = rewrite_lines(document, &drop, &added);
    Ok(DerivedFile::new(index, relative_path, content))
}

/// `planWeatherPositions`.
pub(crate) fn plan_weather_positions(index: &MapIndex, request: &PositionsRequest, heights: &HeightSampler) -> Result<DerivedFile, MapError> {
    let raster = require_raster(index)?;
    let raster_height = f64::from(raster.height());
    let replace = request.mode == Some(PositionsMode::Replace);
    let regions: Vec<usize> = (0..index.regions.len()).filter(|&r| request.region_ids.as_ref().is_none_or(|ids| ids.contains(&index.regions[r].id))).collect();
    let selected: HashSet<i64> = regions.iter().map(|&r| index.regions[r].id).collect();
    let covered: HashSet<i64> = index.weather_positions.iter().map(|record| record.strategic_region_id).collect();
    let document_id = index.weather_positions.first().map(|record| record.document);
    let document = document_id.and_then(|id| index.documents.get(id));
    let mut drop = HashSet::new();
    if replace {
        for record in &index.weather_positions {
            if selected.contains(&record.strategic_region_id) {
                drop.insert(record.line);
            }
        }
    }
    let mut added: Vec<String> = Vec::new();
    let mut sorted = regions.clone();
    sorted.sort_by_key(|&r| index.regions[r].id);
    for region_index in sorted {
        let region = &index.regions[region_index];
        if !replace && covered.contains(&region.id) {
            continue;
        }
        let (mut weight, mut sum_x, mut sum_y) = (0.0, 0.0, 0.0);
        for &id in &region.provinces {
            let Some(geometry) = raster.geometry(id) else { continue };
            let count = geometry.count as f64;
            let (center_x, center_y) = (geometry.sum_x as f64 / count, geometry.sum_y as f64 / count);
            weight += count;
            sum_x += center_x * count;
            sum_y += center_y * count;
        }
        if weight == 0.0 {
            continue;
        }
        let (mean_x, mean_y) = (sum_x / weight, sum_y / weight);
        let mut candidates: Vec<i64> = region.provinces.iter().copied().filter(|&id| raster.geometry(id).is_some()).collect();
        let distance = |id: i64| -> f64 {
            let (x, y) = center(raster, id).unwrap_or((f64::NAN, f64::NAN));
            (x - mean_x).hypot(y - mean_y)
        };
        candidates.sort_by(|&left, &right| by_difference(distance(left) - distance(right)).then(left.cmp(&right)));
        let Some(anchor) = candidates.first().copied() else { continue };
        let Some(shape) = province_shape(raster, anchor) else { continue };
        let points = spread_points(&shape, 2.0);
        let small = points[0];
        let large = points.get(1).copied().unwrap_or(small);
        for (point, size) in [(small, "small"), (large, "big")] {
            let (fx, fy) = (f64::from(point.0), f64::from(point.1));
            added.push(row(&[region.id.to_string(), fixed(fx), fixed(heights.at(fx, fy) + 0.4), fixed(raster_height - 1.0 - fy), size.to_string()]));
        }
    }
    let relative_path = document_id
        .and_then(|id| document_file(index, id))
        .map_or_else(|| format!("{}/weatherpositions.txt", map_root(index)), |file| file.relative_path.clone());
    let content = rewrite_lines(document, &drop, &added);
    Ok(DerivedFile::new(index, relative_path, content))
}

/// `planMapPositions`: building, unit-stack and weather positions for a selection, or for the
/// whole map, in that order.
pub fn plan_map_positions(index: &MapIndex, request: &PositionsRequest) -> Result<Vec<DerivedFile>, MapError> {
    let all = [PositionKind::Buildings, PositionKind::Units, PositionKind::Weather];
    let kinds: &[PositionKind] = request.positions.as_deref().unwrap_or(&all);
    let heights = HeightSampler::new(index);
    let mut files = Vec::new();
    if kinds.contains(&PositionKind::Buildings) {
        files.push(plan_building_positions(index, request, &heights)?);
    }
    if kinds.contains(&PositionKind::Units) {
        files.push(plan_unit_positions(index, request, &heights)?);
    }
    if kinds.contains(&PositionKind::Weather) {
        files.push(plan_weather_positions(index, request, &heights)?);
    }
    Ok(files)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::SourceRoots;
    use crate::parse::bmp::{Rgb, encode_bmp};
    use hoi4_core::files::RootKind;

    #[test]
    fn to_fixed_rounds_ties_away_like_javascript() {
        assert_eq!(to_fixed(0.125, 2), "0.13");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(0.25, 1), "0.3");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(-0.0, 2), "0.00");
        assert_eq!(to_fixed(-0.001, 2), "-0.00");
        assert_eq!(to_fixed(-1.125, 2), "-1.13");
        assert_eq!(to_fixed(9.995, 2), "9.99");
        assert_eq!(to_fixed(99.5, 0), "100");
        assert_eq!(to_fixed(0.0076, 5), "0.00760");
        assert_eq!(fixed(-std::f64::consts::PI), "-3.14");
        assert_eq!(fixed(1.0 / 3.0), "0.33");
    }

    #[test]
    fn unit_hash_matches_hand_computed_fnv_steps() {
        // One step: h = (2166136261 ^ 0) * 16777619 mod 2^32 = 0x050C5D1F, then h ^= h >> 13.
        let h: u32 = 2_166_136_261u32.wrapping_mul(16_777_619);
        let h = h ^ (h >> 13);
        assert_eq!(unit_hash(&[0.0]), f64::from(h) / 4_294_967_296.0);
        assert!((0.0..1.0).contains(&unit_hash(&[5.0, 7.0, 1.0, 12.0])));
        assert_eq!(unit_hash(&[-1.0]), unit_hash(&[4_294_967_295.0]));
    }

    fn file(relative: &str, bytes: Vec<u8>) -> ScannedFile {
        ScannedFile {
            absolute_path: String::new(),
            display_path: format!("mod:{relative}"),
            relative_path: relative.to_string(),
            root_kind: RootKind::Mod,
            load_order: 1,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: hoi4_core::canonical::sha256_hex(&bytes),
            bytes,
            shadowed_by: None,
        }
    }

    /// A 12x8 map: land province 1 (x 0..5), land province 2 (x 6..8), sea 3 (x 9..11). States 1
    /// (owner AAA, provinces 1 and 2) and 2 (no owner); region 1 holds every province.
    pub(crate) fn fixture(extra: Vec<ScannedFile>) -> MapIndex {
        let colours = [Rgb { r: 10, g: 0, b: 0 }, Rgb { r: 20, g: 0, b: 0 }, Rgb { r: 30, g: 0, b: 0 }];
        let bmp = encode_bmp(12, 8, 24, &[], |x, _| {
            let c = if x < 6 {
                colours[0]
            } else if x < 9 {
                colours[1]
            } else {
                colours[2]
            };
            [c.r, c.g, c.b]
        });
        let definitions = "0;0;0;0;land;false;unknown;0\n1;10;0;0;land;false;plains;1\n2;20;0;0;land;false;plains;1\n3;30;0;0;sea;false;ocean;0\n";
        let state = "state = { id = 1 name = \"STATE_1\" manpower = 1 state_category = rural history = { owner = AAA victory_points = { 2 5 } } provinces = { 1 2 } }\n";
        let region = "strategic_region = { id = 1 name = \"REGION_1\" provinces = { 1 2 3 } }\n";
        let mut files = vec![
            file("map/provinces.bmp", bmp),
            file("map/definition.csv", definitions.as_bytes().to_vec()),
            file("history/states/1-state.txt", state.as_bytes().to_vec()),
            file("map/strategicregions/1-region.txt", region.as_bytes().to_vec()),
        ];
        files.extend(extra);
        MapIndex::build(files, SourceRoots::default()).unwrap()
    }

    #[test]
    fn plans_units_and_weather_on_a_small_map() {
        let index = fixture(vec![]);
        assert!(index.raster.is_some(), "{:?}", index.diagnostics);
        let files = plan_map_positions(&index, &PositionsRequest::default()).unwrap();
        assert_eq!(files.iter().map(|f| f.relative_path.as_str()).collect::<Vec<_>>(), ["map/buildings.txt", "map/unitstacks.txt", "map/weatherpositions.txt"]);
        let units = String::from_utf8(files[1].content.clone()).unwrap();
        let lines: Vec<&str> = units.lines().collect();
        // Provinces 1, 2 and 3 (sea), 1 + moving + 2 + landing + 1 + moving + landing + 1 each.
        assert!(lines[0].starts_with("1;0;2.00;9.50;5.00;0.00;"), "{}", lines[0]);
        assert!(lines.iter().all(|l| l.split(';').count() == 7));
        assert!(units.ends_with('\n'));
        let weather = String::from_utf8(files[2].content.clone()).unwrap();
        let rows: Vec<&str> = weather.lines().collect();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with("1;") && rows[0].ends_with(";small") && rows[1].ends_with(";big"));
        let buildings = String::from_utf8(files[0].content.clone()).unwrap();
        assert!(!buildings.ends_with('\n'));
        assert!(buildings.contains("1;arms_factory;"));
        assert_eq!(buildings.matches(";arms_factory;").count(), 6);
        // Province 2 borders the sea: a dockyard and a floating harbor two pixels offshore at
        // sea level, associated with its landing province.
        assert!(buildings.contains(";floating_harbor;10.00;9.50;"), "{buildings}");
        assert!(buildings.lines().any(|l| l.starts_with("1;naval_base_spawn;") && l.ends_with(";3")));
        assert_eq!(files[0].before_sha256, None);
    }

    #[test]
    fn keeps_unselected_rows_and_drops_replaced_ones() {
        let existing = "2;0;1.00;1.00;1.00;0.00;0.50\r\n1;0;1.00;1.00;1.00;0.00;0.50\r\n";
        let index = fixture(vec![file("map/unitstacks.txt", existing.as_bytes().to_vec())]);
        let request = PositionsRequest {
            positions: Some(vec![PositionKind::Units]),
            province_ids: Some(vec![1]),
            mode: Some(PositionsMode::Replace),
            ..Default::default()
        };
        let files = plan_map_positions(&index, &request).unwrap();
        assert_eq!(files.len(), 1);
        let text = String::from_utf8(files[0].content.clone()).unwrap();
        assert!(text.starts_with("2;0;1.00;1.00;1.00;0.00;0.50\r\n1;0;2.00;"));
        assert!(!text.contains("\r\n1;0;1.00"));
        assert!(text.ends_with("\r\n"));
        assert_eq!(files[0].before_sha256.as_deref(), Some(hoi4_core::canonical::sha256_hex(existing.as_bytes()).as_str()));
    }

    #[test]
    fn shape_depth_and_spread() {
        let index = fixture(vec![]);
        let raster = index.raster.as_ref().unwrap();
        let shape = province_shape(raster, 1).unwrap();
        assert_eq!(shape.xs.len(), 48);
        assert_eq!(shape.depth[shape.deepest], 2);
        let points = spread_points(&shape, 3.0);
        assert_eq!(points.len(), 3);
        assert_eq!(points[0], (shape.xs[shape.deepest], shape.ys[shape.deepest]));
        assert!(province_shape(raster, 99).is_none());
        let coast = coast_point(raster, &province_shape(raster, 2).unwrap(), &|id| id == 3).unwrap();
        assert_eq!((coast.x, coast.dx, coast.dy, coast.sea), (8, 1, 0, 3));
        assert_eq!(floating_harbor_point(raster, &coast).unwrap(), (10, coast.y));
    }
}
