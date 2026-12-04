//! Ported from `src/hoi4_agent_tools/map/world.ts (province terrain classes, terrain.bmp and trees.bmp passes)`.
//!
//! Also from `world.ts`: `permanentSnowRule`, `pixelLatitude`, `emptySnowCount`,
//! `permanentSnowNote`, `estimatePermanentSnow`, `DEFAULT_TERRAIN_INDEX`, `terrainVariant`, the
//! legacy tint colour map and the rim darkening of the colour map; and from
//! `src/hoi4_agent_tools/map/world-edge.ts`: `EdgeSpec` and its types, `WALL_TERRAIN_KINDS`,
//! `hasRimRange`, `wallRowKinds`, `rimStrength` and `RIM_COLOUR_FACTOR`, which the terrain pass
//! reads for the `rim` and `wall` seams.
//!
//! Every pass is a pure function over plain arrays, so `add_landmass` and `create_world` share
//! them. Province arrays (`kind`, `size`, `sum_y`) are indexed by the generated province id, as
//! `WorldProvinces` is.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::colour::ColourClass;
use super::math::{js_round, to_uint8};
use super::noise::{fractal, lattice};
use crate::parse::text::json_number;
use crate::positions::to_fixed;

pub const SEA: u8 = 0;
pub const LAND: u8 = 1;
pub const LAKE: u8 = 2;

/// Reference terrain code of drawn snow (`REFERENCE_TERRAIN.snow`).
pub const REFERENCE_SNOW: u8 = 4;

/// Province terrain of each reference terrain code (`referenceTerrainNames`).
pub const REFERENCE_TERRAIN_NAMES: [&str; 9] = ["plains", "forest", "desert", "mountain", "plains", "mountain", "hills", "marsh", "jungle"];

// ---------------------------------------------------------------------------------------------
// Edge (world-edge.ts)

/// `EdgeMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EdgeMode {
    SeaBand,
    Rim,
    Wall,
    None,
}

/// `WallTerrainKind`: land classes a wall can take its look from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WallTerrainKind {
    Snow,
    Mountain,
    Hills,
    Desert,
    Forest,
    Plains,
    Marsh,
    Jungle,
}

/// `WALL_TERRAIN_KINDS`.
pub const WALL_TERRAIN_KINDS: [WallTerrainKind; 8] = [
    WallTerrainKind::Snow,
    WallTerrainKind::Mountain,
    WallTerrainKind::Hills,
    WallTerrainKind::Desert,
    WallTerrainKind::Forest,
    WallTerrainKind::Plains,
    WallTerrainKind::Marsh,
    WallTerrainKind::Jungle,
];

impl WallTerrainKind {
    pub fn name(self) -> &'static str {
        match self {
            WallTerrainKind::Snow => "snow",
            WallTerrainKind::Mountain => "mountain",
            WallTerrainKind::Hills => "hills",
            WallTerrainKind::Desert => "desert",
            WallTerrainKind::Forest => "forest",
            WallTerrainKind::Plains => "plains",
            WallTerrainKind::Marsh => "marsh",
            WallTerrainKind::Jungle => "jungle",
        }
    }

    pub fn from_name(name: &str) -> Option<WallTerrainKind> {
        WALL_TERRAIN_KINDS.iter().copied().find(|kind| kind.name() == name)
    }

    fn order(self) -> usize {
        WALL_TERRAIN_KINDS.iter().position(|&kind| kind == self).unwrap_or(0)
    }
}

/// `WallSegment`: one stretch of the wall, rows `y0` to `y1` inclusive, counted from the top.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WallSegment {
    pub y0: f64,
    pub y1: f64,
    pub kind: WallTerrainKind,
}

/// `EdgeSpec.wallTerrain`: `'auto'` or the caller's segments.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WallTerrain {
    Auto(String),
    Segments(Vec<WallSegment>),
}

/// `EdgeSpec`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeSpec {
    pub mode: EdgeMode,
    /// Width of the open-sea band at the east and west edge, in pixels.
    pub band_px: f64,
    /// Height of the open-sea band at the north and south edge, in pixels.
    pub polar_px: f64,
    /// Width of the rim range at the east and west edge when `mode` is `rim` or `wall`, in pixels.
    pub rim_px: f64,
    /// `wall` only: the look of each stretch of the wall. `auto` (the default) takes it from the
    /// land the wall meets; segments set it by rows, and rows no segment covers fall back to `auto`.
    #[serde(default)]
    pub wall_terrain: Option<WallTerrain>,
}

/// `RIM_COLOUR_FACTOR`: the colour map's factor at the seam of a rim range.
pub const RIM_COLOUR_FACTOR: f64 = 0.55;

/// `hasRimRange`: `rim` and `wall` both end land at the seam in a raised snow range.
pub fn has_rim_range(edge: &EdgeSpec) -> bool {
    matches!(edge.mode, EdgeMode::Rim | EdgeMode::Wall)
}

/// The clamped smoothstep of `world-edge.ts`.
fn edge_smooth(t: f64) -> f64 {
    let clamped = 1f64.min(0f64.max(t));
    clamped * clamped * (3.0 - 2.0 * clamped)
}

/// `rimStrength`: 0 at the inner foot, 1 at the seam. Zero outside `rim` and `wall`.
pub fn rim_strength(edge: &EdgeSpec, width: usize, x: usize) -> f64 {
    if !has_rim_range(edge) {
        return 0.0;
    }
    let distance = (x as f64).min(width as f64 - 1.0 - x as f64);
    if distance >= edge.rim_px { 0.0 } else { edge_smooth(1.0 - distance / edge.rim_px) }
}

