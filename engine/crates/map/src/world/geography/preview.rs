//! Ported from `src/hoi4_agent_tools/map/geography/preview.ts`: the offline overlay and the JSON
//! report of a prepared geography model (`renderGeographyOverlay`, `buildGeographyReport`,
//! `buildGeographyArtifacts`).
//!
//! The overlay is drawn with the bitmap font and integer blending of the TypeScript, so its RGB
//! pixels are the TypeScript ones bit for bit; the report is canonical JSON of the same values.
//! [`build_geography_artifacts`] returns the two artifacts as data ([`ArtifactWrite`]) for the
//! caller to publish. The PNG is encoded by the `png` crate, not libpng, so the encoded bytes
//! differ from the TypeScript server's and a comparison is by decoded pixels.

use std::collections::BTreeMap;

use hoi4_artifacts::image::RenderBudget;
use hoi4_artifacts::store::ArtifactWrite;
use hoi4_core::canonical::{canonical_json, compare_code_units};
use hoi4_core::diagnostics::{Diagnostic, Severity};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::preparation::{EdgeBand, GeographySource, PreparedGeography};
use super::{
    GEOGRAPHY_FEATURE_KINDS, GeoPoint, GeographyFeatureKind, RasterGrid, ResolvedArea, ResolvedBiome, ResolvedGeography, ResolvedLake, ResolvedLand, ResolvedPass,
    ResolvedPlace, ResolvedPlateau, ResolvedRange, ResolvedRegion, ResolvedRiver, ResolvedRiverEnd, ResolvedRoad, ResolvedSea, ResolvedSite, ResolvedStrait,
    ResolvedStraitEnd, ResolvedVolcano, RowStrip, area_pixels, create_band_strip, rasterize_band_strip, sample_along, scan_area_strip, segment_count,
};
use crate::model::MapError;
use crate::relief::math::js_round;
use crate::world::preview::{encode_png_rgb, store_error};

type Color = [u8; 3];

const OVERLAY_MAX_WIDTH: f64 = 1_536.0;
const OVERLAY_MAX_HEIGHT: f64 = 1_024.0;
const LABEL_LIMIT: usize = 320;

const OPEN_WATER: Color = [20, 36, 60];
const SEA_SHELF: Color = [52, 96, 134];
const SEA_OPEN: Color = [36, 68, 108];
const SEA_ABYSS: Color = [22, 44, 80];
const LAND: Color = [138, 150, 100];
const LAKE: Color = [90, 150, 205];
const RIVER: Color = [96, 170, 235];
const RANGE: Color = [120, 92, 64];
const RANGE_BARRIER: Color = [200, 60, 50];
const PLATEAU: Color = [220, 210, 170];
const VOLCANO: Color = [235, 90, 40];
const STRAIT: Color = [220, 90, 200];
const PASS: Color = [255, 224, 90];
const SITE: Color = [250, 250, 250];
const ROAD: Color = [200, 190, 160];
const PLACE: Color = [250, 210, 120];
const REGION: Color = [255, 255, 255];
const ERROR: Color = [255, 40, 40];
const WARNING: Color = [255, 165, 0];
const EDGE: Color = [0, 0, 0];

/// `biomeColors`, in the TypeScript key order.
const BIOME_COLORS: [(&str, Color); 9] = [
    ("forest", [40, 110, 56]),
    ("desert", [214, 188, 112]),
    ("marsh", [88, 140, 130]),
    ("ice", [236, 242, 248]),
    ("plains", [168, 190, 104]),
    ("farmland", [196, 200, 90]),
    ("jungle", [26, 92, 52]),
    ("steppe", [190, 176, 110]),
    ("tundra", [170, 184, 176]),
];

fn biome_color(name: &str) -> Option<Color> {
    BIOME_COLORS.iter().find(|(key, _)| *key == name).map(|(_, color)| *color)
}

/// The 5 by 7 glyphs, one 5-bit row per entry, so labels never depend on installed fonts.
fn glyph(letter: u16) -> Option<[u8; 7]> {
    let letter = char::from_u32(u32::from(letter))?;
    Some(match letter {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'B' => [0x1e, 0x11, 0x11, 0x1e, 0x11, 0x11, 0x1e],
        'C' => [0x0e, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0e],
        'D' => [0x1c, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1c],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'G' => [0x0e, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0f],
        'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0c],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
        'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'Q' => [0x0e, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0d],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0a],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1f],
        '-' => [0, 0, 0, 0x1f, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0x1f],
        '.' => [0, 0, 0, 0, 0, 0x0c, 0x0c],
        _ => return None,
    })
}

