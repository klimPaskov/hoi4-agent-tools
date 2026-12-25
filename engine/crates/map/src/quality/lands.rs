//! Natural lands: the land provinces of a map cut into the pieces its ground suggests.
//!
//! Ported from `src/hoi4_agent_tools/map/natural-lands.ts`, commit `b55a8aad`.
//!
//! Lines run where neighbouring provinces are split by a major river, a crest or a change of
//! terrain class; open country without such lines is cut into drainage basins (each province
//! drains to its lowest neighbour, coasts and lakes are sinks), and fragments below a minimum
//! size join the neighbour across their weakest line. The result is deterministic for the same
//! map and options.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use hoi4_core::canonical::compare_code_units;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::border::{BorderPlane, KIND_LAKE, KIND_LAND, KIND_SEA};
use super::input::{SkippedInput, border_quality_input_from_index};
use super::round;
use crate::model::{MapError, MapIndex};
use crate::parse::script::{assignments, with_script};

/// `NATURAL_LAND_KINDS`.
pub const NATURAL_LAND_KINDS: [&str; 6] = ["basin", "range", "forest", "marsh", "desert", "plains"];
/// `NATURAL_TERRAIN_CLASSES`.
pub const NATURAL_TERRAIN_CLASSES: [&str; 5] = ["open", "forest", "upland", "marsh", "desert"];

/// Highest `rivers.bmp` index that is a river width; higher indices are land and water.
const RIVER_WIDTH_MAX_INDEX: u8 = 11;
/// `walls` plane value of a wall.
const WALL_VALUE: u8 = 255;
const MAX_PROVINCES: usize = 65_535;

const STRENGTH_IMPASSABLE: f64 = 2.0;
const STRENGTH_RIVER: f64 = 1.0;
const STRENGTH_CREST: f64 = 1.0;
const STRENGTH_TERRAIN: f64 = 0.5;
const STRENGTH_DIVIDE: f64 = 0.2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TerrainClass {
    Open,
    Forest,
    Upland,
    Marsh,
    Desert,
}

impl TerrainClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Forest => "forest",
            Self::Upland => "upland",
            Self::Marsh => "marsh",
            Self::Desert => "desert",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "forest" => Some(Self::Forest),
            "upland" => Some(Self::Upland),
            "marsh" => Some(Self::Marsh),
            "desert" => Some(Self::Desert),
            _ => None,
        }
    }
}

/// Class priority when a land's provinces disagree.
const CLASS_PRIORITY: [TerrainClass; 5] = [TerrainClass::Upland, TerrainClass::Forest, TerrainClass::Marsh, TerrainClass::Desert, TerrainClass::Open];

/// `NATURAL_TERRAIN_CLASS_DEFAULTS`: the class of a provincial terrain category; any other
/// category is open ground.
fn default_class(terrain: &str) -> TerrainClass {
    match terrain {
        "desert" => TerrainClass::Desert,
        "forest" | "jungle" => TerrainClass::Forest,
        "hills" | "mountain" => TerrainClass::Upland,
        "marsh" => TerrainClass::Marsh,
        _ => TerrainClass::Open,
    }
}

/// `NaturalLandsOptions`: every field optional. A value outside its range is refused with
/// `MAP_NATURAL_LANDS_OPTION_INVALID`.
#[derive(Clone, Debug, Default)]
pub struct NaturalLandsOptions {
    /// Lands smaller than this many provinces merge across their weakest line. Default 6.
    pub min_provinces: Option<f64>,
    /// Drainage basins smaller than this merge over their lowest pass. Default `min_provinces`.
    pub min_basin_provinces: Option<f64>,
    /// Basins larger than this split at branch points of their drainage tree. Default none.
    pub max_basin_provinces: Option<f64>,
    /// `rivers.bmp` width index from which a river is major (up to 11). Default 6.
    pub river_major_index: Option<f64>,
    /// Share of a border's pixel edges that must touch a major river pixel. Default 0.4.
    pub river_share: Option<f64>,
    /// Mean border height above the higher province's mean height that makes a crest. Default 3.5.
    pub crest_excess: Option<f64>,
    /// Let crests between two upland provinces cut ranges apart. Default false.
    pub split_ranges_at_crests: Option<bool>,
    /// Class of provincial terrain categories, over the defaults (for example a mod's own types).
    pub terrain_classes: Vec<(String, String)>,
}

impl NaturalLandsOptions {
    /// The options of a request (`naturalLandOptionsSchema`, already checked by the schema).
    pub fn from_value(value: &Value) -> Self {
        let number = |key: &str| value.get(key).and_then(Value::as_f64);
        Self {
            min_provinces: number("minProvinces"),
            min_basin_provinces: number("minBasinProvinces"),
            max_basin_provinces: number("maxBasinProvinces"),
            river_major_index: number("riverMajorIndex"),
            river_share: number("riverShare"),
            crest_excess: number("crestExcess"),
            split_ranges_at_crests: value.get("splitRangesAtCrests").and_then(Value::as_bool),
            terrain_classes: value
                .get("terrainClasses")
                .and_then(Value::as_object)
                .map(|map| map.iter().map(|(name, class)| (name.clone(), class.as_str().unwrap_or_default().to_string())).collect())
                .unwrap_or_default(),
        }
    }
}

/// `ResolvedNaturalLandsOptions`.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedNaturalLandsOptions {
    pub min_provinces: usize,
    pub min_basin_provinces: usize,
    pub max_basin_provinces: Option<usize>,
    pub river_major_index: u8,
    pub river_share: f64,
    pub crest_excess: f64,
    pub split_ranges_at_crests: bool,
    pub terrain_classes: BTreeMap<String, TerrainClass>,
}

fn invalid(option: &str, message: String, value: Value) -> MapError {
    MapError::new("MAP_NATURAL_LANDS_OPTION_INVALID", message, json!({ "option": option, "value": value }))
}

fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// `resolveNaturalLandsOptions`.
pub fn resolve_natural_lands_options(options: &NaturalLandsOptions) -> Result<ResolvedNaturalLandsOptions, MapError> {
    let min_provinces = options.min_provinces.unwrap_or(6.0);
    let min_basin_provinces = options.min_basin_provinces.unwrap_or(min_provinces);
    let river_major_index = options.river_major_index.unwrap_or(6.0);
    let river_share = options.river_share.unwrap_or(0.4);
    let crest_excess = options.crest_excess.unwrap_or(3.5);
    for (name, value, minimum, maximum) in [
        ("minProvinces", min_provinces, 1.0, 10_000.0),
        ("minBasinProvinces", min_basin_provinces, 1.0, 10_000.0),
        ("riverMajorIndex", river_major_index, 0.0, f64::from(RIVER_WIDTH_MAX_INDEX)),
    ] {
        if !is_integer(value) || value < minimum || value > maximum {
            return Err(invalid(name, format!("{name} must be an integer from {minimum} to {maximum}"), json!(value)));
        }
    }
    if let Some(maximum) = options.max_basin_provinces
        && (!is_integer(maximum) || maximum < 2.0 * min_basin_provinces || maximum > 100_000.0)
    {
        return Err(invalid("maxBasinProvinces", "maxBasinProvinces must be an integer from twice minBasinProvinces to 100000".to_string(), json!(maximum)));
    }
    if !river_share.is_finite() || river_share <= 0.0 || river_share > 1.0 {
        return Err(invalid("riverShare", "riverShare must be above 0 and at most 1".to_string(), json!(river_share)));
    }
    if !crest_excess.is_finite() || crest_excess <= 0.0 || crest_excess > 255.0 {
        return Err(invalid("crestExcess", "crestExcess must be above 0 and at most 255".to_string(), json!(crest_excess)));
    }
    let mut named: Vec<&(String, String)> = options.terrain_classes.iter().collect();
    named.sort_by(|a, b| compare_code_units(&a.0, &b.0));
    let mut terrain_classes = BTreeMap::new();
    for (name, value) in named {
        let Some(class) = TerrainClass::parse(value) else {
            return Err(invalid("terrainClasses", format!("Terrain class of {name} is not a known class"), json!(value)));
        };
        terrain_classes.insert(name.to_lowercase(), class);
    }
    Ok(ResolvedNaturalLandsOptions {
        min_provinces: min_provinces as usize,
        min_basin_provinces: min_basin_provinces as usize,
        max_basin_provinces: options.max_basin_provinces.map(|m| m as usize),
        river_major_index: river_major_index as u8,
        river_share,
        crest_excess,
        split_ranges_at_crests: options.split_ranges_at_crests.unwrap_or(false),
        terrain_classes,
    })
}

#[derive(Debug)]
pub struct NaturalLandsInput<'a> {
    pub width: usize,
    pub height: usize,
    /// Province id per pixel, row-major from the top left; negative where unknown.
    pub province_ids: &'a [i32],
    /// Kind per province id, `KIND_*`.
    pub province_kinds: Vec<u8>,
    /// Provincial terrain category per province id (`definition.csv`), empty when unknown.
    pub province_terrain: Vec<String>,
    pub heights: Option<BorderPlane<'a>>,
    pub rivers: Option<BorderPlane<'a>>,
    /// Barrier plane where 255 is a wall; a border on a wall is impassable.
    pub walls: Option<BorderPlane<'a>>,
    /// Province pairs joined by an `impassable` row of `adjacencies.csv`.
    pub impassable_pairs: Vec<(i64, i64)>,
    /// Impassable land (the provinces of `impassable = yes` states).
    pub impassable_provinces: Vec<i64>,
}