/// `wallRowKinds`: the look of the wall row by row on each side. Each row takes the kind of the
/// nearest land beyond the wall within four wall widths, short of the other side's wall; a row
/// that meets only water is snow in the outer fifths of the map and mountain elsewhere. Kinds are
/// smoothed by a majority over about half a wall width of rows, so the look changes in stretches,
/// and caller segments win over all of it. `land_kind` is the look of a pixel outside the wall,
/// or `None` for water.
pub fn wall_row_kinds(
    edge: &EdgeSpec,
    width: usize,
    height: usize,
    wall: &[u8],
    land_kind: &dyn Fn(usize) -> Option<WallTerrainKind>,
) -> (Vec<WallTerrainKind>, Vec<WallTerrainKind>) {
    let reach = 16f64.max(edge.rim_px * 4.0);
    let fallback = |y: usize| -> WallTerrainKind {
        if (y as f64) < height as f64 * 0.2 || y as f64 >= height as f64 * 0.8 { WallTerrainKind::Snow } else { WallTerrainKind::Mountain }
    };
    let side = |step: i64| -> Vec<WallTerrainKind> {
        let inside = |x: i64| x >= 0 && x < width as i64;
        let mut raw = Vec::with_capacity(height);
        for y in 0..height {
            let mut x: i64 = if step == 1 { 0 } else { width as i64 - 1 };
            while inside(x) && wall[y * width + x as usize] == 1 {
                x += step;
            }
            let mut found = None;
            let mut distance = 0.0;
            while distance < reach && inside(x) {
                // The other side's wall ends the search: a narrow map meets only water.
                if wall[y * width + x as usize] == 1 {
                    break;
                }
                found = land_kind(y * width + x as usize);
                if found.is_some() {
                    break;
                }
                distance += 1.0;
                x += step;
            }
            raw.push(found.unwrap_or_else(|| fallback(y)));
        }
        let window = 8f64.max(js_round(edge.rim_px / 2.0)) as i64;
        let mut smoothed = Vec::with_capacity(height);
        for y in 0..height {
            let mut counts: Vec<(WallTerrainKind, usize)> = Vec::new();
            let low = (y as i64 - window).max(0) as usize;
            let high = (y as i64 + window).min(height as i64 - 1).max(-1);
            if high >= low as i64 {
                for &kind in &raw[low..=high as usize] {
                    match counts.iter_mut().find(|(k, _)| *k == kind) {
                        Some(entry) => entry.1 += 1,
                        None => counts.push((kind, 1)),
                    }
                }
            }
            // Ties keep the row's own kind, then the order of WALL_TERRAIN_KINDS.
            let own = raw[y];
            let best = counts
                .iter()
                .copied()
                .min_by(|(a, left), (b, right)| right.cmp(left).then((*b == own).cmp(&(*a == own))).then(a.order().cmp(&b.order())))
                .map_or(own, |(kind, _)| kind);
            smoothed.push(best);
        }
        if let Some(WallTerrain::Segments(segments)) = &edge.wall_terrain {
            for segment in segments {
                let mut y = 0f64.max(segment.y0);
                let last = (height as f64 - 1.0).min(segment.y1);
                while y <= last {
                    // A fractional row is a non-index property of the TS array: no element changes.
                    if y.fract() == 0.0 {
                        smoothed[y as usize] = segment.kind;
                    }
                    y += 1.0;
                }
            }
        }
        smoothed
    };
    (side(1), side(-1))
}

// ---------------------------------------------------------------------------------------------
// Permanent snow

/// `PermanentSnowInput`: where land drawn as snow keeps permanent snow: nearer a pole than
/// `iceCapLatitude` (0 in the middle row, 1 at the top and bottom edge) or at `peakHeight` and
/// above. `paintedHeight` is the lowest the snow line of painted mountains, volcanoes and
/// impassable land may go (256 puts none). `snowlines` keeps it only above the snow lines of
/// ranges and painted mountains.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PermanentSnowInput {
    /// Always `"snowlines"`.
    Snowlines(String),
    Rule {
        #[serde(default, rename = "iceCapLatitude")]
        ice_cap_latitude: Option<f64>,
        #[serde(default, rename = "peakHeight")]
        peak_height: Option<f64>,
        #[serde(default, rename = "paintedHeight")]
        painted_height: Option<f64>,
    },
}

impl PermanentSnowInput {
    fn is_snowlines(&self) -> bool {
        matches!(self, PermanentSnowInput::Snowlines(text) if text == "snowlines")
    }
}

/// The base game keeps flat permanent snow in the tenth of rows nearest each pole.
pub const ICE_CAP_LATITUDE: f64 = 0.8;
/// Drawn snow at or above this height stays permanent, as the base game's snowy high ground.
pub const PEAK_SNOW_HEIGHT: f64 = 150.0;

/// The resolved `permanentSnowRule`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PermanentSnowRule {
    pub ice_cap_latitude: f64,
    pub peak_height: f64,
    pub painted_height: Option<f64>,
}

/// `permanentSnowRule`.
pub fn permanent_snow_rule(input: Option<&PermanentSnowInput>) -> PermanentSnowRule {
    // A latitude above 1 and a height above 255 are never reached.
    match input {
        Some(rule) if rule.is_snowlines() => PermanentSnowRule { ice_cap_latitude: 2.0, peak_height: 256.0, painted_height: None },
        Some(PermanentSnowInput::Rule { ice_cap_latitude, peak_height, painted_height }) => PermanentSnowRule {
            ice_cap_latitude: ice_cap_latitude.unwrap_or(ICE_CAP_LATITUDE),
            peak_height: peak_height.unwrap_or(PEAK_SNOW_HEIGHT),
            painted_height: *painted_height,
        },
        // Any other string reads as an object without fields in TS.
        _ => PermanentSnowRule { ice_cap_latitude: ICE_CAP_LATITUDE, peak_height: PEAK_SNOW_HEIGHT, painted_height: None },
    }
}

/// `PermanentSnowCount` (`emptySnowCount` is `Default`): permanent-snow pixels of a world by what
/// put them there, with its land and drawn snow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentSnowCount {
    pub permanent: u64,
    /// Above a range's snow line.
    pub range_snow_lines: u64,
    /// Above the snow line of painted mountains, volcanoes and impassable land only.
    pub painted_snow_lines: u64,
    /// Drawn snow on an ice cap or at `peakHeight` and up, below every snow line.
    pub drawn_snow: u64,
    pub painted: u64,
    pub seasonal: u64,
    pub land: u64,
    pub edge: u64,
}

/// Strategic regions drawn mostly as snow take the weather of at least this latitude.
pub const SNOW_REGION_LATITUDE: f64 = 0.7;
/// Permanent snow (`perm_snow = yes`, indices 16 and 19) in the base game 1.19.4.2 `terrain.bmp`,
/// over its land pixels: 10,628 mountain and 22,626 plains pixels, the plains almost all in the
/// tenth of rows nearest each pole. (`pixels`, `land`, `share`.)
pub const VANILLA_PERMANENT_SNOW: (u64, u64, f64) = (33_254, 4_353_170, 0.0076);
/// A permanent-snow share above this multiple of the base game's is reported as a warning.
const PERMANENT_SNOW_WARNING_FACTOR: f64 = 4.0;

/// `pixelLatitude`: distance of a pixel row from the equator, 0 in the middle row, 1 at the top
/// and bottom.
pub fn pixel_latitude(y: f64, height: f64) -> f64 {
    ((y + 0.5) / height - 0.5).abs() * 2.0
}

/// `WorldNote`: a diagnostic raised while generating; the planner reports it with its code.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorldNote {
    pub code: String,
    /// `error` only in a synthesis check, which reports every blocking problem together.
    pub severity: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// `Number(value.toFixed(digits))`.