/// The pixel box a label occupies.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PixelBox {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

/// `Canvas`: packed 8-bit RGB, row by row.
struct Canvas {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, background: Color) -> Self {
        let mut data = Vec::with_capacity(width * height * 3);
        for _ in 0..width * height {
            data.extend_from_slice(&background);
        }
        Self { width, height, data }
    }

    fn blend(&mut self, x: i64, y: i64, color: Color, alpha: u32) {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let base = (y as usize * self.width + x as usize) * 3;
        for (channel, value) in color.iter().enumerate() {
            let below = u32::from(self.data[base + channel]);
            self.data[base + channel] = ((u32::from(*value) * alpha + below * (255 - alpha) + 127) / 255) as u8;
        }
    }

    fn fill_area(&mut self, area: &ResolvedArea, color: Color, alpha: u32) {
        let grid = RasterGrid { width: self.width, height: self.height };
        let strip = RowStrip { y0: 0, y1: self.height };
        scan_area_strip(area, grid, strip, |y, x0, x1| {
            for x in x0..x1 {
                self.blend(x as i64, y as i64, color, alpha);
            }
        });
    }

    fn outline_area(&mut self, area: &ResolvedArea, color: Color, thickness: i64) {
        let (width, height) = (self.width as f64, self.height as f64);
        for ring in area.outers.iter().chain(area.holes.iter()) {
            for index in 0..ring.xs.len() {
                let next = (index + 1) % ring.xs.len();
                self.line(ring.xs[index] * width, ring.ys[index] * height, ring.xs[next] * width, ring.ys[next] * height, color, thickness);
            }
        }
    }

    fn line(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, color: Color, thickness: i64) {
        let steps = f64::max(1.0, f64::max((x1 - x0).abs(), (y1 - y0).abs()).ceil());
        let half = (thickness as f64 / 2.0).floor() as i64;
        let count = steps as u64;
        for step in 0..=count {
            let x = (x0 + ((x1 - x0) * step as f64) / steps).floor() as i64;
            let y = (y0 + ((y1 - y0) * step as f64) / steps).floor() as i64;
            for dy in -half..thickness - half {
                for dx in -half..thickness - half {
                    self.blend(x + dx, y + dy, color, 255);
                }
            }
        }
    }

    fn disc(&mut self, cx: f64, cy: f64, radius: f64, color: Color, alpha: u32) {
        let r = radius.ceil() as i64;
        let (fx, fy) = (cx.floor() as i64, cy.floor() as i64);
        for dy in -r..=r {
            for dx in -r..=r {
                if ((dx * dx + dy * dy) as f64) <= radius * radius {
                    self.blend(fx + dx, fy + dy, color, alpha);
                }
            }
        }
    }

    /// An opaque two pixel ring, readable over any fill.
    fn ring(&mut self, cx: f64, cy: f64, radius: f64, color: Color) {
        let outer = radius * radius;
        let inner = (radius - 2.0) * (radius - 2.0);
        let r = radius.ceil() as i64;
        let (fx, fy) = (cx.floor() as i64, cy.floor() as i64);
        for dy in -r..=r {
            for dx in -r..=r {
                let distance = (dx * dx + dy * dy) as f64;
                if distance <= outer && distance >= inner {
                    self.blend(fx + dx, fy + dy, color, 255);
                }
            }
        }
    }

    fn square(&mut self, cx: f64, cy: f64, half: i64, color: Color) {
        let (fx, fy) = (cx.floor() as i64, cy.floor() as i64);
        for dy in -half..=half {
            for dx in -half..=half {
                self.blend(fx + dx, fy + dy, color, 255);
            }
        }
    }

    /// Draw text; returns its pixel box.
    fn text(&mut self, text: &str, cx: f64, cy: f64, scale: i64) -> PixelBox {
        // `text.toUpperCase().slice(0, 24)` in UTF-16 code units.
        let label: Vec<u16> = text.to_uppercase().encode_utf16().take(24).collect();
        let scale_f = scale as f64;
        let width = label.len() as f64 * 6.0 * scale_f - scale_f;
        let height = 7.0 * scale_f;
        let x0 = f64::max(0.0, f64::min(self.width as f64 - width, (cx - width / 2.0).floor())) as i64;
        let y0 = f64::max(0.0, f64::min(self.height as f64 - height, (cy - height / 2.0).floor())) as i64;
        for (pass, color) in [(1i64, [0u8, 0, 0]), (0, [255, 255, 255])] {
            for (index, unit) in label.iter().enumerate() {
                let Some(rows) = glyph(*unit) else { continue };
                for (row, bits) in rows.iter().enumerate() {
                    for column in 0..5 {
                        if (bits >> (4 - column)) & 1 == 0 {
                            continue;
                        }
                        for sy in 0..scale {
                            for sx in 0..scale {
                                self.blend(
                                    x0 + (index as i64 * 6 + column as i64) * scale + sx + pass * scale,
                                    y0 + row as i64 * scale + sy + pass * scale,
                                    color,
                                    255,
                                );
                            }
                        }
                    }
                }
            }
        }
        PixelBox { x0: x0 as f64, y0: y0 as f64, x1: x0 as f64 + width + scale_f, y1: y0 as f64 + height + scale_f }
    }
}