/// The line between a land and one neighbouring land, as border pixel edges per kind.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NaturalLandLine {
    pub land: String,
    /// Pixel edges shared with the neighbour.
    pub length: u64,
    /// Pixel edges on borders that follow a major river.
    pub river: u64,
    /// Pixel edges on borders along a crest.
    pub crest: u64,
    /// Pixel edges on borders where the terrain class changes.
    pub terrain: u64,
    /// Pixel edges on impassable borders: an impassable adjacency, impassable land or a wall.
    pub impassable: u64,
    /// Pixel edges on borders with none of these: a drainage divide.
    pub divide: u64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NaturalLand {
    pub id: String,
    pub kind: &'static str,
    pub provinces: Vec<usize>,
    pub pixels: u64,
    /// Touches the sea.
    pub coast: bool,
    /// Touches a lake.
    pub lake_shore: bool,
    /// Pixel mean of the heightmap, null without one.
    pub mean_height: Option<f64>,
    /// Share of provinces per provincial terrain category.
    pub terrain: Map<String, Value>,
    pub lines: Vec<NaturalLandLine>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct LandsInputs {
    pub heights: bool,
    pub rivers: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NaturalLandsResult {
    pub schema_version: u32,
    pub options: ResolvedNaturalLandsOptions,
    pub inputs: LandsInputs,
    pub land_provinces: usize,
    pub counts: Map<String, Value>,
    /// Lands still below `minProvinces` because they have no land neighbour, such as islands.
    pub undersized: Vec<String>,
    pub lands: Vec<NaturalLand>,
}

const PAIR_RIVER: u8 = 1;
const PAIR_CREST: u8 = 2;
const PAIR_TERRAIN: u8 = 4;
const PAIR_CUT: u8 = 8;
const PAIR_IMPASSABLE: u8 = 16;
const PAIR_LINES: u8 = PAIR_RIVER | PAIR_CREST | PAIR_TERRAIN | PAIR_IMPASSABLE;

/// Province-pair evidence from one pass over the raster.
struct PairTable {
    a: Vec<i32>,
    b: Vec<i32>,
    length: Vec<u32>,
    /// Mean height along the border pixels (0 without a heightmap).
    pass: Vec<f64>,
    flags: Vec<u8>,
}

impl PairTable {
    fn count(&self) -> usize {
        self.a.len()
    }
}

struct ProvinceFacts {
    land: Vec<u8>,
    pixels: Vec<u32>,
    mean_height: Vec<f64>,
    coast: Vec<u8>,
    lake: Vec<u8>,
    class_of: Vec<TerrainClass>,
}

fn class_of_terrain(terrain: &str, overrides: &BTreeMap<String, TerrainClass>) -> TerrainClass {
    let key = terrain.to_lowercase();
    overrides.get(&key).copied().unwrap_or_else(|| default_class(&key))
}

fn input_invalid(message: String, details: Value) -> MapError {
    MapError::new("MAP_NATURAL_LANDS_INPUT_INVALID", message, details)
}

fn scan_raster(input: &NaturalLandsInput, options: &ResolvedNaturalLandsOptions) -> Result<(ProvinceFacts, PairTable), MapError> {
    let (width, height) = (input.width, input.height);
    let province_ids = input.province_ids;
    let count = input.province_kinds.len();
    if province_ids.len() != width * height {
        return Err(input_invalid(
            "The province raster does not match its dimensions".into(),
            json!({ "width": width, "height": height, "length": province_ids.len() }),
        ));
    }
    if count > MAX_PROVINCES + 1 {
        return Err(input_invalid(format!("Natural lands support province ids up to {MAX_PROVINCES}"), json!({ "provinces": count })));
    }
    for (name, plane) in [("heights", &input.heights), ("rivers", &input.rivers), ("walls", &input.walls)] {
        if let Some(plane) = plane
            && (plane.width() != width || plane.height() != height)
        {
            return Err(input_invalid(
                format!("The {name} plane must match the province raster size"),
                json!({ "plane": name, "width": plane.width(), "height": plane.height() }),
            ));
        }
    }
    let mut land = vec![0u8; count];
    let mut coast = vec![0u8; count];
    let mut lake = vec![0u8; count];
    let mut pixels = vec![0u32; count];
    let mut height_sum = vec![0f64; count];
    let kind_of = |id: i32| -> u8 { if id >= 0 && (id as usize) < count { input.province_kinds[id as usize] } else { 0 } };
    let mut pair_a: Vec<i32> = Vec::with_capacity(4_096);
    let mut pair_b: Vec<i32> = Vec::with_capacity(4_096);
    let mut pair_length: Vec<u32> = Vec::with_capacity(4_096);
    let mut pair_river: Vec<u32> = Vec::with_capacity(4_096);
    let mut pair_height: Vec<f64> = Vec::with_capacity(4_096);
    let mut pair_wall: Vec<u32> = Vec::with_capacity(4_096);
    let mut slots: HashMap<u32, usize> = HashMap::new();
    let major_index = options.river_major_index;
    let major = |value: u8| value >= major_index && value <= RIVER_WIDTH_MAX_INDEX;
    let mut height_rows = [vec![0u8; width], vec![0u8; width]];
    let mut river_rows = [vec![0u8; width], vec![0u8; width]];
    let mut wall_rows = [vec![0u8; width], vec![0u8; width]];
    // Bit 1: the edge touches a major river pixel; bit 2: a wall pixel.
    let marks_of = |river_a: u8, river_b: u8, wall_a: u8, wall_b: u8| -> u8 {
        u8::from(major(river_a) || major(river_b)) | (u8::from(wall_a == WALL_VALUE || wall_b == WALL_VALUE) << 1)
    };
    let mut visit = |a: i32, b: i32, height_a: u8, height_b: u8, marks: u8| {
        if a == b {
            return;
        }
        let (kind_a, kind_b) = (kind_of(a), kind_of(b));
        if kind_a == KIND_LAND && kind_b == KIND_LAND {
            let (low, high) = if a < b { (a, b) } else { (b, a) };
            let key = low as u32 * 65_536 + high as u32;
            let slot = *slots.entry(key).or_insert_with(|| {
                pair_a.push(low);
                pair_b.push(high);
                pair_length.push(0);
                pair_river.push(0);
                pair_height.push(0.0);
                pair_wall.push(0);
                pair_a.len() - 1
            });
            pair_length[slot] += 1;
            if marks & 1 != 0 {
                pair_river[slot] += 1;
            }
            if marks & 2 != 0 {
                pair_wall[slot] += 1;
            }
            pair_height[slot] += (f64::from(height_a) + f64::from(height_b)) / 2.0;
            return;
        }
        if kind_a == KIND_LAND {
            if kind_b == KIND_SEA {
                coast[a as usize] = 1;
            } else if kind_b == KIND_LAKE {
                lake[a as usize] = 1;
            }
        } else if kind_b == KIND_LAND {
            if kind_a == KIND_SEA {
                coast[b as usize] = 1;
            } else if kind_a == KIND_LAKE {
                lake[b as usize] = 1;
            }
        }
    };
    let read_rows = |y: usize, slot: usize, heights: &mut [Vec<u8>; 2], rivers: &mut [Vec<u8>; 2], walls: &mut [Vec<u8>; 2]| {
        if let Some(plane) = &input.heights {
            plane.read_row(y, &mut heights[slot]);
        }
        if let Some(plane) = &input.rivers {
            plane.read_row(y, &mut rivers[slot]);
        }
        if let Some(plane) = &input.walls {
            plane.read_row(y, &mut walls[slot]);
        }
    };
    read_rows(0, 0, &mut height_rows, &mut river_rows, &mut wall_rows);
    let mut here = 0usize;
    for y in 0..height {
        let next = 1 - here;
        if y + 1 < height {
            read_rows(y + 1, next, &mut height_rows, &mut river_rows, &mut wall_rows);
        }
        let (heights_here, heights_next) = (&height_rows[here], &height_rows[next]);
        let (rivers_here, rivers_next) = (&river_rows[here], &river_rows[next]);
        let (walls_here, walls_next) = (&wall_rows[here], &wall_rows[next]);
        let row_start = y * width;
        for x in 0..width {
            let pixel = row_start + x;
            let id = province_ids[pixel];
            if kind_of(id) == KIND_LAND {
                land[id as usize] = 1;
                pixels[id as usize] += 1;
                height_sum[id as usize] += f64::from(heights_here[x]);
            }
            let east = if x == width - 1 { 0 } else { x + 1 };
            let east_id = province_ids[row_start + east];
            if east_id != id {
                visit(id, east_id, heights_here[x], heights_here[east], marks_of(rivers_here[x], rivers_here[east], walls_here[x], walls_here[east]));
            }
            if y + 1 < height {
                let south_id = province_ids[pixel + width];
                if south_id != id {
                    visit(id, south_id, heights_here[x], heights_next[x], marks_of(rivers_here[x], rivers_next[x], walls_here[x], walls_next[x]));
                }
            }
        }
        here = next;
    }
    let mut mean_height = vec![0f64; count];
    let mut class_of = vec![TerrainClass::Open; count];
    for id in 0..count {
        if pixels[id] > 0 {
            mean_height[id] = height_sum[id] / f64::from(pixels[id]);
        }
        class_of[id] = class_of_terrain(input.province_terrain.get(id).map_or("", String::as_str), &options.terrain_classes);
    }
    let mut impassable_land = vec![0u8; count];
    for &province in &input.impassable_provinces {
        if province >= 0 && (province as usize) < count {
            impassable_land[province as usize] = 1;
        }
    }
    let mut impassable_rows: HashSet<i64> = HashSet::new();
    for &(from, to) in &input.impassable_pairs {
        if from >= 0 && to >= 0 {
            impassable_rows.insert(from.min(to) * 65_536 + from.max(to));
        }
    }
    // Order pairs by (low, high) so every later walk is deterministic.
    let mut order: Vec<usize> = (0..pair_a.len()).collect();
    order.sort_by(|&x, &y| pair_a[x].cmp(&pair_a[y]).then(pair_b[x].cmp(&pair_b[y])));
    let mut table = PairTable { a: Vec::new(), b: Vec::new(), length: Vec::new(), pass: Vec::new(), flags: Vec::new() };
    for from in order {
        let (a, b) = (pair_a[from], pair_b[from]);
        let length = pair_length[from];
        let pass = pair_height[from] / f64::from(length);
        let mut flags = 0u8;
        if input.rivers.is_some() && f64::from(pair_river[from]) / f64::from(length) >= options.river_share {
            flags |= PAIR_RIVER;
        }
        if input.heights.is_some() && pass - mean_height[a as usize].max(mean_height[b as usize]) >= options.crest_excess {
            flags |= PAIR_CREST;
        }
        if class_of[a as usize] != class_of[b as usize] {
            flags |= PAIR_TERRAIN;
        }
        // An impassable row, the edge of impassable land (a border inside it is not), or a wall.
        if impassable_rows.contains(&(i64::from(a) * 65_536 + i64::from(b)))
            || impassable_land[a as usize] != impassable_land[b as usize]
            || (input.walls.is_some() && f64::from(pair_wall[from]) / f64::from(length) >= options.river_share)
        {
            flags |= PAIR_IMPASSABLE;
        }
        let both_upland = class_of[a as usize] == TerrainClass::Upland && class_of[b as usize] == TerrainClass::Upland;
        if flags & (PAIR_RIVER | PAIR_TERRAIN | PAIR_IMPASSABLE) != 0 || (flags & PAIR_CREST != 0 && (options.split_ranges_at_crests || !both_upland)) {
            flags |= PAIR_CUT;
        }
        table.a.push(a);
        table.b.push(b);
        table.length.push(length);
        table.pass.push(pass);
        table.flags.push(flags);
    }
    Ok((ProvinceFacts { land, pixels, mean_height, coast, lake, class_of }, table))
}

/// Land neighbours of every province with the pair index of the shared border.
struct Adjacency {
    offsets: Vec<usize>,
    to: Vec<usize>,
    pair: Vec<usize>,
}

fn build_adjacency(count: usize, pairs: &PairTable) -> Adjacency {
    let mut offsets = vec![0usize; count + 1];
    for i in 0..pairs.count() {
        offsets[pairs.a[i] as usize + 1] += 1;
        offsets[pairs.b[i] as usize + 1] += 1;
    }
    for i in 0..count {
        offsets[i + 1] += offsets[i];
    }
    let mut cursor = offsets[..count].to_vec();
    let mut to = vec![0usize; offsets[count]];
    let mut pair = vec![0usize; offsets[count]];
    // Pairs are sorted by (low, high), so each row is filled in ascending neighbour order per side.
    for i in 0..pairs.count() {
        let (a, b) = (pairs.a[i] as usize, pairs.b[i] as usize);
        to[cursor[a]] = b;
        pair[cursor[a]] = i;
        cursor[a] += 1;
        to[cursor[b]] = a;
        pair[cursor[b]] = i;
        cursor[b] += 1;
    }
    Adjacency { offsets, to, pair }
}

/// A binary min-heap of `[size, key, group]` entries, ordered by size then key.
#[derive(Default)]
struct GroupHeap {
    items: Vec<[usize; 3]>,
}

impl GroupHeap {
    fn less(x: &[usize; 3], y: &[usize; 3]) -> bool {
        x[0] < y[0] || (x[0] == y[0] && x[1] < y[1])
    }

    fn push(&mut self, item: [usize; 3]) {
        self.items.push(item);
        let mut i = self.items.len() - 1;
        while i > 0 {
            let parent = (i - 1) >> 1;
            if !Self::less(&self.items[i], &self.items[parent]) {
                break;
            }
            self.items.swap(i, parent);
            i = parent;
        }
    }

    fn pop(&mut self) -> Option<[usize; 3]> {
        if self.items.is_empty() {
            return None;
        }
        let top = self.items[0];
        let last = self.items.pop().expect("a non-empty heap");
        if !self.items.is_empty() {
            self.items[0] = last;
            let mut i = 0usize;
            loop {
                let left = 2 * i + 1;
                let right = left + 1;
                let mut smallest = i;
                if left < self.items.len() && Self::less(&self.items[left], &self.items[smallest]) {
                    smallest = left;
                }
                if right < self.items.len() && Self::less(&self.items[right], &self.items[smallest]) {
                    smallest = right;
                }
                if smallest == i {
                    break;
                }
                self.items.swap(i, smallest);
                i = smallest;
            }
        }
        Some(top)
    }
}

/// What two groups share: border length, length-weighted line strength, and the lowest pass.
#[derive(Clone, Copy)]
struct Shared {
    length: f64,
    strength: f64,
    pass: f64,
    /// Pixel edges on impassable borders: groups that share any never merge.
    impassable: f64,
}

fn pair_strength(flags: u8) -> f64 {
    if flags & PAIR_IMPASSABLE != 0 {
        return STRENGTH_IMPASSABLE;
    }
    let mut strength = STRENGTH_DIVIDE;
    if flags & PAIR_RIVER != 0 {
        strength = strength.max(STRENGTH_RIVER);
    }
    if flags & PAIR_CREST != 0 {
        strength = strength.max(STRENGTH_CREST);
    }
    if flags & PAIR_TERRAIN != 0 {
        strength = strength.max(STRENGTH_TERRAIN);
    }
    strength
}

/// How a merge picks the neighbour a small group joins.
enum MergePolicy<'a> {
    /// Drainage basins merge over their lowest pass, inside one piece.
    Basin { component: &'a [usize] },
    /// Lands merge across their weakest line.
    Land,
}

impl MergePolicy<'_> {
    fn eligible(&self, group: usize, other: usize) -> bool {
        match self {
            Self::Basin { component } => component[group] == component[other],
            Self::Land => true,
        }
    }

    /// Whether candidate `x` ranks before the best so far, `y`.
    fn better(&self, keys: &[usize], (x_group, x): (usize, &Shared), (y_group, y): (usize, &Shared)) -> bool {
        match self {
            Self::Basin { .. } => x.pass < y.pass || (x.pass == y.pass && (x.length > y.length || (x.length == y.length && keys[x_group] < keys[y_group]))),
            Self::Land => {
                let x_strength = x.strength / x.length;
                let y_strength = y.strength / y.length;
                x_strength < y_strength || (x_strength == y_strength && (x.length > y.length || (x.length == y.length && keys[x_group] < keys[y_group])))
            }
        }
    }
}

/// An insertion-ordered row of neighbours, as a TypeScript `Map` keeps it.
type Row = Vec<(usize, Shared)>;

fn add_shared(row: &mut Row, other: usize, shared: Shared) {
    match row.iter_mut().find(|(key, _)| *key == other) {
        None => row.push((other, shared)),
        Some((_, entry)) => {
            entry.length += shared.length;
            entry.strength += shared.strength;
            entry.pass = entry.pass.min(shared.pass);
            entry.impassable += shared.impassable;
        }
    }
}

/// Groups of provinces that merge into neighbours: every merge joins the smallest group below the
/// minimum (ties by smallest province id) into the neighbour the policy chooses.
struct GroupGraph {
    members: Vec<Vec<usize>>,
    key: Vec<usize>,
    alive: Vec<bool>,
    adjacent: Vec<Row>,
}

impl GroupGraph {
    fn new(groups: &[Vec<usize>], group_of: &[i32], pairs: &PairTable) -> Self {
        let members: Vec<Vec<usize>> = groups.to_vec();
        let key = groups.iter().map(|group| group.iter().copied().min().unwrap_or(usize::MAX)).collect();
        let mut graph = Self { members, key, alive: vec![true; groups.len()], adjacent: vec![Vec::new(); groups.len()] };
        for i in 0..pairs.count() {
            let x = group_of[pairs.a[i] as usize];
            let y = group_of[pairs.b[i] as usize];
            if x < 0 || y < 0 || x == y {
                continue;
            }
            let length = f64::from(pairs.length[i]);
            let shared = Shared {
                length,
                strength: pair_strength(pairs.flags[i]) * length,
                pass: pairs.pass[i],
                impassable: if pairs.flags[i] & PAIR_IMPASSABLE != 0 { length } else { 0.0 },
            };
            add_shared(&mut graph.adjacent[x as usize], y as usize, shared);
            add_shared(&mut graph.adjacent[y as usize], x as usize, shared);
        }
        graph
    }

    fn merge(&mut self, into: usize, from: usize) {
        let moved = std::mem::take(&mut self.members[from]);
        self.members[into].extend(moved);
        self.key[into] = self.key[into].min(self.key[from]);
        self.alive[from] = false;
        self.adjacent[into].retain(|(other, _)| *other != from);
        let row = std::mem::take(&mut self.adjacent[from]);
        for (other, shared) in row {
            if other == into {
                continue;
            }
            add_shared(&mut self.adjacent[into], other, shared);
            self.adjacent[other].retain(|(key, _)| *key != from);
            add_shared(&mut self.adjacent[other], into, shared);
        }
    }

    /// Merges every group below `minimum` into the neighbour `policy` ranks first, smallest
    /// first. Groups with no eligible neighbour stay as they are; groups that share an impassable
    /// border are never eligible.
    fn merge_small(&mut self, minimum: usize, policy: &MergePolicy) {
        let mut heap = GroupHeap::default();
        for group in 0..self.members.len() {
            if self.alive[group] && self.members[group].len() < minimum {
                heap.push([self.members[group].len(), self.key[group], group]);
            }
        }
        while let Some([size, _, group]) = heap.pop() {
            if !self.alive[group] || self.members[group].len() != size || size >= minimum {
                continue;
            }
            let mut best: Option<(usize, Shared)> = None;
            for &(candidate, shared) in &self.adjacent[group] {
                if !self.alive[candidate] || shared.impassable > 0.0 || !policy.eligible(group, candidate) {
                    continue;
                }
                if best.as_ref().is_none_or(|(best_group, best_shared)| policy.better(&self.key, (candidate, &shared), (*best_group, best_shared))) {
                    best = Some((candidate, shared));
                }
            }
            let Some((target, _)) = best else { continue };
            self.merge(target, group);
            if self.members[target].len() < minimum {
                heap.push([self.members[target].len(), self.key[target], target]);
            }
        }
    }

    fn groups(&self) -> Vec<Vec<usize>> {
        (0..self.members.len())
            .filter(|&group| self.alive[group])
            .map(|group| {
                let mut members = self.members[group].clone();
                members.sort_unstable();
                members
            })
            .collect()
    }
}

fn connected_components(
    provinces: &[usize],
    adjacency: &Adjacency,
    joined: &dyn Fn(usize) -> bool,
    inside: &dyn Fn(usize) -> bool,
    component_of: &mut [i32],
    first: usize,
) -> Vec<Vec<usize>> {
    let mut components: Vec<Vec<usize>> = Vec::new();
    for &start in provinces {
        if component_of[start] >= 0 {
            continue;
        }
        let id = (first + components.len()) as i32;
        let mut component = Vec::new();
        let mut stack = vec![start];
        component_of[start] = id;
        while let Some(province) = stack.pop() {
            component.push(province);
            for slot in adjacency.offsets[province]..adjacency.offsets[province + 1] {
                let other = adjacency.to[slot];
                if component_of[other] >= 0 || !inside(other) || !joined(adjacency.pair[slot]) {
                    continue;
                }
                component_of[other] = id;
                stack.push(other);
            }
        }
        component.sort_unstable();
        components.push(component);
    }
    components
}

/// Splits every piece that holds both ends of an impassable border (joined around the end of the
/// line) between the two ends: each province goes to the end it is fewer steps from within the
/// piece, the lower end on a tie, until no piece holds both ends of one.
fn separate_impassable(
    components: Vec<Vec<usize>>,
    adjacency: &Adjacency,
    pairs: &PairTable,
    joined: &dyn Fn(usize) -> bool,
    component_of: &mut [i32],
) -> Vec<Vec<usize>> {
    let impassable: Vec<usize> = (0..pairs.count()).filter(|&i| pairs.flags[i] & PAIR_IMPASSABLE != 0).collect();
    if impassable.is_empty() {
        return components;
    }
    let mut result: Vec<Vec<usize>> = Vec::new();
    let mut work: VecDeque<Vec<usize>> = components.iter().cloned().collect();
    let mut next_id = components.len() as i32;
    let mut distance = vec![-1i32; component_of.len()];
    let mut side = vec![-1i32; component_of.len()];
    while let Some(piece) = work.pop_front() {
        let id = component_of[piece[0]];
        let clash = impassable.iter().copied().find(|&pair| component_of[pairs.a[pair] as usize] == id && component_of[pairs.b[pair] as usize] == id);
        let Some(clash) = clash else {
            result.push(piece);
            continue;
        };
        let ends = [pairs.a[clash] as usize, pairs.b[clash] as usize];
        for &province in &piece {
            distance[province] = -1;
            side[province] = -1;
        }
        let mut frontier: Vec<usize> = Vec::new();
        for (position, &end) in ends.iter().enumerate() {
            distance[end] = 0;
            side[end] = position as i32;
            frontier.push(end);
        }
        let mut step = 1;
        while !frontier.is_empty() {
            let mut next: Vec<usize> = Vec::new();
            // Visit in end order so the lower end wins a tie.
            for &province in &frontier {
                for slot in adjacency.offsets[province]..adjacency.offsets[province + 1] {
                    let other = adjacency.to[slot];
                    if component_of[other] != id || distance[other] >= 0 || !joined(adjacency.pair[slot]) {
                        continue;
                    }
                    distance[other] = step;
                    side[other] = side[province];
                    next.push(other);
                }
            }
            frontier = next;
            step += 1;
        }
        let mut parts: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
        for &province in &piece {
            parts[side[province] as usize].push(province);
        }
        let second = next_id;
        next_id += 1;
        for &province in &parts[1] {
            component_of[province] = second;
        }
        let [first, rest] = parts;
        work.push_front(rest);
        work.push_front(first);
    }
    // Number the pieces in order again, as the caller indexes them.
    result.sort_by_key(|piece| piece[0]);
    for (index, piece) in result.iter().enumerate() {
        for &province in piece {
            component_of[province] = index as i32;
        }
    }
    result
}

/// Splits a basin larger than `maximum` at branch points of its drainage tree.
fn split_basin(basin: &[usize], down: &[i32], mean_height: &[f64], minimum: usize, maximum: usize) -> Vec<Vec<usize>> {
    if basin.len() <= maximum {
        return vec![basin.to_vec()];
    }
    let in_basin: HashSet<usize> = basin.iter().copied().collect();
    let parent = |province: usize| -> i64 {
        let next = down[province];
        if next >= 0 && in_basin.contains(&(next as usize)) { i64::from(next) } else { -1 }
    };
    // Downstream provinces are strictly lower, so descending height visits children first.
    let mut descending: Vec<usize> = basin.to_vec();
    descending.sort_by(|&x, &y| mean_height[y].partial_cmp(&mean_height[x]).unwrap_or(std::cmp::Ordering::Equal).then(x.cmp(&y)));
    let mut subtree: HashMap<usize, usize> = HashMap::new();
    let mut children: HashMap<usize, usize> = HashMap::new();
    let mut roots = 0usize;
    for &province in &descending {
        let size = subtree.get(&province).copied().unwrap_or(0) + 1;
        subtree.insert(province, size);
        let up = parent(province);
        if up < 0 {
            roots += 1;
        } else {
            *subtree.entry(up as usize).or_insert(0) += size;
            *children.entry(up as usize).or_insert(0) += 1;
        }
    }
    let mut fitting: Option<usize> = None;
    let mut smallest: Option<usize> = None;
    for &province in basin {
        let up = parent(province);
        let branches = if up < 0 { roots } else { children.get(&(up as usize)).copied().unwrap_or(0) };
        if branches < 2 {
            continue;
        }
        let size = subtree[&province];
        if size < minimum || size + minimum > basin.len() {
            continue;
        }
        if size <= maximum {
            if fitting.is_none_or(|f| size > subtree[&f]) {
                fitting = Some(province);
            }
        } else if smallest.is_none_or(|s| size < subtree[&s]) {
            smallest = Some(province);
        }
    }
    let Some(cut) = fitting.or(smallest) else {
        return vec![basin.to_vec()];
    };
    let mut in_cut: HashSet<usize> = HashSet::new();
    in_cut.insert(cut);
    for &province in descending.iter().rev() {
        let up = parent(province);
        if up >= 0 && in_cut.contains(&(up as usize)) {
            in_cut.insert(province);
        }
    }
    let piece: Vec<usize> = basin.iter().copied().filter(|p| in_cut.contains(p)).collect();
    let rest: Vec<usize> = basin.iter().copied().filter(|p| !in_cut.contains(p)).collect();
    let mut result = split_basin(&piece, down, mean_height, minimum, maximum);
    result.extend(split_basin(&rest, down, mean_height, minimum, maximum));
    result
}

/// `naturalLandsSteps`: cuts the land provinces of a map into natural lands.
pub fn compute_natural_lands(input: &NaturalLandsInput, options: &NaturalLandsOptions) -> Result<NaturalLandsResult, MapError> {
    let resolved = resolve_natural_lands_options(options)?;
    let (facts, pairs) = scan_raster(input, &resolved)?;
    let count = input.province_kinds.len();
    let adjacency = build_adjacency(count, &pairs);
    let land_provinces: Vec<usize> = (0..count).filter(|&id| facts.land[id] == 1).collect();
    let has_heights = input.heights.is_some();

    // 1. Pieces of one terrain class that no line crosses.
    let mut component_of = vec![-1i32; count];
    let joined = |pair: usize| pairs.flags[pair] & PAIR_CUT == 0;
    let first_pass = connected_components(&land_provinces, &adjacency, &joined, &|_| true, &mut component_of, 0);
    let components = separate_impassable(first_pass, &adjacency, &pairs, &joined, &mut component_of);

    // 2. Drainage basins inside every piece that is not a range.
    let mut down = vec![-1i32; count];
    let mut basins: Vec<Vec<usize>> = Vec::new();
    let mut basin_component: Vec<usize> = Vec::new();
    for (index, component) in components.iter().enumerate() {
        let drained = has_heights && facts.class_of[component[0]] != TerrainClass::Upland;
        if !drained {
            basins.push(component.clone());
            basin_component.push(index);
            continue;
        }
        for &province in component {
            if facts.coast[province] == 1 || facts.lake[province] == 1 {
                continue;
            }
            let mut lowest: i64 = -1;
            for slot in adjacency.offsets[province]..adjacency.offsets[province + 1] {
                let other = adjacency.to[slot];
                if component_of[other] != index as i32 {
                    continue;
                }
                if facts.mean_height[other] >= facts.mean_height[province] {
                    continue;
                }
                if lowest < 0
                    || facts.mean_height[other] < facts.mean_height[lowest as usize]
                    || (facts.mean_height[other] == facts.mean_height[lowest as usize] && (other as i64) < lowest)
                {
                    lowest = other as i64;
                }
            }
            down[province] = lowest as i32;
        }
        let mut sink_of: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &province in component {
            let mut sink = province;
            while down[sink] >= 0 {
                sink = down[sink] as usize;
            }
            sink_of.entry(sink).or_default().push(province);
        }
        for (_, members) in sink_of {
            basins.push(members);
            basin_component.push(index);
        }
    }
    let mut basin_of = vec![-1i32; count];
    for (index, basin) in basins.iter().enumerate() {
        for &province in basin {
            basin_of[province] = index as i32;
        }
    }
    let mut basin_graph = GroupGraph::new(&basins, &basin_of, &pairs);
    basin_graph.merge_small(resolved.min_basin_provinces, &MergePolicy::Basin { component: &basin_component });
    let mut pieces = basin_graph.groups();
    if let Some(maximum) = resolved.max_basin_provinces {
        pieces = pieces
            .into_iter()
            .flat_map(|piece| {
                if has_heights && facts.class_of[piece[0]] != TerrainClass::Upland {
                    split_basin(&piece, &down, &facts.mean_height, resolved.min_basin_provinces, maximum)
                } else {
                    vec![piece]
                }
            })
            .collect();
    }

    // 3. Every piece in one connected part, then fragments merge across their weakest line.
    let mut piece_of = vec![-1i32; count];
    for (index, piece) in pieces.iter().enumerate() {
        for &province in piece {
            piece_of[province] = index as i32;
        }
    }
    let mut part_of = vec![-1i32; count];
    let mut parts: Vec<Vec<usize>> = Vec::new();
    for piece in &pieces {
        let owner = piece_of[piece[0]];
        let found = connected_components(piece, &adjacency, &|_| true, &|province| piece_of[province] == owner, &mut part_of, parts.len());
        parts.extend(found);
    }
    let mut land_graph = GroupGraph::new(&parts, &part_of, &pairs);
    land_graph.merge_small(resolved.min_provinces, &MergePolicy::Land);
    let mut groups = land_graph.groups();
    groups.sort_by_key(|group| group[0]);

    // 4. Describe the lands.
    let mut land_of = vec![-1i32; count];
    for (index, group) in groups.iter().enumerate() {
        for &province in group {
            land_of[province] = index as i32;
        }
    }
    let ids: Vec<String> = groups.iter().map(|group| format!("L{}", group[0])).collect();
    let mut lines: Vec<BTreeMap<usize, NaturalLandLine>> = groups.iter().map(|_| BTreeMap::new()).collect();
    for i in 0..pairs.count() {
        let x = land_of[pairs.a[i] as usize];
        let y = land_of[pairs.b[i] as usize];
        if x == y {
            continue;
        }
        let length = u64::from(pairs.length[i]);
        let flags = pairs.flags[i];
        for (from, to) in [(x as usize, y as usize), (y as usize, x as usize)] {
            let line = lines[from].entry(to).or_insert_with(|| NaturalLandLine {
                land: ids[to].clone(),
                length: 0,
                river: 0,
                crest: 0,
                terrain: 0,
                impassable: 0,
                divide: 0,
            });
            line.length += length;
            if flags & PAIR_RIVER != 0 {
                line.river += length;
            }
            if flags & PAIR_CREST != 0 {
                line.crest += length;
            }
            if flags & PAIR_TERRAIN != 0 {
                line.terrain += length;
            }
            if flags & PAIR_IMPASSABLE != 0 {
                line.impassable += length;
            }
            if flags & PAIR_LINES == 0 {
                line.divide += length;
            }
        }
    }
    let mut counts: BTreeMap<&str, usize> = NATURAL_LAND_KINDS.iter().map(|kind| (*kind, 0)).collect();
    let mut lands: Vec<NaturalLand> = Vec::with_capacity(groups.len());
    for (index, group) in groups.iter().enumerate() {
        let mut class_count: HashMap<TerrainClass, usize> = HashMap::new();
        let mut terrain_count: HashMap<String, usize> = HashMap::new();
        let mut land_pixels = 0u64;
        let mut height_total = 0f64;
        let (mut coast, mut lake_shore) = (false, false);
        for &province in group {
            *class_count.entry(facts.class_of[province]).or_insert(0) += 1;
            let terrain = input.province_terrain.get(province).map_or("", String::as_str);
            let terrain = if terrain.is_empty() { "unknown" } else { terrain };
            *terrain_count.entry(terrain.to_string()).or_insert(0) += 1;
            land_pixels += u64::from(facts.pixels[province]);
            height_total += facts.mean_height[province] * f64::from(facts.pixels[province]);
            coast |= facts.coast[province] == 1;
            lake_shore |= facts.lake[province] == 1;
        }
        let mut majority = TerrainClass::Open;
        let mut majority_count: i64 = -1;
        for class in CLASS_PRIORITY {
            let value = class_count.get(&class).copied().unwrap_or(0) as i64;
            if value > majority_count {
                majority = class;
                majority_count = value;
            }
        }
        let kind = match majority {
            TerrainClass::Upland => "range",
            TerrainClass::Open => {
                if has_heights {
                    "basin"
                } else {
                    "plains"
                }
            }
            TerrainClass::Forest => "forest",
            TerrainClass::Marsh => "marsh",
            TerrainClass::Desert => "desert",
        };
        *counts.get_mut(kind).expect("a known kind") += 1;
        let mut names: Vec<&String> = terrain_count.keys().collect();
        names.sort_by(|a, b| compare_code_units(a, b));
        let mut terrain = Map::new();
        for name in names {
            terrain.insert(name.clone(), json!(round(terrain_count[name] as f64 / group.len() as f64, 4)));
        }
        lands.push(NaturalLand {
            id: ids[index].clone(),
            kind,
            provinces: group.clone(),
            pixels: land_pixels,
            coast,
            lake_shore,
            mean_height: has_heights.then(|| round(height_total / (land_pixels.max(1)) as f64, 2)),
            terrain,
            lines: lines[index].values().cloned().collect(),
        });
    }
    let undersized = lands.iter().filter(|land| land.provinces.len() < resolved.min_provinces).map(|land| land.id.clone()).collect();
    let mut counts_map = Map::new();
    for kind in NATURAL_LAND_KINDS {
        counts_map.insert(kind.to_string(), json!(counts[kind]));
    }
    Ok(NaturalLandsResult {
        schema_version: 1,
        options: resolved,
        inputs: LandsInputs { heights: has_heights, rivers: input.rivers.is_some() },
        land_provinces: land_provinces.len(),
        counts: counts_map,
        undersized,
        lands,
    })
}

/// The provinces of the states that declare `impassable = yes`.
fn impassable_state_provinces(index: &MapIndex) -> Vec<i64> {
    let by_path: HashMap<&str, usize> = index.files.iter().enumerate().map(|(at, file)| (file.display_path.as_str(), at)).collect();
    let mut cache: HashMap<usize, bool> = HashMap::new();
    let mut provinces = Vec::new();
    for state in &index.states {
        let Some(&file) = by_path.get(state.path.as_str()) else { continue };
        let impassable = *cache.entry(file).or_insert_with(|| {
            let f = &index.files[file];
            with_script(&f.bytes, &f.display_path, |script| {
                assignments(script.root(), "state").next().is_some_and(|assignment| match &assignment.value {
                    hoi4_engine::symbol_index::reader::Value::Block(block) => block.first_scalar("impassable").is_some_and(|s| s.value == "yes"),
                    hoi4_engine::symbol_index::reader::Value::Scalar(_) => false,
                })
            })
        });
        if impassable {
            provinces.extend(state.provinces.iter().copied());
        }
    }
    provinces
}

/// `naturalLandsInputFromIndex`: the natural-lands input of a scanned map workspace: the province
/// raster and kinds, the terrain category of every province from its definition, and the
/// heightmap and rivers bitmap when they are present and the size of the province map.
pub fn natural_lands_input_from_index(index: &MapIndex) -> Result<(NaturalLandsInput<'_>, Vec<SkippedInput>), MapError> {
    if index.raster.is_none() {
        return Err(MapError::plain("MAP_NATURAL_LANDS_RASTER_MISSING", "Natural lands need a valid province bitmap and definitions"));
    }
    let mut from_index = border_quality_input_from_index(index, None)?;
    let kinds = std::mem::take(&mut from_index.input.province_kinds);
    let mut province_terrain = vec![String::new(); kinds.len()];
    for definition in &index.definitions {
        if definition.id >= 0 && (definition.id as usize) < province_terrain.len() {
            province_terrain[definition.id as usize] = definition.terrain.clone();
        }
    }
    let impassable_pairs = index
        .adjacencies
        .iter()
        .filter(|a| a.kind.to_lowercase() == "impassable")
        .filter(|a| a.from.fract() == 0.0 && a.to.fract() == 0.0 && a.from >= 0.0 && a.to >= 0.0)
        .map(|a| (a.from as i64, a.to as i64))
        .collect();
    let input = NaturalLandsInput {
        width: from_index.input.width,
        height: from_index.input.height,
        province_ids: from_index.input.province_ids,
        province_kinds: kinds,
        province_terrain,
        heights: from_index.input.features.heights.take(),
        rivers: from_index.input.features.rivers.take(),
        walls: None,
        impassable_pairs,
        impassable_provinces: impassable_state_provinces(index),
    };
    let skipped = from_index.skipped.into_iter().filter(|s| s.input == "heightmap" || s.input == "rivers").collect();
    Ok((input, skipped))
}

/// `naturalLandsFromIndex`: the natural lands of a scanned map workspace.
pub fn natural_lands_from_index(index: &MapIndex, options: &NaturalLandsOptions) -> Result<(NaturalLandsResult, Vec<SkippedInput>), MapError> {
    resolve_natural_lands_options(options)?;
    let (input, skipped) = natural_lands_input_from_index(index)?;
    Ok((compute_natural_lands(&input, options)?, skipped))
}

/// `NATURAL_LANDS_INLINE_LIMIT`.
pub const NATURAL_LANDS_INLINE_LIMIT: usize = 50;

/// `summarizeNaturalLands`: a compact, schema-stable summary of natural lands for inline tool
/// results.
pub fn summarize_natural_lands(result: &NaturalLandsResult, skipped: &[SkippedInput]) -> Value {
    json!({
        "count": result.lands.len(),
        "landProvinces": result.land_provinces,
        "counts": result.counts,
        "inputs": result.inputs,
        "skippedInputs": skipped,
        "undersized": result.undersized.len(),
        "lands": result.lands.iter().take(NATURAL_LANDS_INLINE_LIMIT).map(|land| json!({
            "id": land.id,
            "kind": land.kind,
            "provinces": land.provinces.len(),
            "coast": land.coast,
        })).collect::<Vec<_>>(),
        "truncated": result.lands.len() > NATURAL_LANDS_INLINE_LIMIT,
    })
}

/// `naturalLandProvinces`: the provinces of the named lands, ascending. An unknown land id is
/// refused with `MAP_NATURAL_LAND_UNKNOWN`.
pub fn natural_land_provinces(result: &NaturalLandsResult, land_ids: &[String]) -> Result<Vec<usize>, MapError> {
    let by_id: HashMap<&str, &NaturalLand> = result.lands.iter().map(|land| (land.id.as_str(), land)).collect();
    let unknown: Vec<&String> = land_ids.iter().filter(|id| !by_id.contains_key(id.as_str())).collect();
    if !unknown.is_empty() {
        let named: Vec<&str> = unknown.iter().take(5).map(|id| id.as_str()).collect();
        return Err(MapError::new(
            "MAP_NATURAL_LAND_UNKNOWN",
            format!("Unknown natural land {}; inspect the map with lands: true and the same landOptions", named.join(", ")),
            json!({ "landIds": unknown.iter().take(20).collect::<Vec<_>>() }),
        ));
    }
    let mut provinces: Vec<usize> = land_ids.iter().flat_map(|id| by_id[id.as_str()].provinces.iter().copied()).collect::<HashSet<_>>().into_iter().collect();
    provinces.sort_unstable();
    Ok(provinces)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A strip of `n` land provinces of `size` x `size` pixels each, left to right; provinces
    /// above `coast_from` touch the sea below them.
    fn strip(n: usize, size: usize, terrain: &[&str]) -> (Vec<i32>, NaturalLandsInput<'static>) {
        let width = n * size;
        let height = size + 2;
        let mut ids = vec![n as i32 + 1; width * height];
        for y in 0..size {
            for x in 0..width {
                ids[y * width + x] = (x / size) as i32 + 1;
            }
        }
        let mut kinds = vec![KIND_LAND; n + 2];
        kinds[0] = 0;
        kinds[n + 1] = KIND_SEA;
        let mut province_terrain = vec![String::new(); n + 2];
        for (at, name) in terrain.iter().enumerate() {
            province_terrain[at + 1] = (*name).to_string();
        }
        let leaked: &'static [i32] = Box::leak(ids.clone().into_boxed_slice());
        (
            ids,
            NaturalLandsInput {
                width,
                height,
                province_ids: leaked,
                province_kinds: kinds,
                province_terrain,
                heights: None,
                rivers: None,
                walls: None,
                impassable_pairs: Vec::new(),
                impassable_provinces: Vec::new(),
            },
        )
    }

    #[test]
    fn a_terrain_change_cuts_a_strip_into_two_lands() {
        let (_, input) = strip(8, 3, &["plains", "plains", "plains", "plains", "mountain", "mountain", "mountain", "mountain"]);
        let options = NaturalLandsOptions { min_provinces: Some(2.0), ..Default::default() };
        let result = compute_natural_lands(&input, &options).unwrap();
        assert_eq!(result.lands.len(), 2);
        assert_eq!(result.lands[0].id, "L1");
        assert_eq!(result.lands[0].kind, "plains");
        assert_eq!(result.lands[1].id, "L5");
        assert_eq!(result.lands[1].kind, "range");
        assert_eq!(result.lands[0].lines[0].terrain, result.lands[0].lines[0].length);
        assert_eq!(result.land_provinces, 8);
    }

    #[test]
    fn a_small_fragment_joins_its_neighbour() {
        let (_, input) = strip(6, 3, &["plains", "plains", "plains", "plains", "mountain", "plains"]);
        let options = NaturalLandsOptions { min_provinces: Some(2.0), ..Default::default() };
        let result = compute_natural_lands(&input, &options).unwrap();
        assert!(result.lands.iter().all(|land| land.provinces.len() >= 2), "{:?}", result.lands.iter().map(|l| l.provinces.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn an_impassable_pair_keeps_its_lands_apart() {
        let (_, mut input) = strip(4, 3, &["plains", "plains", "plains", "plains"]);
        input.impassable_pairs.push((2, 3));
        let options = NaturalLandsOptions { min_provinces: Some(1.0), ..Default::default() };
        let result = compute_natural_lands(&input, &options).unwrap();
        assert_eq!(result.lands.len(), 2);
        assert_eq!(result.lands[0].provinces, vec![1, 2]);
        // The line to the other land is the impassable 2|3 border and the open seam 4|1.
        assert_eq!(result.lands[0].lines[0].impassable, 3);
        assert_eq!(result.lands[0].lines[0].length, 6);
    }

    #[test]
    fn options_outside_their_range_are_refused() {
        let options = NaturalLandsOptions { min_provinces: Some(0.0), ..Default::default() };
        let error = resolve_natural_lands_options(&options).unwrap_err();
        assert_eq!(error.code, "MAP_NATURAL_LANDS_OPTION_INVALID");
        assert_eq!(error.details["option"], "minProvinces");
        let options = NaturalLandsOptions { terrain_classes: vec![("Dunes".into(), "sand".into())], ..Default::default() };
        assert_eq!(resolve_natural_lands_options(&options).unwrap_err().details["option"], "terrainClasses");
        let options = NaturalLandsOptions { max_basin_provinces: Some(5.0), ..Default::default() };
        assert!(resolve_natural_lands_options(&options).is_err());
    }

    #[test]
    fn terrain_classes_are_lower_cased_and_sorted() {
        let options =
            NaturalLandsOptions { terrain_classes: vec![("Dunes".into(), "desert".into()), ("alpine".into(), "upland".into())], ..Default::default() };
        let resolved = resolve_natural_lands_options(&options).unwrap();
        assert_eq!(resolved.terrain_classes.keys().cloned().collect::<Vec<_>>(), vec!["alpine", "dunes"]);
    }

    #[test]
    fn an_unknown_land_is_refused() {
        let (_, input) = strip(2, 3, &["plains", "plains"]);
        let result = compute_natural_lands(&input, &NaturalLandsOptions { min_provinces: Some(1.0), ..Default::default() }).unwrap();
        let error = natural_land_provinces(&result, &["L99".to_string()]).unwrap_err();
        assert_eq!(error.code, "MAP_NATURAL_LAND_UNKNOWN");
        assert_eq!(natural_land_provinces(&result, &["L1".to_string()]).unwrap(), vec![1, 2]);
    }
}