fn rounded(value: f64, digits: usize) -> Value {
    json_number(to_fixed(value, digits).parse::<f64>().unwrap_or(f64::NAN))
}

/// `permanentSnowNote`.
pub fn permanent_snow_note(count: &PermanentSnowCount, input: Option<&PermanentSnowInput>, estimate: bool) -> WorldNote {
    let rule = permanent_snow_rule(input);
    let share = count.permanent as f64 / 1f64.max(count.land as f64);
    let ratio = share / VANILLA_PERMANENT_SNOW.2;
    let high = ratio > PERMANENT_SNOW_WARNING_FACTOR;
    let percent = |value: f64| format!("{}%", to_fixed(value * 100.0, 2));
    // The hint names what put most of the snow there, since each source has its own setting.
    let sources = [("paintedSnowLines", count.painted_snow_lines), ("rangeSnowLines", count.range_snow_lines), ("drawnSnow", count.drawn_snow)];
    let largest = sources.iter().skip(1).fold(sources[0], |best, &next| if next.1 > best.1 { next } else { best });
    let hint = match largest.0 {
        "paintedSnowLines" => format!(
            "{} of them lie above the snow line of painted mountains, volcanoes and impassable land: raise permanentSnow.paintedHeight (256 puts none)",
            largest.1
        ),
        "rangeSnowLines" => format!("{} of them lie above the snow lines of the model's ranges: raise or remove their snowline", largest.1),
        _ => "raise permanentSnow.iceCapLatitude or peakHeight, or set permanentSnow to \"snowlines\"".to_string(),
    };
    let mut message = if estimate {
        format!(
            "Estimated from the half-resolution relief of this check, permanent snow would cover {} of the land ({} pixels), ",
            percent(share),
            count.permanent
        )
    } else {
        format!("Permanent snow covers {} of the land ({} pixels), ", percent(share), count.permanent)
    };
    message.push_str(&format!("{} times the base game's {}", to_fixed(ratio, 1), percent(VANILLA_PERMANENT_SNOW.2)));
    if count.painted > 0 {
        message.push_str(&format!("; {} of {} drawn snow pixels are ordinary land with seasonal snow", count.seasonal, count.painted));
    }
    if high {
        message.push_str(&format!(". The game draws permanent snow as bright ice; {hint}"));
    }
    let permanent_snow = if input.is_some_and(PermanentSnowInput::is_snowlines) {
        json!("snowlines")
    } else {
        let mut rule_json = Map::new();
        rule_json.insert("iceCapLatitude".into(), json_number(rule.ice_cap_latitude));
        rule_json.insert("peakHeight".into(), json_number(rule.peak_height));
        if let Some(painted) = rule.painted_height {
            rule_json.insert("paintedHeight".into(), json_number(painted));
        }
        Value::Object(rule_json)
    };
    let mut details = json!({
        "permanentPixels": count.permanent,
        "landPixels": count.land,
        "share": rounded(share, 5),
        "vanilla": { "pixels": VANILLA_PERMANENT_SNOW.0, "land": VANILLA_PERMANENT_SNOW.1, "share": VANILLA_PERMANENT_SNOW.2 },
        "ratio": rounded(ratio, 2),
        // What put each permanent pixel there, in this order of precedence.
        "bySource": {
            "rangeSnowLines": count.range_snow_lines,
            "paintedSnowLines": count.painted_snow_lines,
            "drawnSnow": count.drawn_snow,
        },
        "drawnSnowPixels": count.painted,
        "seasonalSnowPixels": count.seasonal,
        // The snow range or wall at a `rim` or `wall` seam, counted apart from the land.
        "edgePixels": count.edge,
        "permanentSnow": permanent_snow,
    });
    if estimate {
        // The write adds full-resolution detail to these heights, so its share differs a little.
        details["estimate"] = json!(true);
        details["grid"] = json!("half-resolution");
    }
    WorldNote {
        code: if estimate { "MAP_PERMANENT_SNOW_ESTIMATE" } else { "MAP_PERMANENT_SNOW_SHARE" }.to_string(),
        severity: if high { "warning" } else { "info" },
        message,
        details: Some(details),
    }
}

/// `CheckedRelief`: the half-resolution relief of the river check.
#[derive(Clone, Copy, Debug)]
pub struct CheckedRelief<'a> {
    pub width: usize,
    pub height: usize,
    /// Land heights on the heightmap scale, before the full-resolution detail and quantising.
    pub heights: &'a [f32],
    /// The height from which a range's or painted snow line puts permanent snow, 255 for none.
    pub snow_line: &'a [u8],
    /// The same for the ranges alone, before painted relief lowered it.
    pub range_snow_line: &'a [u8],
}

/// `estimatePermanentSnow`: the permanent-snow count of the write, estimated on the
/// half-resolution relief of the river check: the same rule as the terrain writer (snow lines,
/// then drawn snow on ice caps and peaks), with each pixel taking the height and snow lines of its
/// half-resolution cell. The TS `signal` is dropped: the engine has its own cancellation.
pub fn estimate_permanent_snow(
    width: usize,
    height: usize,
    kind: &[u8],
    drawn_snow: &dyn Fn(usize) -> bool,
    edge_pixel: &dyn Fn(usize) -> bool,
    relief: &CheckedRelief,
    permanent_snow: Option<&PermanentSnowInput>,
) -> PermanentSnowCount {
    let rule = permanent_snow_rule(permanent_snow);
    let mut count = PermanentSnowCount::default();
    for y in 0..height {
        let ice_cap = pixel_latitude(y as f64, height as f64) >= rule.ice_cap_latitude;
        let row = (relief.height.saturating_sub(1)).min(y >> 1) * relief.width;
        for x in 0..width {
            let pixel = y * width + x;
            if kind[pixel] != LAND {
                continue;
            }
            if edge_pixel(pixel) {
                count.edge += 1;
                continue;
            }
            count.land += 1;
            let cell = row + (relief.width.saturating_sub(1)).min(x >> 1);
            let value = js_round(f64::from(relief.heights[cell]));
            let line = f64::from(relief.snow_line[cell]);
            let range = f64::from(relief.range_snow_line[cell]);
            let drawn = drawn_snow(pixel);
            let source = if range < 255.0 && value >= range {
                Some(0)
            } else if line < 255.0 && value >= line {
                Some(1)
            } else if drawn && (ice_cap || value >= rule.peak_height) {
                Some(2)
            } else {
                None
            };
            if let Some(source) = source {
                count.permanent += 1;
                match source {
                    0 => count.range_snow_lines += 1,
                    1 => count.painted_snow_lines += 1,
                    _ => count.drawn_snow += 1,
                }
            }
            if drawn {
                count.painted += 1;
                if source.is_none() {
                    count.seasonal += 1;
                }
            }
        }
    }
    count
}