fn sea_color(depth: &str) -> Color {
    match depth {
        "shelf" => SEA_SHELF,
        "abyss" => SEA_ABYSS,
        _ => SEA_OPEN,
    }
}

fn round6(value: f64) -> f64 {
    js_round(value * 1e6) / 1e6
}

/// One entry of the overlay legend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LegendEntry {
    pub layer: String,
    pub color: [u8; 3],
    pub meaning: String,
}

/// `GeographyOverlay`.
#[derive(Debug, Clone)]
pub struct GeographyOverlay {
    /// Packed 8-bit RGB, row by row.
    pub rgb: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub labels: usize,
    pub legend: Vec<LegendEntry>,
}

fn entry(layer: impl Into<String>, color: Color, meaning: impl Into<String>) -> LegendEntry {
    LegendEntry { layer: layer.into(), color, meaning: meaning.into() }
}

/// The `legend` constant of the TypeScript, in its order.
pub fn overlay_legend() -> Vec<LegendEntry> {
    let mut legend = vec![
        entry("open-water", OPEN_WATER, "Water that no sea, lake or land feature claims"),
        entry("sea", SEA_OPEN, "Sea; shelf is lighter and abyss darker"),
        entry("land", LAND, "Land with no biome polygon on top"),
    ];
    for (name, color) in BIOME_COLORS {
        legend.push(entry(format!("biome:{name}"), color, format!("Biome {name}, drawn in ascending priority z")));
    }
    legend.extend([
        entry("plateau", PLATEAU, "Plateau (light tint)"),
        entry("lake", LAKE, "Lake"),
        entry("river", RIVER, "River through source, via points and mouth; width follows size"),
        entry("range", RANGE, "Mountain range footprint (half-width) with its crest line"),
        entry("range-barrier", RANGE_BARRIER, "Crest line of a range with an impassable or fort-line barrier"),
        entry("pass", PASS, "Pass position on its range"),
        entry("volcano", VOLCANO, "Volcano cone with crater"),
        entry("strait", STRAIT, "Strait between its two ends"),
        entry("site", SITE, "Site; a larger square is a capital"),
        entry("road", ROAD, "Road (dashed line)"),
        entry("place", PLACE, "Named place: cape, bay, gulf, reef or landmark (ring)"),
        entry("edge-band", EDGE, "Darkened default edge band where land is cut by the world wrap"),
        entry("error", ERROR, "Outline of a feature with an error diagnostic"),
        entry("warning", WARNING, "Outline of a feature with a warning diagnostic"),
    ]);
    legend
}