// ---------------------------------------------------------------------------------------------
// Province terrain

/// The plain province arrays of `WorldProvinces` the passes read.
#[derive(Clone, Copy, Debug)]
pub struct ProvinceArrays<'a> {
    /// Province id per pixel.
    pub pixel: &'a [i32],
    /// `SEA`, `LAND` or `LAKE` per province.
    pub kind: &'a [u8],
    pub size: &'a [f64],
    pub sum_y: &'a [f64],
}

impl ProvinceArrays<'_> {
    /// `latitude(id)` of `generateWorld`: the centre row's distance from the equator, 0 to 1.
    /// An id outside the arrays reads `undefined` in TS, so NaN.
    pub fn latitude(&self, id: i64, height: usize) -> f64 {
        match usize::try_from(id).ok().filter(|&i| i < self.size.len() && i < self.sum_y.len()) {
            Some(i) => (self.sum_y[i] / self.size[i] / height as f64 - 0.5).abs() * 2.0,
            None => f64::NAN,
        }
    }
}

/// Input of [`classify_province_terrain`].
#[derive(Clone, Copy, Debug)]
pub struct ProvinceTerrainInput<'a> {
    pub width: usize,
    pub height: usize,
    pub provinces: ProvinceArrays<'a>,
    /// `surface.kind` per pixel.
    pub surface_kind: &'a [u8],
    /// `surface.elevation` per pixel.
    pub elevation: &'a [f32],
    /// `surface.moisture` per pixel.
    pub moisture: &'a [f32],
    /// `reference.terrain` per pixel (codes into `REFERENCE_TERRAIN_NAMES`) of an imported world.
    pub reference_terrain: Option<&'a [u8]>,
}

/// The `terrain` map of `generateWorld` and its snow provinces.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProvinceTerrain {
    /// Terrain of each province id, `None` where the TS map has no entry.
    pub terrain: Vec<Option<&'static str>>,
    /// The ids in the TS map's insertion order: land, then sea, then lakes, each ascending.
    pub order: Vec<usize>,
    /// Provinces drawn as snow (`snowProvinces`), in insertion order: plains in play, with cold
    /// weather for their strategic regions.
    pub snow_provinces: Vec<usize>,
}

/// `(a, b) => a - b` as a comparator: NaN compares equal.
fn numeric(a: f64, b: f64) -> std::cmp::Ordering {
    let difference = a - b;
    if difference < 0.0 {
        std::cmp::Ordering::Less
    } else if difference > 0.0 {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

/// The province terrain classification of `generateWorld`: province mean elevation, moisture and
/// latitude decide terrain (elevation quantiles for mountains and hills), then an imported
/// reference's majority terrain overrides it.
pub fn classify_province_terrain(input: &ProvinceTerrainInput) -> ProvinceTerrain {
    let ProvinceTerrainInput { width, height, provinces, surface_kind, elevation, moisture, reference_terrain } = *input;
    let count = provinces.kind.len();
    let ids_of = |kind: u8| -> Vec<usize> { (0..count).filter(|&id| provinces.kind[id] == kind).collect() };
    let (land_ids, sea_ids, lake_ids) = (ids_of(LAND), ids_of(SEA), ids_of(LAKE));
    let mut mean_elevation = vec![0f64; count];
    let mut mean_moisture = vec![0f64; count];
    for pixel in 0..width * height {
        // An id outside the typed arrays is a dropped store in TS.
        if let Ok(id) = usize::try_from(provinces.pixel[pixel])
            && id < count
        {
            mean_elevation[id] += f64::from(elevation[pixel]);
            mean_moisture[id] += f64::from(moisture[pixel]);
        }
    }
    let mut terrain: Vec<Option<&'static str>> = vec![None; count];
    let mut order = Vec::with_capacity(count);
    let mut elevations: Vec<f64> = land_ids.iter().map(|&id| mean_elevation[id] / provinces.size[id]).collect();
    elevations.sort_by(|a, b| numeric(*a, *b));
    let quantile = |q: f64| -> f64 {
        let at = (q * (elevations.len() as f64 - 1.0)).floor();
        if at < 0.0 { 0.0 } else { elevations.get(at as usize).copied().unwrap_or(0.0) }
    };
    let mountain_level = quantile(0.88);
    let hill_level = quantile(0.72);
    let marsh_level = quantile(0.2);
    for &id in &land_ids {
        let elevation = mean_elevation[id] / provinces.size[id];
        let wet = mean_moisture[id] / provinces.size[id];
        let lat = provinces.latitude(id as i64, height);
        terrain[id] = Some(if elevation >= mountain_level {
            "mountain"
        } else if elevation >= hill_level {
            "hills"
        } else if lat < 0.3 && wet > 0.55 {
            "jungle"
        } else if lat > 0.25 && lat < 0.55 && wet < 0.42 {
            "desert"
        } else if wet > 0.62 && elevation < marsh_level {
            "marsh"
        } else if wet > 0.5 {
            "forest"
        } else {
            "plains"
        });
        order.push(id);
    }
    for &id in &sea_ids {
        terrain[id] = Some("ocean");
        order.push(id);
    }
    for &id in &lake_ids {
        terrain[id] = Some("lakes");
        order.push(id);
    }
    let mut snow_provinces = Vec::new();
    if let Some(reference) = reference_terrain {
        let names = REFERENCE_TERRAIN_NAMES.len();
        let mut votes = vec![0u32; count * names];
        for pixel in 0..width * height {
            if surface_kind[pixel] == LAND {
                // The TS index can spill into the next province or past the end (a dropped store).
                let at = i64::from(provinces.pixel[pixel]) * names as i64 + i64::from(reference[pixel]);
                if let Ok(at) = usize::try_from(at)
                    && at < votes.len()
                {
                    votes[at] = votes[at].wrapping_add(1);
                }
            }
        }
        for &id in &land_ids {
            let mut selected = 0;
            for kind in 1..names {
                if votes[id * names + kind] > votes[id * names + selected] {
                    selected = kind;
                }
            }
            terrain[id] = Some(REFERENCE_TERRAIN_NAMES[selected]);
            if selected == usize::from(REFERENCE_SNOW) {
                snow_provinces.push(id);
            }
        }
    }
    ProvinceTerrain { terrain, order, snow_provinces }
}

// ---------------------------------------------------------------------------------------------
// Graphical terrain

/// `DEFAULT_TERRAIN_INDEX`: the base game's graphical terrain index of each provincial terrain.
pub const DEFAULT_TERRAIN_INDEX: [(&str, f64); 10] = [
    ("plains", 0.0),
    ("forest", 1.0),
    ("hills", 17.0),
    ("desert", 3.0),
    ("mountain", 6.0),
    ("marsh", 9.0),
    ("urban", 13.0),
    ("lakes", 15.0),
    ("ocean", 15.0),
    ("jungle", 21.0),
];

/// One entry of `WorldContext.terrainEntries`: a graphical terrain of the active `common/terrain`
/// files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerrainEntry {
    pub name: String,
    pub index: f64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub texture: Option<f64>,
    pub perm_snow: bool,
}

/// The parts of `WorldContext` the terrain pass reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerrainContext<'a> {
    /// `terrainIndex` as its map entries; a later entry for the same name wins, as with `new Map`.
    pub terrain_index: Option<&'a [(String, f64)]>,
    /// `terrainEntries`.
    pub terrain_entries: Option<&'a [TerrainEntry]>,
}

impl TerrainContext<'_> {
    /// `(context.terrainIndex ?? DEFAULT_TERRAIN_INDEX).get(name)`.
    fn index_of(&self, name: &str) -> Option<f64> {
        match self.terrain_index {
            Some(entries) => entries.iter().rev().find(|(key, _)| key == name).map(|&(_, value)| value),
            None => default_terrain_index(name),
        }
    }
}

fn default_terrain_index(name: &str) -> Option<f64> {
    DEFAULT_TERRAIN_INDEX.iter().find(|(key, _)| *key == name).map(|&(_, value)| value)
}

/// `terrainVariant`: a graphical terrain index of the base game's numbering (farmland 5, sparse
/// forest 4, mountain with grass 20), used only when the active terrain files confirm that index
/// still has that category and draws a tile. Without any terrain files the base game's numbering
/// is assumed.
pub fn terrain_variant(context: &TerrainContext, index: f64, kind: &str) -> Option<f64> {
    match context.terrain_entries {
        None => context.terrain_index.is_none().then_some(index),
        Some(entries) => {
            entries.iter().any(|entry| entry.index == index && entry.kind == kind && entry.texture != Some(255.0) && !entry.perm_snow).then_some(index)
        }
    }
}

/// `visualTerrain` of `generateWorld`: the drawn terrain of a pixel.
#[derive(Clone, Copy, Debug)]
pub struct VisualTerrain<'a> {
    /// `cityPixels`: 15 on urban footprints.
    pub city_pixels: &'a [u8],
    pub surface_kind: &'a [u8],
    pub reference_terrain: Option<&'a [u8]>,
    /// Province id per pixel.
    pub province_pixel: &'a [i32],
    /// The province terrain map, by id ([`ProvinceTerrain::terrain`]).
    pub terrain: &'a [Option<&'a str>],
}

impl<'a> VisualTerrain<'a> {
    pub fn at(&self, pixel: usize) -> &'a str {
        if self.city_pixels[pixel] == 15 {
            return "urban";
        }
        if self.surface_kind[pixel] != LAND {
            return if self.surface_kind[pixel] == LAKE { "lakes" } else { "ocean" };
        }
        if let Some(reference) = self.reference_terrain {
            return REFERENCE_TERRAIN_NAMES.get(usize::from(reference[pixel])).copied().unwrap_or("plains");
        }
        let kind = usize::try_from(self.province_pixel[pixel]).ok().and_then(|id| self.terrain.get(id).copied().flatten()).unwrap_or("plains");
        if kind == "urban" { "plains" } else { kind }
    }
}

/// The snow masks of `SynthesizedTerrain` (geography worlds).
#[derive(Clone, Copy, Debug)]
pub struct SynthesizedSnow<'a> {
    /// 1 where a range's or painted mountain's snow line puts permanent snow.
    pub snow: &'a [u8],
    /// 1 where only the snow line of painted relief puts it (a subset of `snow`).
    pub painted_snow: &'a [u8],
}

/// Input of [`terrain_pass`].
#[derive(Clone, Copy, Debug)]
pub struct TerrainPassInput<'a> {
    pub width: usize,
    pub height: usize,
    pub seed: f64,
    pub surface_kind: &'a [u8],
    pub moisture: &'a [f32],
    /// The written heightmap.
    pub heights: &'a [u8],
    pub provinces: ProvinceArrays<'a>,
    pub visual: VisualTerrain<'a>,
    /// `synthesized` snow masks; `None` for worlds without geography.
    pub synthesized: Option<SynthesizedSnow<'a>>,
    pub context: TerrainContext<'a>,
    /// `spec.colormapProfile === 'calibrated'`.
    pub calibrated: bool,
    pub permanent_snow: Option<&'a PermanentSnowInput>,
    /// `wallMask`: 1 for every pixel of the `wall` at the seam.
    pub wall_mask: Option<&'a [u8]>,
    pub edge: &'a EdgeSpec,
}

/// Output of [`terrain_pass`].
#[derive(Clone, Debug, PartialEq)]
pub struct TerrainPass {
    /// `terrainPixels`: the `terrain.bmp` palette index of every pixel.
    pub terrain_pixels: Vec<u8>,
    /// `colourClasses` for `calibratedColourMap`, only for the calibrated profile.
    pub colour_classes: Option<Vec<u8>>,
    pub snow_count: PermanentSnowCount,
    /// The `MAP_PERMANENT_SNOW_SHARE` note, when there is permanent or drawn snow.
    pub note: Option<WorldNote>,
}