/// A feature of the resolved model of any kind (`ResolvedFeature`).
#[derive(Debug, Clone, Copy)]
pub enum ResolvedFeature<'a> {
    Sea(&'a ResolvedSea),
    Land(&'a ResolvedLand),
    Region(&'a ResolvedRegion),
    Range(&'a ResolvedRange),
    Pass(&'a ResolvedPass),
    Volcano(&'a ResolvedVolcano),
    Plateau(&'a ResolvedPlateau),
    River(&'a ResolvedRiver),
    Lake(&'a ResolvedLake),
    Biome(&'a ResolvedBiome),
    Strait(&'a ResolvedStrait),
    Site(&'a ResolvedSite),
    Road(&'a ResolvedRoad),
    Place(&'a ResolvedPlace),
}

impl<'a> ResolvedFeature<'a> {
    pub fn id(&self) -> &'a str {
        match self {
            Self::Sea(f) => &f.id,
            Self::Land(f) => &f.id,
            Self::Region(f) => &f.id,
            Self::Range(f) => &f.id,
            Self::Pass(f) => &f.id,
            Self::Volcano(f) => &f.id,
            Self::Plateau(f) => &f.id,
            Self::River(f) => &f.id,
            Self::Lake(f) => &f.id,
            Self::Biome(f) => &f.id,
            Self::Strait(f) => &f.id,
            Self::Site(f) => &f.id,
            Self::Road(f) => &f.id,
            Self::Place(f) => &f.id,
        }
    }

    pub fn name(&self) -> Option<&'a str> {
        match self {
            Self::Sea(f) => f.name.as_deref(),
            Self::Land(f) => f.name.as_deref(),
            Self::Region(f) => f.name.as_deref(),
            Self::Range(f) => f.name.as_deref(),
            Self::Pass(f) => f.name.as_deref(),
            Self::Volcano(f) => f.name.as_deref(),
            Self::Plateau(f) => f.name.as_deref(),
            Self::River(f) => f.name.as_deref(),
            Self::Lake(f) => f.name.as_deref(),
            Self::Biome(f) => f.name.as_deref(),
            Self::Strait(f) => f.name.as_deref(),
            Self::Site(f) => f.name.as_deref(),
            Self::Road(f) => f.name.as_deref(),
            Self::Place(f) => f.name.as_deref(),
        }
    }

    pub fn kind(&self) -> GeographyFeatureKind {
        match self {
            Self::Sea(_) => GeographyFeatureKind::Sea,
            Self::Land(_) => GeographyFeatureKind::Land,
            Self::Region(_) => GeographyFeatureKind::Region,
            Self::Range(_) => GeographyFeatureKind::Range,
            Self::Pass(_) => GeographyFeatureKind::Pass,
            Self::Volcano(_) => GeographyFeatureKind::Volcano,
            Self::Plateau(_) => GeographyFeatureKind::Plateau,
            Self::River(_) => GeographyFeatureKind::River,
            Self::Lake(_) => GeographyFeatureKind::Lake,
            Self::Biome(_) => GeographyFeatureKind::Biome,
            Self::Strait(_) => GeographyFeatureKind::Strait,
            Self::Site(_) => GeographyFeatureKind::Site,
            Self::Road(_) => GeographyFeatureKind::Road,
            Self::Place(_) => GeographyFeatureKind::Place,
        }
    }

    /// `'area' in feature ? feature.area : undefined`.
    pub fn area(&self) -> Option<&'a ResolvedArea> {
        match self {
            Self::Sea(f) => Some(&f.area),
            Self::Land(f) => Some(&f.area),
            Self::Region(f) => f.area.as_ref(),
            Self::Plateau(f) => Some(&f.area),
            Self::Lake(f) => Some(&f.area),
            Self::Biome(f) => Some(&f.area),
            _ => None,
        }
    }
}

/// `ResolvedGeography.features()`: every feature grouped by kind, biomes sorted by id.
pub fn geography_features(geography: &ResolvedGeography) -> Vec<ResolvedFeature<'_>> {
    let mut biomes: Vec<&ResolvedBiome> = geography.biomes.iter().collect();
    biomes.sort_by(|a, b| compare_code_units(&a.id, &b.id));
    let mut features = Vec::new();
    features.extend(geography.seas.iter().map(ResolvedFeature::Sea));
    features.extend(geography.lands.iter().map(ResolvedFeature::Land));
    features.extend(geography.regions.iter().map(ResolvedFeature::Region));
    features.extend(geography.ranges.iter().map(ResolvedFeature::Range));
    features.extend(geography.passes.iter().map(ResolvedFeature::Pass));
    features.extend(geography.volcanoes.iter().map(ResolvedFeature::Volcano));
    features.extend(geography.plateaus.iter().map(ResolvedFeature::Plateau));
    features.extend(geography.rivers.iter().map(ResolvedFeature::River));
    features.extend(geography.lakes.iter().map(ResolvedFeature::Lake));
    features.extend(biomes.into_iter().map(ResolvedFeature::Biome));
    features.extend(geography.straits.iter().map(ResolvedFeature::Strait));
    features.extend(geography.sites.iter().map(ResolvedFeature::Site));
    features.extend(geography.roads.iter().map(ResolvedFeature::Road));
    features.extend(geography.places.iter().map(ResolvedFeature::Place));
    features
}

/// `ResolvedGeography.find(id)`: the feature with this id; a later feature replaces an earlier one
/// of the same id, as the TypeScript `Map` built from `features()` does.
pub fn find_feature<'a>(geography: &'a ResolvedGeography, id: &str) -> Option<ResolvedFeature<'a>> {
    geography_features(geography).into_iter().rfind(|feature| feature.id() == id)
}

fn river_end_point(end: &ResolvedRiverEnd) -> Option<GeoPoint> {
    match end {
        ResolvedRiverEnd::Point { x, y } | ResolvedRiverEnd::Lake { x, y, .. } => Some(GeoPoint { x: *x, y: *y }),
        ResolvedRiverEnd::Sea { .. } | ResolvedRiverEnd::River { .. } => None,
    }
}

fn anchor_of(feature: &ResolvedFeature) -> Option<GeoPoint> {
    match feature {
        ResolvedFeature::Range(range) => {
            let middle = range.path.xs.len() / 2;
            Some(GeoPoint { x: range.path.xs[middle], y: range.path.ys[middle] })
        }
        ResolvedFeature::River(river) => {
            let ends: Vec<GeoPoint> = std::iter::once(&river.source)
                .chain(river.via.iter().map(|_| &river.source).take(0))
                .filter_map(river_end_point)
                .chain(river.via.iter().copied())
                .chain(river_end_point(&river.mouth))
                .collect();
            ends.get(ends.len() / 2).copied()
        }
        ResolvedFeature::Volcano(volcano) => Some(volcano.at),
        ResolvedFeature::Site(site) => Some(site.at),
        ResolvedFeature::Place(place) => Some(place.at),
        ResolvedFeature::Road(road) => {
            let middle = road.path.xs.len() / 2;
            Some(GeoPoint { x: road.path.xs[middle], y: road.path.ys[middle] })
        }
        ResolvedFeature::Pass(pass) => Some(pass.position),
        ResolvedFeature::Strait(strait) => match &strait.between[0] {
            ResolvedStraitEnd::Point { x, y, .. } => Some(GeoPoint { x: *x, y: *y }),
            ResolvedStraitEnd::Land { .. } => None,
        },
        _ => None,
    }
}

struct LabelCandidate<'a> {
    id: &'a str,
    x: f64,
    y: f64,
    priority: i32,
    size: f64,
}

fn label_candidates(geography: &ResolvedGeography) -> Vec<LabelCandidate<'_>> {
    let mut list: Vec<LabelCandidate> = Vec::new();
    let mut add = |feature: ResolvedFeature<'_>, priority: i32, size: f64| {
        let point = feature.area().map(|area| area.interior).or_else(|| anchor_of(&feature));
        if let Some(point) = point {
            // The id borrows from the geography, which outlives the list.
            let id: &str = match feature {
                ResolvedFeature::Sea(f) => &f.id,
                ResolvedFeature::Land(f) => &f.id,
                ResolvedFeature::Range(f) => &f.id,
                ResolvedFeature::Lake(f) => &f.id,
                ResolvedFeature::River(f) => &f.id,
                ResolvedFeature::Volcano(f) => &f.id,
                ResolvedFeature::Site(f) => &f.id,
                ResolvedFeature::Place(f) => &f.id,
                _ => return,
            };
            list.push(LabelCandidate { id: unsafe_free_id(id), x: point.x, y: point.y, priority, size });
        }
    };
    for land in &geography.lands {
        add(ResolvedFeature::Land(land), 0, land.area.area_fraction);
    }
    for sea in &geography.seas {
        add(ResolvedFeature::Sea(sea), 1, sea.area.area_fraction);
    }
    for range in &geography.ranges {
        add(ResolvedFeature::Range(range), 2, range.path.length);
    }
    for lake in &geography.lakes {
        add(ResolvedFeature::Lake(lake), 3, lake.area.area_fraction);
    }
    for river in &geography.rivers {
        add(ResolvedFeature::River(river), 4, river.anchor_length);
    }
    for volcano in &geography.volcanoes {
        add(ResolvedFeature::Volcano(volcano), 5, volcano.radius);
    }
    for site in &geography.sites {
        add(ResolvedFeature::Site(site), 6, site.importance);
    }
    for place in &geography.places {
        add(ResolvedFeature::Place(place), 7, 0.0);
    }
    list.sort_by(|a, b| {
        a.priority.cmp(&b.priority).then_with(|| {
            // `b.size - a.size || ...`: a difference of zero (or `NaN`) falls through to the id.
            let difference = b.size - a.size;
            if difference != 0.0 && !difference.is_nan() {
                if difference < 0.0 { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater }
            } else {
                compare_code_units(a.id, b.id)
            }
        })
    });
    list
}