/// The `terrain.bmp` index pass of `generateWorld`: province terrain with snow on ice caps, peaks
/// and snow lines, the wall and rim at the seam, the calibrated variants (farmland, sparse
/// forest, mountain grass), lakes and urban footprints; the colour class of every pixel for the
/// calibrated colour map; and the permanent-snow count and note.
pub fn terrain_pass(input: &TerrainPassInput) -> TerrainPass {
    let TerrainPassInput {
        width,
        height,
        seed,
        surface_kind,
        moisture,
        heights,
        provinces,
        visual,
        synthesized,
        context,
        calibrated,
        permanent_snow,
        wall_mask,
        edge,
    } = *input;
    // Lake pixels use the ocean's graphical terrain: the lake entry names no atlas tile.
    let lake_index = context.index_of("lakes").or_else(|| context.index_of("ocean")).unwrap_or(15.0);
    let farmland_index = if calibrated { terrain_variant(&context, 5.0, "plains") } else { None };
    let sparse_forest_index = if calibrated { terrain_variant(&context, 4.0, "forest") } else { None };
    let mountain_grass_index = if calibrated { terrain_variant(&context, 20.0, "mountain") } else { None };
    let total = width * height;
    let mut terrain_pixels = vec![0u8; total];
    let mut colour_classes = if calibrated { Some(vec![0u8; total]) } else { None };
    let flat_slope = |x: usize, y: usize| -> bool {
        let h = |p: usize| i32::from(heights[p]);
        (h(y * width + (width - 1).min(x + 1)) - h(y * width + x.saturating_sub(1))).abs()
            + (h((height - 1).min(y + 1) * width + x) - h(y.saturating_sub(1) * width + x)).abs()
            <= 2
    };
    // Drawn snow is ordinary land with seasonal snow, as the base game's northern lands are; only
    // ice caps near the poles and high ground keep permanent snow. Snow lines are always permanent.
    let snow_rule = permanent_snow_rule(permanent_snow);
    let reference = visual.reference_terrain;
    let painted_snow = |pixel: usize| -> bool { reference.is_some_and(|r| r[pixel] == REFERENCE_SNOW) && surface_kind[pixel] == LAND };
    let ice_cap_or_peak = |pixel: usize| -> bool {
        pixel_latitude((pixel / width) as f64, height as f64) >= snow_rule.ice_cap_latitude || f64::from(heights[pixel]) >= snow_rule.peak_height
    };
    let synthesized_snow = |pixel: usize| -> bool { synthesized.is_some_and(|s| s.snow[pixel] == 1) };
    let snow_at = |pixel: usize, kind: &str| -> bool {
        if surface_kind[pixel] != LAND {
            return false;
        }
        synthesized_snow(pixel)
            || if reference.is_some() {
                painted_snow(pixel) && ice_cap_or_peak(pixel)
            } else {
                synthesized.is_none() && kind == "mountain" && provinces.latitude(i64::from(provinces.pixel[pixel]), height) > 0.7
            }
    };
    // The base game draws snowy high ground with its mountain entry (16) and flat ice caps with
    // its plains entry (19), both `perm_snow = yes`.
    let snow_index = |pixel: usize| -> f64 {
        if reference.is_none() || synthesized_snow(pixel) || f64::from(heights[pixel]) >= snow_rule.peak_height { 16.0 } else { 19.0 }
    };
    let mut snow_count = PermanentSnowCount::default();
    // A wall takes the look of the land it meets, row by row on each side.
    let wall_look = wall_mask.map(|wall| {
        let land_kind = |pixel: usize| -> Option<WallTerrainKind> {
            if surface_kind[pixel] != LAND {
                return None;
            }
            let kind = visual.at(pixel);
            if snow_at(pixel, kind) {
                return Some(WallTerrainKind::Snow);
            }
            Some(WallTerrainKind::from_name(kind).unwrap_or(WallTerrainKind::Plains))
        };
        wall_row_kinds(edge, width, height, wall, &land_kind)
    });
    let lookup = |name: &str| -> f64 { context.index_of(name).or_else(|| default_terrain_index(name)).unwrap_or(0.0) };
    for pixel in 0..total {
        let kind = visual.at(pixel);
        let snowy = snow_at(pixel, kind);
        let x = pixel % width;
        let walled = match (&wall_look, wall_mask) {
            (Some((west, east)), Some(wall)) if wall[pixel] == 1 && surface_kind[pixel] == LAND => {
                let rows = if (x as f64) < width as f64 / 2.0 { west } else { east };
                rows.get((pixel - x) / width).copied()
            }
            _ => None,
        };
        let rimmed = walled.is_none() && wall_look.is_none() && rim_strength(edge, width, x) > 0.35 && surface_kind[pixel] == LAND;
        let mut index = match walled {
            Some(WallTerrainKind::Snow) => 16.0,
            Some(wall) => lookup(wall.name()),
            None if snowy => snow_index(pixel),
            None if rimmed => 16.0,
            None if kind == "lakes" => lake_index,
            None => lookup(kind),
        };
        let mut colour: &str = match walled {
            Some(wall) => wall.name(),
            None if kind == "lakes" || kind == "ocean" || kind == "urban" => kind,
            None if snowy || rimmed => "snow",
            None => kind,
        };
        if surface_kind[pixel] == LAND {
            if walled.is_some() || rimmed {
                snow_count.edge += 1;
            } else {
                snow_count.land += 1;
                if snowy {
                    snow_count.permanent += 1;
                    match synthesized {
                        Some(s) if s.snow[pixel] == 1 => {
                            if s.painted_snow[pixel] == 1 {
                                snow_count.painted_snow_lines += 1;
                            } else {
                                snow_count.range_snow_lines += 1;
                            }
                        }
                        _ => snow_count.drawn_snow += 1,
                    }
                }
                if painted_snow(pixel) {
                    snow_count.painted += 1;
                    if !snowy {
                        snow_count.seasonal += 1;
                    }
                }
            }
        }
        if calibrated && walled.is_none() && !snowy && !rimmed && surface_kind[pixel] == LAND {
            // Variant graphical terrains by rule, so one class is not one flat texture.
            let y = (pixel - x) / width;
            let (fx, fy) = (x as f64, y as f64);
            if kind == "plains" && farmland_index.is_some() && f64::from(moisture[pixel]) >= 0.6 && flat_slope(x, y) {
                index = farmland_index.unwrap_or(index);
                colour = "farmland";
            } else if kind == "forest" && sparse_forest_index.is_some() && fractal(seed + 7001.0, fx, fy, 16f64.max(width as f64 / 30.0), 3) < 0.42 {
                index = sparse_forest_index.unwrap_or(index);
            } else if kind == "mountain"
                && mountain_grass_index.is_some()
                && f64::from(moisture[pixel]) > 0.45
                && fractal(seed + 7919.0, fx, fy, 16f64.max(width as f64 / 20.0), 3) > 0.5
            {
                index = mountain_grass_index.unwrap_or(index);
            }
        }
        terrain_pixels[pixel] = to_uint8(index);
        if let Some(classes) = colour_classes.as_mut() {
            classes[pixel] = ColourClass::from_name(colour).unwrap_or(ColourClass::Plains).code();
        }
    }
    let note = (snow_count.permanent > 0 || snow_count.painted > 0).then(|| permanent_snow_note(&snow_count, permanent_snow, false));
    TerrainPass { terrain_pixels, colour_classes, snow_count, note }
}

/// `trees.bmp`: its size and palette indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreePixels {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// The `trees.bmp` pass of `generateWorld`: 75/256 of the map size, forests and jungles only.
pub fn trees_pass(width: usize, height: usize, seed: f64, moisture: &[f32], visual: &VisualTerrain) -> TreePixels {
    let tree_width = js_round(width as f64 * 75.0 / 256.0) as usize;
    let tree_height = js_round(height as f64 * 75.0 / 256.0) as usize;
    let mut pixels = vec![0u8; tree_width * tree_height];
    for y in 0..tree_height {
        for x in 0..tree_width {
            let source =
                ((y as f64 * height as f64) / tree_height as f64).floor() as usize * width + ((x as f64 * width as f64) / tree_width as f64).floor() as usize;
            let kind = visual.at(source);
            let dense = f64::from(moisture[source]) > 0.6;
            pixels[y * tree_width + x] = if lattice(seed + 32_452_843.0, x as f64, y as f64) > if dense { 0.5 } else { 0.3 } {
                0
            } else if kind == "forest" {
                if dense { 6 } else { 5 }
            } else if kind == "jungle" {
                if dense { 29 } else { 28 }
            } else {
                0
            };
        }
    }
    TreePixels { width: tree_width, height: tree_height, pixels }
}

/// The `lights` of `calibratedColourMap`: alpha 200 on urban footprints.
pub fn city_lights(city_pixels: &[u8]) -> Vec<u8> {
    city_pixels.iter().map(|&value| if value == 15 { 200 } else { 0 }).collect()
}

/// Land tint of the legacy colour map by drawn terrain (`tint`).
const LEGACY_TINT: [(&str, [f64; 3]); 10] = [
    ("plains", [121.0, 133.0, 76.0]),
    ("forest", [72.0, 96.0, 54.0]),
    ("hills", [128.0, 117.0, 80.0]),
    ("mountain", [132.0, 124.0, 112.0]),
    ("desert", [196.0, 170.0, 116.0]),
    ("jungle", [56.0, 92.0, 48.0]),
    ("marsh", [92.0, 104.0, 74.0]),
    ("urban", [128.0, 120.0, 104.0]),
    ("lakes", [70.0, 96.0, 110.0]),
    ("ocean", [50.0, 70.0, 92.0]),
];

/// The legacy (non-calibrated) colour map of `generateWorld`, half size, BGRA rows top to bottom.
/// `None` where a pixel's drawn terrain has no tint, where TS throws a `TypeError`.
pub fn legacy_colour_map(width: usize, height: usize, moisture: &[f32], visual: &VisualTerrain) -> Option<Vec<u8>> {
    let (half_width, half_height) = (width / 2, height / 2);
    let mut colormap = vec![0u8; half_width * half_height * 4];
    for y in 0..half_height {
        for x in 0..half_width {
            // DDS rows run top to bottom, like the bitmaps' top-left coordinates used here.
            let source = y * 2 * width + x * 2;
            let kind = visual.at(source);
            let color = LEGACY_TINT.iter().find(|(name, _)| *name == kind)?.1;
            let shade = 0.85 + f64::from(moisture[source]) * 0.3;
            let offset = (y * half_width + x) * 4;
            colormap[offset] = to_uint8(255f64.min(js_round(color[2] * shade)));
            colormap[offset + 1] = to_uint8(255f64.min(js_round(color[1] * shade)));
            colormap[offset + 2] = to_uint8(255f64.min(js_round(color[0] * shade)));
            colormap[offset + 3] = if visual.city_pixels[source] == 15 { 200 } else { 0 };
        }
    }
    Some(colormap)
}

/// The rim darkening of the colour map at a `rim` or `wall` seam, in place.
pub fn darken_rim(colormap: &mut [u8], width: usize, height: usize, surface_kind: &[u8], edge: &EdgeSpec) {
    if !has_rim_range(edge) {
        return;
    }
    let (half_width, half_height) = (width / 2, height / 2);
    for y in 0..half_height {
        for x in 0..half_width {
            let strength = rim_strength(edge, width, x * 2);
            if strength == 0.0 || surface_kind[y * 2 * width + x * 2] != LAND {
                continue;
            }
            let factor = 1.0 - (1.0 - RIM_COLOUR_FACTOR) * strength;
            let offset = (y * half_width + x) * 4;
            for channel in &mut colormap[offset..offset + 3] {
                *channel = to_uint8(js_round(f64::from(*channel) * factor));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_edge() -> EdgeSpec {
        EdgeSpec { mode: EdgeMode::SeaBand, band_px: 0.0, polar_px: 0.0, rim_px: 0.0, wall_terrain: None }
    }

    #[test]
    fn snow_rule_and_latitude() {
        assert_eq!(permanent_snow_rule(None), PermanentSnowRule { ice_cap_latitude: 0.8, peak_height: 150.0, painted_height: None });
        let snowlines = PermanentSnowInput::Snowlines("snowlines".into());
        assert_eq!(permanent_snow_rule(Some(&snowlines)).peak_height, 256.0);
        let rule = PermanentSnowInput::Rule { ice_cap_latitude: None, peak_height: Some(200.0), painted_height: Some(180.0) };
        assert_eq!(permanent_snow_rule(Some(&rule)), PermanentSnowRule { ice_cap_latitude: 0.8, peak_height: 200.0, painted_height: Some(180.0) });
        assert_eq!(pixel_latitude(0.0, 10.0), 0.9);
        assert_eq!(pixel_latitude(4.5, 10.0), 0.0);
        let parsed: PermanentSnowInput = serde_json::from_str(r#"{"peakHeight":120}"#).unwrap();
        assert_eq!(permanent_snow_rule(Some(&parsed)).peak_height, 120.0);
    }

    #[test]
    fn snow_note_reads_like_the_typescript() {
        let count =
            PermanentSnowCount { permanent: 50, range_snow_lines: 10, painted_snow_lines: 30, drawn_snow: 10, painted: 4, seasonal: 2, land: 1000, edge: 7 };
        let note = permanent_snow_note(&count, None, false);
        assert_eq!(note.code, "MAP_PERMANENT_SNOW_SHARE");
        assert_eq!(note.severity, "warning");
        assert_eq!(
            note.message,
            "Permanent snow covers 5.00% of the land (50 pixels), 6.6 times the base game's 0.76%; 2 of 4 drawn snow pixels are ordinary land with seasonal snow. The game draws permanent snow as bright ice; 30 of them lie above the snow line of painted mountains, volcanoes and impassable land: raise permanentSnow.paintedHeight (256 puts none)"
        );
        let details = note.details.unwrap();
        assert_eq!(details["share"], json!(0.05));
        assert_eq!(details["ratio"], json!(6.58));
        assert_eq!(details["permanentSnow"], json!({ "iceCapLatitude": 0.8, "peakHeight": 150 }));
        let low = PermanentSnowCount { permanent: 1, land: 1000, ..Default::default() };
        let estimate = permanent_snow_note(&low, Some(&PermanentSnowInput::Snowlines("snowlines".into())), true);
        assert_eq!(estimate.severity, "info");
        assert!(
            estimate
                .message
                .starts_with("Estimated from the half-resolution relief of this check, permanent snow would cover 0.10% of the land (1 pixels), 0.1 times")
        );
        assert_eq!(estimate.details.unwrap()["grid"], json!("half-resolution"));
    }

    #[test]
    fn provinces_classify_by_elevation_moisture_and_latitude() {
        // Four land provinces in a 4x1 strip, one sea; elevation rises to the east.
        let pixel = [0, 1, 2, 3, 4];
        let kind = [LAND, LAND, LAND, LAND, SEA];
        let size = [1.0; 5];
        let sum_y = [0.0; 5];
        let elevation = [0.1f32, 0.2, 0.3, 0.9, 0.0];
        let moisture = [0.9f32, 0.3, 0.6, 0.5, 0.5];
        let surface_kind = kind;
        let input = ProvinceTerrainInput {
            width: 5,
            height: 1,
            provinces: ProvinceArrays { pixel: &pixel, kind: &kind, size: &size, sum_y: &sum_y },
            surface_kind: &surface_kind,
            elevation: &elevation,
            moisture: &moisture,
            reference_terrain: None,
        };
        let result = classify_province_terrain(&input);
        // Quantiles over [0.1,0.2,0.3,0.9]: 0.88 -> index 2 (0.3), 0.72 -> 2, 0.2 -> 0.
        // Latitude of row 0 of a 1-row map is 1 (centre y 0 / 1 - 0.5).
        assert_eq!(result.terrain, vec![Some("forest"), Some("plains"), Some("mountain"), Some("mountain"), Some("ocean")]);
        assert_eq!(result.order, vec![0, 1, 2, 3, 4]);
        let reference = [4u8, 3, 0, 8, 0];
        let with_reference = classify_province_terrain(&ProvinceTerrainInput { reference_terrain: Some(&reference), ..input });
        assert_eq!(with_reference.terrain[0], Some("plains"));
        assert_eq!(with_reference.terrain[1], Some("mountain"));
        assert_eq!(with_reference.terrain[3], Some("jungle"));
        assert_eq!(with_reference.snow_provinces, vec![0]);
    }

    #[test]
    fn terrain_pass_maps_types_and_counts_snow() {
        let (width, height) = (4, 2);
        let surface_kind = [LAND, LAND, LAKE, SEA, LAND, LAND, LAND, LAND];
        let province_pixel = [0, 0, 1, 2, 3, 3, 3, 3];
        let terrain = [Some("mountain"), Some("lakes"), Some("ocean"), Some("forest")];
        let city = [0, 15, 0, 0, 0, 0, 0, 0];
        let kind = [LAND, LAKE, SEA, LAND];
        let size = [2.0, 1.0, 1.0, 4.0];
        let sum_y = [0.0, 0.0, 0.0, 4.0];
        let provinces = ProvinceArrays { pixel: &province_pixel, kind: &kind, size: &size, sum_y: &sum_y };
        let visual =
            VisualTerrain { city_pixels: &city, surface_kind: &surface_kind, reference_terrain: None, province_pixel: &province_pixel, terrain: &terrain };
        let moisture = [0.5f32; 8];
        let heights = [100u8; 8];
        let edge = no_edge();
        let input = TerrainPassInput {
            width,
            height,
            seed: 1.0,
            surface_kind: &surface_kind,
            moisture: &moisture,
            heights: &heights,
            provinces,
            visual,
            synthesized: None,
            context: TerrainContext::default(),
            calibrated: true,
            permanent_snow: None,
            wall_mask: None,
            edge: &edge,
        };
        let pass = terrain_pass(&input);
        // Province 0 lies on row 0 of 2 (latitude 0.5 * 2 = ... |0/2 - 0.5| * 2 = 1 > 0.7): snowy
        // mountain, index 16; urban 13; lake 15; ocean 15; forest 1 or sparse forest 4.
        assert_eq!(&pass.terrain_pixels[..4], &[16, 13, 15, 15]);
        assert!(pass.terrain_pixels[4..].iter().all(|&i| i == 1 || i == 4));
        assert_eq!(pass.snow_count.permanent, 1);
        assert_eq!(pass.snow_count.drawn_snow, 1);
        assert_eq!(pass.snow_count.land, 6);
        let classes = pass.colour_classes.unwrap();
        assert_eq!(&classes[..4], &[8, 9, 10, 11]);
        assert_eq!(classes[4], 2);
        assert_eq!(pass.note.unwrap().code, "MAP_PERMANENT_SNOW_SHARE");
        let legacy = terrain_pass(&TerrainPassInput { calibrated: false, ..input });
        assert!(legacy.colour_classes.is_none());
        assert!(legacy.terrain_pixels[4..].iter().all(|&i| i == 1));
        let n = 256 * 256;
        let (wet, ids, cities, lands) = (vec![0.7f32; n], vec![0i32; n], vec![0u8; n], vec![LAND; n]);
        let forest = [Some("forest")];
        let visual = VisualTerrain { terrain: &forest, province_pixel: &ids, city_pixels: &cities, surface_kind: &lands, reference_terrain: None };
        let trees = trees_pass(256, 256, 3.0, &wet, &visual);
        assert_eq!((trees.width, trees.height), (75, 75));
        assert!(trees.pixels.iter().all(|&p| p == 0 || p == 6));
        assert!(trees.pixels.contains(&6));
    }

    #[test]
    fn walls_take_the_look_of_the_land_they_meet() {
        let (width, height) = (6, 20);
        let mut wall = vec![0u8; width * height];
        for y in 0..height {
            wall[y * width] = 1;
            wall[y * width + width - 1] = 1;
        }
        let edge = EdgeSpec {
            mode: EdgeMode::Wall,
            band_px: 0.0,
            polar_px: 0.0,
            rim_px: 2.0,
            wall_terrain: Some(WallTerrain::Segments(vec![WallSegment { y0: 18.0, y1: 40.0, kind: WallTerrainKind::Jungle }])),
        };
        let land = |pixel: usize| if pixel % width == 1 { Some(WallTerrainKind::Desert) } else { None };
        let (west, east) = wall_row_kinds(&edge, width, height, &wall, &land);
        assert!(west[..18].iter().all(|&k| k == WallTerrainKind::Desert));
        assert_eq!(&west[18..], &[WallTerrainKind::Jungle, WallTerrainKind::Jungle]);
        // East meets only water short of the west wall's desert column? Column 1 is reached
        // within the reach of 16, so it is desert too.
        assert!(east[..18].iter().all(|&k| k == WallTerrainKind::Desert));
        assert_eq!(rim_strength(&edge, 100, 0), 1.0);
        assert_eq!(rim_strength(&edge, 100, 2), 0.0);
        assert_eq!(rim_strength(&no_edge(), 100, 0), 0.0);
    }
}
