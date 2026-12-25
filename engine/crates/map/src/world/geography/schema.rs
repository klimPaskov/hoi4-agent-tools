//! Ported from `src/hoi4_agent_tools/schemas/geography.ts` (the zod schema `geographyModelSchema`
//! of the geography model input, its constants and `geographyPathSchema`).
//!
//! Geography model, version 1: a typed feature list that describes a world before any pixel
//! exists. Coordinates are normalised to the whole world frame, origin top-left, x east, y south,
//! exactly like `reference.labels`. Lengths (radii, widths) are fractions of the map width, so a
//! circle stays a circle at every aspect ratio. Heights are 0 to 1 of the relief scale. Every array
//! is optional.
//!
//! The input is validated by a small interpreter of the schema tree below that follows zod v4
//! (4.6.x) rule for rule: the order of the checks, which issues stop the checks that follow, the
//! "nothing but one aborted-free union branch" rule of `z.union` and the English messages of its
//! locale, so `path` and `message` of every issue equal what `geographyModelSchema.safeParse`
//! reports. A valid value is then read into the typed structs of this file.
//!
//! Known difference: the unknown keys of one object are listed in the order of the JSON text when
//! the model is read with [`geography_model_from_text`] (as `for (const key in input)` does), and
//! in sorted order when it is read from a `serde_json::Value`, which keeps no insertion order.

use std::sync::OnceLock;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::parse::text::js_number;
use crate::relief::geography::{GeoPoint, LakeGameplay, LandKind, PlateauEdge, RangeBarrier, RangeProfile, SeaKind, StraitRule};

/// The only geography model version.
pub const GEOGRAPHY_VERSION: u64 = 1;
/// A model file or inline model larger than this is refused before parsing.
pub const GEOGRAPHY_SOURCE_MAX_BYTES: usize = 4_194_304;
pub const GEOGRAPHY_MAX_FEATURES: usize = 4_000;
pub const GEOGRAPHY_MAX_POINTS: usize = 200_000;
pub const GEOGRAPHY_MAX_RING_VERTICES: usize = 2_000;
pub const GEOGRAPHY_MAX_PATH_VERTICES: usize = 2_000;

// =============================================================================================
// The input model (`z.infer<typeof geographyModelSchema>`)

/// A point is `{x, y}` or the compact pair `[x, y]` (`GeographyPointInput`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GeographyPointInput {
    // First: a derived struct also reads from an array, so `Object` would swallow `[x, y]`.
    Pair([f64; 2]),
    Object(PointObjectInput),
}

/// The `{x, y}` form of a point.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointObjectInput {
    pub x: f64,
    pub y: f64,
}

impl GeographyPointInput {
    /// `toPoint`: the point as `{x, y}`.
    pub fn to_point(&self) -> GeoPoint {
        match self {
            Self::Object(point) => GeoPoint { x: point.x, y: point.y },
            Self::Pair([x, y]) => GeoPoint { x: *x, y: *y },
        }
    }
}

/// A path vertex may override the range half-width and crest height at that vertex
/// (`GeographyPathPointInput`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GeographyPathPointInput {
    // First, for the same reason as in `GeographyPointInput`.
    Pair([f64; 2]),
    Object(PathPointObjectInput),
}

/// The `{x, y, halfWidth?, peak?}` form of a path vertex.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathPointObjectInput {
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<f64>,
}

impl From<&GeographyPointInput> for GeographyPathPointInput {
    fn from(point: &GeographyPointInput) -> Self {
        match point {
            GeographyPointInput::Object(p) => Self::Object(PathPointObjectInput { x: p.x, y: p.y, half_width: None, peak: None }),
            GeographyPointInput::Pair(pair) => Self::Pair(*pair),
        }
    }
}

/// A ring of points: a polygon or a hole.
pub type GeographyRingInput = Vec<GeographyPointInput>;

/// `featureBase`: the fields every feature has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureBaseInput {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Free labels (for example `established` or `proposed`); sorted and de-duplicated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeaInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub polygons: Vec<GeographyRingInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<Vec<GeographyRingInput>>,
    /// A `GeographyDepthClass`: `shelf`, `open` or `abyss`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ice: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SeaKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LandInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub polygons: Vec<GeographyRingInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<Vec<GeographyRingInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<LandKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// A `GeographyBiomeKind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub biome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fertility: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation_base: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coast_detail: Option<f64>,
}

/// Target share of each terrain inside a region, 0 to 1 (they need not sum to exactly 1).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TerrainSharesInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plains: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forest: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hills: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mountain: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desert: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marsh: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jungle: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urban: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snow: Option<f64>,
}

impl TerrainSharesInput {
    /// The declared shares as `Object.entries` lists them for a zod-parsed model: in the order of
    /// the schema shape, absent shares left out.
    pub fn entries(&self) -> Vec<(&'static str, f64)> {
        [
            ("plains", self.plains),
            ("forest", self.forest),
            ("hills", self.hills),
            ("mountain", self.mountain),
            ("desert", self.desert),
            ("marsh", self.marsh),
            ("jungle", self.jungle),
            ("urban", self.urban),
            ("snow", self.snow),
        ]
        .into_iter()
        .filter_map(|(key, share)| share.map(|share| (key, share)))
        .collect()
    }
}

/// `density` of a region: typical states and province size.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionDensityInput {
    /// `[smallest, usual, largest]` provinces per state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provinces_per_state: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub province_area_px: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<Vec<GeographyRingInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<Vec<GeographyRingInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terrain: Option<TerrainSharesInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<RegionDensityInput>,
    /// Land inside the region's polygons that no army may enter (ZR-28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impassable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub path: Vec<GeographyPathPointInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<RangeProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asymmetry: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snowline: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spurs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barrier: Option<RangeBarrier>,
}

/// A gap in a range: `range` and `at`, or a `position` point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<GeographyPointInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fort: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolcanoInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub at: GeographyPointInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crater: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlateauInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub polygons: Vec<GeographyRingInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<Vec<GeographyRingInput>>,
    /// Absolute relief inside the plateau; a value below the surroundings makes a basin or chasm.
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<PlateauEdge>,
}

/// A river source: a point or a lake (`{lake}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RiverSourceInput {
    Point(GeographyPointInput),
    Lake { lake: String },
}

/// A river mouth: a point, a sea (`{sea}`), a lake (`{lake}`) or a river (`{river}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RiverMouthInput {
    Point(GeographyPointInput),
    Sea { sea: String },
    Lake { lake: String },
    River { river: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RiverInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub source: RiverSourceInput,
    pub mouth: RiverMouthInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Vec<GeographyPointInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LakeInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygons: Option<Vec<GeographyRingInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<Vec<GeographyRingInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub center: Option<GeographyPointInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gameplay: Option<LakeGameplay>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BiomeInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub polygons: Vec<GeographyRingInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holes: Option<Vec<GeographyRingInput>>,
    /// A `GeographyBiomeKind`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fertility: Option<f64>,
    /// Overlap priority: higher wins, and two different kinds may only overlap at different values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<f64>,
}

/// An end of a strait: a point on land or a land (`{land}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StraitEndInput {
    Point(GeographyPointInput),
    Land { land: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StraitInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub between: Option<[StraitEndInput; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<GeographyPointInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<StraitRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    /// A `GeographySiteKind`.
    pub kind: String,
    pub at: GeographyPointInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The site stands in water (a landing, a shrine on a reef) and need not be on land.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_water: Option<bool>,
    /// A lake the site belongs to, for a port on a lake shore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lake: Option<String>,
    /// A `GeographyResource` a `mine` site yields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoadInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    pub path: Vec<GeographyPointInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<f64>,
}

/// A named point of any surface (cape, bay, gulf, reef, landmark).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceInput {
    #[serde(flatten)]
    pub base: FeatureBaseInput,
    /// A `GeographyPlaceKind`.
    pub kind: String,
    pub at: GeographyPointInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClimateTemperatureInput {
    pub warm: f64,
    pub cold: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClimateInput {
    /// Compass bearing the prevailing wind blows from: 0 north, 90 east, 180 south, 270 west.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wind_from: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<ClimateTemperatureInput>,
    /// y of the warmest latitude band, 0 north to 1 south.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_band_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rain_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seasonality: Option<f64>,
}

/// The geography model, version 1 (`GeographyModelInput`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeographyModelInput {
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seas: Option<Vec<SeaInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lands: Option<Vec<LandInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regions: Option<Vec<RegionInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranges: Option<Vec<RangeInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passes: Option<Vec<PassInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volcanoes: Option<Vec<VolcanoInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plateaus: Option<Vec<PlateauInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rivers: Option<Vec<RiverInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lakes: Option<Vec<LakeInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub biomes: Option<Vec<BiomeInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub straits: Option<Vec<StraitInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sites: Option<Vec<SiteInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roads: Option<Vec<RoadInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub places: Option<Vec<PlaceInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub climate: Option<ClimateInput>,
}

impl GeographyModelInput {
    /// A model of version 1 with no feature.
    pub fn empty() -> Self {
        Self {
            version: GEOGRAPHY_VERSION,
            name: None,
            description: None,
            seas: None,
            lands: None,
            regions: None,
            ranges: None,
            passes: None,
            volcanoes: None,
            plateaus: None,
            rivers: None,
            lakes: None,
            biomes: None,
            straits: None,
            sites: None,
            roads: None,
            places: None,
            climate: None,
        }
    }
}

// =============================================================================================
// Issues

/// One zod issue: the path to the failing value and the message of zod's English locale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaIssue {
    /// Object keys and array indices, each as text (`issue.path.map(String)`).
    pub path: Vec<String>,
    pub message: String,
}

impl SchemaIssue {
    /// `path.join('.')`, as `schemaFailure` of `preparation.ts` writes it.
    pub fn path_text(&self) -> String {
        self.path.join(".")
    }
}

/// Every issue of a model that does not match the schema (`result.error.issues`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeographySchemaError {
    pub issues: Vec<SchemaIssue>,
}

impl std::fmt::Display for GeographySchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let first = self.issues.first();
        write!(f, "{} geography schema issue(s)", self.issues.len())?;
        if let Some(issue) = first {
            write!(f, ", the first at {}: {}", issue.path_text(), issue.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for GeographySchemaError {}

/// Why a model text could not be read.
#[derive(Debug)]
pub enum GeographyReadError {
    /// The text is not JSON (`MAP_GEOGRAPHY_JSON_INVALID`).
    Json(serde_json::Error),
    /// The JSON does not match the schema (`MAP_GEOGRAPHY_SCHEMA_INVALID`).
    Schema(GeographySchemaError),
}

// =============================================================================================
// JSON values with the order of the text

/// A JSON value whose objects keep the order of the text, as `JSON.parse` objects do.
#[derive(Debug, Clone, PartialEq)]
pub enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl JVal {
    fn from_value(value: &Value) -> JVal {
        match value {
            Value::Null => JVal::Null,
            Value::Bool(flag) => JVal::Bool(*flag),
            Value::Number(number) => JVal::Num(number.as_f64().unwrap_or(f64::NAN)),
            Value::String(text) => JVal::Str(text.clone()),
            Value::Array(items) => JVal::Arr(items.iter().map(JVal::from_value).collect()),
            Value::Object(members) => JVal::Obj(members.iter().map(|(key, member)| (key.clone(), JVal::from_value(member))).collect()),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            JVal::Null => Value::Null,
            JVal::Bool(flag) => Value::Bool(*flag),
            JVal::Num(number) => {
                if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
                    Value::from(*number as i64)
                } else {
                    Value::from(*number)
                }
            }
            JVal::Str(text) => Value::String(text.clone()),
            JVal::Arr(items) => Value::Array(items.iter().map(JVal::to_value).collect()),
            JVal::Obj(members) => Value::Object(members.iter().map(|(key, member)| (key.clone(), member.to_value())).collect()),
        }
    }

    fn member(&self, key: &str) -> Option<&JVal> {
        match self {
            JVal::Obj(members) => members.iter().find(|(name, _)| name == key).map(|(_, member)| member),
            _ => None,
        }
    }
}

struct JValVisitor;

impl<'de> Visitor<'de> for JValVisitor {
    type Value = JVal;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<JVal, E> {
        Ok(JVal::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<JVal, E> {
        Ok(JVal::Num(value as f64))
    }

    fn visit_u64<E>(self, value: u64) -> Result<JVal, E> {
        Ok(JVal::Num(value as f64))
    }

    fn visit_f64<E>(self, value: f64) -> Result<JVal, E> {
        Ok(JVal::Num(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<JVal, E> {
        Ok(JVal::Str(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<JVal, E> {
        Ok(JVal::Str(value))
    }

    fn visit_unit<E>(self) -> Result<JVal, E> {
        Ok(JVal::Null)
    }

    fn visit_none<E>(self) -> Result<JVal, E> {
        Ok(JVal::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<JVal, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<JVal>()? {
            items.push(item);
        }
        Ok(JVal::Arr(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<JVal, A::Error> {
        let mut members: Vec<(String, JVal)> = Vec::new();
        while let Some((key, value)) = map.next_entry::<String, JVal>()? {
            // A repeated key keeps its first position and takes the last value, as `JSON.parse` does.
            match members.iter_mut().find(|(name, _)| *name == key) {
                Some(slot) => slot.1 = value,
                None => members.push((key, value)),
            }
        }
        Ok(JVal::Obj(members))
    }
}

impl<'de> Deserialize<'de> for JVal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<JVal, D::Error> {
        deserializer.deserialize_any(JValVisitor)
    }
}

// =============================================================================================
// The schema tree and its interpreter

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cont {
    /// No `continue` flag: the issue aborts the checks that follow.
    Unset,
    /// `continue: true`: the checks that follow still run.
    Yes,
    /// `continue: false`: an explicit abort, which even checks with a `when` respect.
    No,
}

#[derive(Debug, Clone)]
struct Issue {
    path: Vec<String>,
    message: String,
    cont: Cont,
}

fn aborted(issues: &[Issue]) -> bool {
    issues.iter().any(|issue| issue.cont != Cont::Yes)
}

fn explicitly_aborted(issues: &[Issue]) -> bool {
    issues.iter().any(|issue| issue.cont == Cont::No)
}

fn prefixed(key: &str, issues: Vec<Issue>, into: &mut Vec<Issue>) {
    for mut issue in issues {
        issue.path.insert(0, key.to_string());
        into.push(issue);
    }
}

#[derive(Clone, Copy)]
enum NumCheck {
    Int,
    Gte(f64),
    Lte(f64),
    Gt(f64),
    Lt(f64),
}

#[derive(Clone, Copy)]
enum Pattern {
    /// `namePattern`, with the message `Names must not contain control characters`.
    Name,
    /// `geographyFeatureIdSchema`'s pattern, with its long message.
    FeatureId,
    /// `/^[A-Z][A-Z0-9]{2}$/u` with zod's default message.
    Country,
}

impl Pattern {
    fn matches(self, text: &str) -> bool {
        match self {
            Pattern::Name => !text.is_empty() && text.chars().all(|c| c > '\u{1f}' && c != '\u{7f}'),
            Pattern::FeatureId => {
                let mut chars = text.chars();
                match chars.next() {
                    Some(first) if first.is_ascii_alphabetic() => {}
                    _ => return false,
                }
                let rest: Vec<char> = chars.collect();
                rest.len() <= 63 && rest.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            }
            Pattern::Country => {
                let bytes = text.as_bytes();
                bytes.len() == 3 && bytes[0].is_ascii_uppercase() && bytes[1..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            }
        }
    }

    fn message(self) -> &'static str {
        match self {
            Pattern::Name => "Names must not contain control characters",
            Pattern::FeatureId => "Feature ids start with a letter and use letters, digits, underscore, dot or hyphen (at most 64 characters)",
            Pattern::Country => "Invalid string: must match pattern /^[A-Z][A-Z0-9]{2}$/u",
        }
    }
}

struct Field {
    key: &'static str,
    node: Node,
    optional: bool,
}

enum Node {
    Str {
        min: Option<usize>,
        max: Option<usize>,
        pattern: Option<Pattern>,
    },
    Num(Vec<NumCheck>),
    Bool,
    /// `z.literal(1)`.
    LiteralOne,
    Enum(&'static [&'static str]),
    Array {
        element: Box<Node>,
        min: Option<usize>,
        max: Option<usize>,
    },
    Tuple(Vec<Node>),
    /// A `.strict()` object.
    Object(Vec<Field>),
    Union(Vec<Node>),
}

fn type_name(value: Option<&JVal>) -> &'static str {
    match value {
        None => "undefined",
        Some(JVal::Null) => "null",
        Some(JVal::Bool(_)) => "boolean",
        Some(JVal::Num(_)) => "number",
        Some(JVal::Str(_)) => "string",
        Some(JVal::Arr(_)) => "array",
        Some(JVal::Obj(_)) => "object",
    }
}

fn invalid_type(expected: &str, value: Option<&JVal>, cont: Cont) -> Issue {
    Issue { path: Vec::new(), message: format!("Invalid input: expected {expected}, received {}", type_name(value)), cont }
}

/// What a length check (`when: input.length !== undefined`) measures: strings count code points.
fn length_of(value: Option<&JVal>) -> Option<(f64, &'static str)> {
    match value? {
        JVal::Str(text) => Some((text.chars().count() as f64, "string")),
        JVal::Arr(items) => Some((items.len() as f64, "array")),
        JVal::Obj(_) => match value?.member("length") {
            Some(JVal::Num(length)) => Some((*length, "unknown")),
            _ => None,
        },
        _ => None,
    }
}

fn size_message(bound: &str, origin: &str, limit: usize, inclusive_word: &str) -> String {
    let unit = match origin {
        "string" => Some("characters"),
        "array" => Some("items"),
        _ => None,
    };
    match unit {
        Some(unit) => format!("{bound}: expected {origin} to have {inclusive_word}{limit} {unit}"),
        None => format!("{bound}: expected {origin} to be {inclusive_word}{limit}"),
    }
}

/// The `min`/`max` length checks of strings and arrays; they have a `when` and so run after any
/// failure that is not an explicit abort.
fn length_checks(value: Option<&JVal>, min: Option<usize>, max: Option<usize>, issues: &mut Vec<Issue>) {
    if let Some(min) = min
        && !explicitly_aborted(issues)
        && let Some((length, origin)) = length_of(value)
        && length < min as f64
    {
        issues.push(Issue { path: Vec::new(), message: size_message("Too small", origin, min, ">="), cont: Cont::Yes });
    }
    if let Some(max) = max
        && !explicitly_aborted(issues)
        && let Some((length, origin)) = length_of(value)
        && length > max as f64
    {
        issues.push(Issue { path: Vec::new(), message: size_message("Too big", origin, max, "<="), cont: Cont::Yes });
    }
}

fn number_issue(bound: &str, limit: f64, inclusive: bool, origin: &str) -> Issue {
    let word = if bound == "Too small" {
        if inclusive { ">=" } else { ">" }
    } else if inclusive {
        "<="
    } else {
        "<"
    };
    Issue { path: Vec::new(), message: format!("{bound}: expected {origin} to be {word}{}", js_number(limit)), cont: Cont::Yes }
}

fn run_node(node: &Node, value: Option<&JVal>) -> Vec<Issue> {
    match node {
        Node::Str { min, max, pattern } => {
            let mut issues = Vec::new();
            let text = match value {
                Some(JVal::Str(text)) => Some(text),
                _ => {
                    issues.push(invalid_type("string", value, Cont::Unset));
                    None
                }
            };
            let aborted_before = aborted(&issues);
            length_checks(value, *min, *max, &mut issues);
            if let (Some(pattern), Some(text)) = (pattern, text)
                && !aborted_before
                && !pattern.matches(text)
            {
                issues.push(Issue { path: Vec::new(), message: pattern.message().to_string(), cont: Cont::Yes });
            }
            issues
        }
        Node::Num(checks) => {
            let mut issues = Vec::new();
            let number = match value {
                Some(JVal::Num(number)) if number.is_finite() => *number,
                _ => {
                    issues.push(invalid_type("number", value, Cont::Unset));
                    return issues;
                }
            };
            let mut stopped = false;
            for check in checks {
                if stopped {
                    break;
                }
                match *check {
                    NumCheck::Int => {
                        if number.fract() != 0.0 {
                            issues.push(Issue { path: Vec::new(), message: "Invalid input: expected int, received number".to_string(), cont: Cont::No });
                            stopped = true;
                        } else if number.abs() > 9_007_199_254_740_991.0 {
                            let (bound, limit) = if number > 0.0 { ("Too big", 9_007_199_254_740_991.0) } else { ("Too small", -9_007_199_254_740_991.0) };
                            issues.push(number_issue(bound, limit, true, "int"));
                        }
                    }
                    NumCheck::Gte(limit) => {
                        if number < limit {
                            issues.push(number_issue("Too small", limit, true, "number"));
                        }
                    }
                    NumCheck::Gt(limit) => {
                        if number <= limit {
                            issues.push(number_issue("Too small", limit, false, "number"));
                        }
                    }
                    NumCheck::Lte(limit) => {
                        if number > limit {
                            issues.push(number_issue("Too big", limit, true, "number"));
                        }
                    }
                    NumCheck::Lt(limit) => {
                        if number >= limit {
                            issues.push(number_issue("Too big", limit, false, "number"));
                        }
                    }
                }
            }
            issues
        }
        Node::Bool => match value {
            Some(JVal::Bool(_)) => Vec::new(),
            _ => vec![invalid_type("boolean", value, Cont::Unset)],
        },
        Node::LiteralOne => match value {
            Some(JVal::Num(number)) if *number == 1.0 => Vec::new(),
            _ => vec![Issue { path: Vec::new(), message: "Invalid input: expected 1".to_string(), cont: Cont::Unset }],
        },
        Node::Enum(options) => match value {
            Some(JVal::Str(text)) if options.contains(&text.as_str()) => Vec::new(),
            _ => {
                let listed: Vec<String> = options.iter().map(|option| format!("\"{option}\"")).collect();
                vec![Issue { path: Vec::new(), message: format!("Invalid option: expected one of {}", listed.join("|")), cont: Cont::Unset }]
            }
        },
        Node::Array { element, min, max } => {
            let mut issues = Vec::new();
            match value {
                Some(JVal::Arr(items)) => {
                    for (index, item) in items.iter().enumerate() {
                        prefixed(&index.to_string(), run_node(element, Some(item)), &mut issues);
                    }
                }
                _ => issues.push(invalid_type("array", value, Cont::Unset)),
            }
            length_checks(value, *min, *max, &mut issues);
            issues
        }
        Node::Tuple(items) => {
            let mut issues = Vec::new();
            let Some(JVal::Arr(given)) = value else {
                return vec![invalid_type("tuple", value, Cont::Unset)];
            };
            if given.len() < items.len() {
                issues.push(Issue { path: Vec::new(), message: size_message("Too small", "array", items.len(), ">="), cont: Cont::Unset });
                return issues;
            }
            if given.len() > items.len() {
                issues.push(Issue { path: Vec::new(), message: size_message("Too big", "array", items.len(), "<="), cont: Cont::Unset });
            }
            for (index, item) in items.iter().enumerate() {
                prefixed(&index.to_string(), run_node(item, given.get(index)), &mut issues);
            }
            issues
        }
        Node::Object(fields) => {
            let Some(JVal::Obj(members)) = value else {
                return vec![invalid_type("object", value, Cont::Unset)];
            };
            let mut issues = Vec::new();
            for field in fields {
                let member = members.iter().find(|(name, _)| name == field.key).map(|(_, member)| member);
                if member.is_none() && field.optional {
                    continue;
                }
                prefixed(field.key, run_node(&field.node, member), &mut issues);
            }
            let mut unknown: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).filter(|name| !fields.iter().any(|field| field.key == *name)).collect();
            // `for (const key in input)` lists array-index keys first, in ascending order.
            unknown.sort_by_key(|name| array_index(name).map_or((1u8, 0u64), |index| (0, index)));
            if !unknown.is_empty() {
                let listed: Vec<String> = unknown.iter().map(|name| format!("\"{name}\"")).collect();
                let plural = if unknown.len() > 1 { "s" } else { "" };
                issues.push(Issue { path: Vec::new(), message: format!("Unrecognized key{plural}: {}", listed.join(", ")), cont: Cont::Yes });
            }
            issues
        }
        Node::Union(options) => {
            let mut results: Vec<Vec<Issue>> = Vec::new();
            for option in options {
                let result = run_node(option, value);
                if result.is_empty() {
                    return Vec::new();
                }
                results.push(result);
            }
            let mut open: Vec<Vec<Issue>> = results.into_iter().filter(|result| !aborted(result)).collect();
            if open.len() == 1 {
                return open.remove(0);
            }
            vec![Issue { path: Vec::new(), message: "Invalid input".to_string(), cont: Cont::Unset }]
        }
    }
}

/// The value of a JavaScript array-index key (`"0"` to `"4294967294"`), if `key` is one.
fn array_index(key: &str) -> Option<u64> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u64>().ok().filter(|&value| value < u64::from(u32::MAX))
}

// ---------------------------------------------------------------------------------------------
// Schema builders (the constants of geography.ts)

fn field(key: &'static str, node: Node) -> Field {
    Field { key, node, optional: false }
}

fn optional(key: &'static str, node: Node) -> Field {
    Field { key, node, optional: true }
}

fn string(min: Option<usize>, max: Option<usize>, pattern: Option<Pattern>) -> Node {
    Node::Str { min, max, pattern }
}

fn name_node() -> Node {
    string(Some(1), Some(64), Some(Pattern::Name))
}

fn feature_id() -> Node {
    string(None, None, Some(Pattern::FeatureId))
}

fn unit() -> Node {
    Node::Num(vec![NumCheck::Gte(0.0), NumCheck::Lte(1.0)])
}

fn positive_fraction(max: f64) -> Node {
    Node::Num(vec![NumCheck::Gt(0.0), NumCheck::Lte(max)])
}

fn integer(min: f64, max: f64) -> Node {
    Node::Num(vec![NumCheck::Int, NumCheck::Gte(min), NumCheck::Lte(max)])
}

fn array_of(element: Node, min: Option<usize>, max: Option<usize>) -> Node {
    Node::Array { element: Box::new(element), min, max }
}

fn point_object() -> Node {
    Node::Object(vec![field("x", unit()), field("y", unit())])
}

fn point_node() -> Node {
    Node::Union(vec![point_object(), Node::Tuple(vec![unit(), unit()])])
}

fn path_point_node() -> Node {
    let object = Node::Object(vec![field("x", unit()), field("y", unit()), optional("halfWidth", positive_fraction(0.25)), optional("peak", unit())]);
    Node::Union(vec![object, Node::Tuple(vec![unit(), unit()])])
}

fn ring_node() -> Node {
    array_of(point_node(), Some(3), Some(GEOGRAPHY_MAX_RING_VERTICES))
}

/// `featureBase`: `id`, `name`, `tags`, `note`.
fn feature_base() -> Vec<Field> {
    vec![
        field("id", feature_id()),
        optional("name", name_node()),
        optional("tags", array_of(string(Some(1), Some(48), None), None, Some(16))),
        optional("note", string(None, Some(2_000), None)),
    ]
}

/// `areaFields`: `polygons` (required) and `holes`.
fn area_fields() -> Vec<Field> {
    vec![field("polygons", array_of(ring_node(), Some(1), Some(64))), optional("holes", array_of(ring_node(), None, Some(64)))]
}

fn optional_area_fields() -> Vec<Field> {
    vec![optional("polygons", array_of(ring_node(), Some(1), Some(64))), optional("holes", array_of(ring_node(), None, Some(64)))]
}

fn feature(parts: Vec<Vec<Field>>) -> Node {
    Node::Object(parts.into_iter().flatten().collect())
}

const DEPTH_CLASSES: &[&str] = &["shelf", "open", "abyss"];
const BIOME_KINDS: &[&str] = &["forest", "desert", "marsh", "ice", "plains", "farmland", "jungle", "steppe", "tundra", "hills"];
const SITE_KINDS: &[&str] = &["capital", "city", "fortress", "port", "ruin", "temple", "mine", "landmark"];
const RESOURCES: &[&str] = &["steel", "aluminium", "tungsten", "chromium", "oil", "rubber"];
const PLACE_KINDS: &[&str] = &["cape", "bay", "gulf", "peninsula", "reef", "landmark", "other"];

fn one_ref(key: &'static str) -> Node {
    Node::Object(vec![field(key, feature_id())])
}

fn model_node() -> Node {
    let sea = feature(vec![
        feature_base(),
        area_fields(),
        vec![
            optional("depthClass", Node::Enum(DEPTH_CLASSES)),
            optional("ice", unit()),
            optional("kind", Node::Enum(&["ocean", "sea", "gulf", "bay", "fjord"])),
        ],
    ]);
    let land = feature(vec![
        feature_base(),
        area_fields(),
        vec![
            optional("kind", Node::Enum(&["continent", "island", "archipelago", "peninsula"])),
            optional("region", feature_id()),
            optional("biome", Node::Enum(BIOME_KINDS)),
            optional("fertility", unit()),
            optional("elevationBase", unit()),
            optional("coastDetail", unit()),
        ],
    ]);
    let terrain = Node::Object(
        ["plains", "forest", "hills", "mountain", "desert", "marsh", "jungle", "urban", "snow"].into_iter().map(|key| optional(key, unit())).collect(),
    );
    let per_state = integer(1.0, 64.0);
    let density = Node::Object(vec![
        optional("provincesPerState", Node::Tuple(vec![integer(1.0, 64.0), integer(1.0, 64.0), per_state])),
        optional("provinceAreaPx", integer(20.0, 50_000.0)),
    ]);
    let region = feature(vec![
        feature_base(),
        optional_area_fields(),
        vec![optional("terrain", terrain), optional("density", density), optional("impassable", Node::Bool)],
    ]);
    let range = feature(vec![
        feature_base(),
        vec![
            field("path", array_of(path_point_node(), Some(2), Some(GEOGRAPHY_MAX_PATH_VERTICES))),
            optional("closed", Node::Bool),
            optional("halfWidth", positive_fraction(0.25)),
            optional("peak", unit()),
            optional("profile", Node::Enum(&["ridge", "massif", "escarpment", "wall"])),
            optional("asymmetry", Node::Num(vec![NumCheck::Gte(-1.0), NumCheck::Lte(1.0)])),
            optional("snowline", unit()),
            optional("spurs", unit()),
            optional("barrier", Node::Enum(&["none", "impassable", "fort-line"])),
        ],
    ]);
    let pass = feature(vec![
        feature_base(),
        vec![
            optional("range", feature_id()),
            optional("at", unit()),
            optional("position", point_node()),
            optional("width", positive_fraction(0.1)),
            optional("depth", unit()),
            optional("fort", integer(0.0, 5.0)),
        ],
    ]);
    let volcano = feature(vec![
        feature_base(),
        vec![
            field("at", point_node()),
            optional("radius", positive_fraction(0.25)),
            optional("peak", unit()),
            optional("crater", positive_fraction(0.25)),
            optional("active", Node::Bool),
        ],
    ]);
    let plateau = feature(vec![feature_base(), area_fields(), vec![field("height", unit()), optional("edge", Node::Enum(&["cliff", "ramp"]))]]);
    let river_source = Node::Union(vec![point_node(), one_ref("lake")]);
    let river_mouth = Node::Union(vec![point_node(), one_ref("sea"), one_ref("lake"), one_ref("river")]);
    let river = feature(vec![
        feature_base(),
        vec![
            field("source", river_source),
            field("mouth", river_mouth),
            optional("via", array_of(point_node(), None, Some(512))),
            optional("size", integer(1.0, 5.0)),
            optional("delta", Node::Bool),
        ],
    ]);
    let lake = feature(vec![
        feature_base(),
        optional_area_fields(),
        vec![
            optional("center", point_node()),
            optional("radius", positive_fraction(0.25)),
            optional("depthClass", Node::Enum(DEPTH_CLASSES)),
            optional("outflow", feature_id()),
            optional("gameplay", Node::Enum(&["lake", "inland-sea"])),
        ],
    ]);
    let biome = feature(vec![
        feature_base(),
        area_fields(),
        vec![field("kind", Node::Enum(BIOME_KINDS)), optional("density", unit()), optional("fertility", unit()), optional("z", integer(-1_000.0, 1_000.0))],
    ]);
    let strait_end = Node::Union(vec![point_node(), one_ref("land")]);
    let strait = feature(vec![
        feature_base(),
        vec![
            optional("between", Node::Tuple(vec![strait_end, Node::Union(vec![point_node(), one_ref("land")])])),
            optional("path", array_of(point_node(), Some(2), Some(64))),
            optional("rule", Node::Enum(&["open", "army-closed", "navy-closed"])),
            optional("width", positive_fraction(0.1)),
        ],
    ]);
    let site = feature(vec![
        feature_base(),
        vec![
            field("kind", Node::Enum(SITE_KINDS)),
            field("at", point_node()),
            optional("importance", integer(1.0, 5.0)),
            optional("country", string(None, None, Some(Pattern::Country))),
            optional("onWater", Node::Bool),
            optional("lake", feature_id()),
            optional("resource", Node::Enum(RESOURCES)),
        ],
    ]);
    let road = feature(vec![
        feature_base(),
        vec![field("path", array_of(point_node(), Some(2), Some(GEOGRAPHY_MAX_PATH_VERTICES))), optional("importance", integer(1.0, 3.0))],
    ]);
    let place = feature(vec![feature_base(), vec![field("kind", Node::Enum(PLACE_KINDS)), field("at", point_node())]]);
    let temperature = Node::Object(vec![
        field("warm", Node::Num(vec![NumCheck::Gte(-60.0), NumCheck::Lte(60.0)])),
        field("cold", Node::Num(vec![NumCheck::Gte(-90.0), NumCheck::Lte(40.0)])),
    ]);
    let climate = Node::Object(vec![
        optional("windFrom", Node::Num(vec![NumCheck::Gte(0.0), NumCheck::Lt(360.0)])),
        optional("temperature", temperature),
        optional("warmBandY", unit()),
        optional("rainScale", Node::Num(vec![NumCheck::Gte(0.1), NumCheck::Lte(4.0)])),
        optional("seasonality", unit()),
    ]);
    let list = |node: Node| array_of(node, None, Some(GEOGRAPHY_MAX_FEATURES));
    Node::Object(vec![
        field("version", Node::LiteralOne),
        optional("name", name_node()),
        optional("description", string(None, Some(2_000), None)),
        optional("seas", list(sea)),
        optional("lands", list(land)),
        optional("regions", list(region)),
        optional("ranges", list(range)),
        optional("passes", list(pass)),
        optional("volcanoes", list(volcano)),
        optional("plateaus", list(plateau)),
        optional("rivers", list(river)),
        optional("lakes", list(lake)),
        optional("biomes", list(biome)),
        optional("straits", list(strait)),
        optional("sites", list(site)),
        optional("roads", list(road)),
        optional("places", list(place)),
        optional("climate", climate),
    ])
}

fn model_schema() -> &'static Node {
    static SCHEMA: OnceLock<Node> = OnceLock::new();
    SCHEMA.get_or_init(model_node)
}

fn public(issues: Vec<Issue>) -> Vec<SchemaIssue> {
    issues.into_iter().map(|issue| SchemaIssue { path: issue.path, message: issue.message }).collect()
}

// =============================================================================================
// Public entry points

/// `geographyModelSchema.safeParse(value)`: every issue of `value`, in the order zod reports them
/// (empty when the model is valid).
pub fn geography_model_issues(value: &Value) -> Vec<SchemaIssue> {
    public(run_node(model_schema(), Some(&JVal::from_value(value))))
}

/// `geographyModelSchema.safeParse(value)` for a parsed JSON value: the typed model, or the issues
/// of the schema. Unknown keys are listed in sorted order (see the module note).
pub fn geography_model_from_value(value: &Value) -> Result<GeographyModelInput, GeographySchemaError> {
    read_model(&JVal::from_value(value))
}

/// The same for the text of a model file (without a byte order mark): the unknown keys of an
/// object are listed in the order of the text.
pub fn geography_model_from_text(text: &str) -> Result<GeographyModelInput, GeographyReadError> {
    let parsed: JVal = serde_json::from_str(text).map_err(GeographyReadError::Json)?;
    read_model(&parsed).map_err(GeographyReadError::Schema)
}

fn read_model(parsed: &JVal) -> Result<GeographyModelInput, GeographySchemaError> {
    let issues = public(run_node(model_schema(), Some(parsed)));
    if !issues.is_empty() {
        return Err(GeographySchemaError { issues });
    }
    serde_json::from_value(parsed.to_value()).map_err(|error| GeographySchemaError {
        issues: vec![SchemaIssue { path: Vec::new(), message: format!("The validated geography model could not be read: {error}") }],
    })
}

/// `geographyPathSchema.safeParse(value)`: a workspace-relative `.json` file holding a geography
/// model. Returns every issue (empty when valid).
pub fn geography_path_issues(value: &Value) -> Vec<SchemaIssue> {
    let Value::String(text) = value else {
        let received = type_name(Some(&JVal::from_value(value)));
        return vec![SchemaIssue { path: Vec::new(), message: format!("Invalid input: expected string, received {received}") }];
    };
    let mut issues: Vec<String> = Vec::new();
    let length = text.chars().count();
    if length < 1 {
        issues.push("Too small: expected string to have >=1 characters".to_string());
    }
    if length > 1024 {
        issues.push("Too big: expected string to have <=1024 characters".to_string());
    }
    if text.contains('\0') {
        issues.push("Path contains a NUL byte".to_string());
    }
    let mut chars = text.chars();
    let drive_or_root = match (chars.next(), chars.next()) {
        (Some('\\' | '/'), _) => true,
        (Some(first), Some(':')) => first.is_ascii_alphabetic(),
        _ => false,
    };
    if drive_or_root {
        issues.push("Path must be workspace-relative".to_string());
    }
    if text.replace('\\', "/").split('/').any(|segment| segment == "..") {
        issues.push("Parent path segments are forbidden".to_string());
    }
    let json_file = text.to_ascii_lowercase().ends_with(".json");
    if text.contains(':') || !json_file {
        issues.push("Geography must be a workspace-relative .json file".to_string());
    }
    issues.into_iter().map(|message| SchemaIssue { path: Vec::new(), message }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn square(offset: f64) -> Value {
        json!([[offset, offset], [offset + 0.2, offset], [offset + 0.2, offset + 0.2], [offset, offset + 0.2]])
    }

    fn ok(model: Value) -> bool {
        geography_model_issues(&model).is_empty()
    }

    fn first(model: Value) -> (String, String) {
        let issues = geography_model_issues(&model);
        let issue = issues.first().expect("an issue");
        (issue.path_text(), issue.message.clone())
    }

    #[test]
    fn accepts_minimal_models() {
        assert!(ok(json!({"version": 1})));
        assert!(ok(json!({"version": 1, "lands": [{"id": "a", "polygons": [square(0.1)]}]})));
    }

    #[test]
    fn accepts_roads_places_passes_straits_and_richer_features() {
        assert!(ok(json!({
            "version": 1,
            "roads": [{"id": "road", "path": [[0.1, 0.1], [0.2, 0.2]], "importance": 3}],
            "places": [{"id": "cape", "kind": "cape", "at": [0.1, 0.1]}],
            "passes": [{"id": "gap", "position": [0.3, 0.3], "fort": 5}],
            "straits": [{"id": "channel", "path": [[0.1, 0.1], [0.2, 0.2]], "rule": "navy-closed"}],
            "sites": [{"id": "quay", "kind": "landmark", "at": [0.2, 0.2], "onWater": true, "lake": "mirror"}],
            "volcanoes": [{"id": "cone", "at": [0.4, 0.4]}],
            "biomes": [{"id": "downs", "kind": "hills", "polygons": [square(0.1)]}],
            "regions": [{"id": "region", "polygons": [square(0.1)], "terrain": {"plains": 0.5, "snow": 0.1},
                "density": {"provincesPerState": [2, 3, 4], "provinceAreaPx": 500}}],
            "plateaus": [{"id": "chasm", "height": 0, "polygons": [square(0.1)]}],
        })));
    }

    #[test]
    fn rejects_the_invalid_models_of_the_ts_tests() {
        let long_note = "x".repeat(2_001);
        let via: Vec<Value> = (0..513).map(|_| json!([0.15, 0.15])).collect();
        let cases = [
            json!({"version": 1, "roads": [{"id": "r", "path": [[0.1, 0.1]]}]}),
            json!({"version": 1, "roads": [{"id": "r", "path": [[0.1, 0.1], [0.2, 0.2]], "importance": 4}]}),
            json!({"version": 1, "places": [{"id": "p", "kind": "mountain", "at": [0.1, 0.1]}]}),
            json!({"version": 1, "places": [{"id": "p", "kind": "cape"}]}),
            json!({"version": 1, "straits": [{"id": "s", "path": [[0.1, 0.1]]}]}),
            json!({"version": 1, "passes": [{"id": "p", "position": [0.1, 0.1], "fort": 6}]}),
            json!({"version": 1, "regions": [{"id": "r", "density": {"provincesPerState": [2, 3]}}]}),
            json!({"version": 1, "regions": [{"id": "r", "terrain": {"lava": 0.1}}]}),
            json!({"version": 1, "regions": [{"id": "r", "terrain": {"plains": 1.5}}]}),
            json!({"version": 1, "regions": [{"id": "r", "density": {"provinceAreaPx": 5}}]}),
            json!({"version": 1, "biomes": [{"id": "b", "kind": "glacier", "polygons": [square(0.1)]}]}),
            json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": [0.1, 0.1], "note": long_note}]}),
            json!({"version": 1, "rivers": [{"id": "r", "source": [0.1, 0.1], "mouth": [0.2, 0.2], "via": via}]}),
            json!({"lands": []}),
            json!({"version": 2}),
            json!({"version": 1, "mountains": []}),
            json!({"version": 1, "lands": [{"id": "a", "polygons": [square(0.1)], "moss": 1}]}),
            json!({"version": 1, "lands": [{"polygons": [square(0.1)]}]}),
            json!({"version": 1, "lands": [{"id": "1bad id", "polygons": [square(0.1)]}]}),
            json!({"version": 1, "lands": [{"id": format!("a{}", "b".repeat(64)), "polygons": [square(0.1)]}]}),
            json!({"version": 1, "lands": [{"id": "a", "polygons": [[[0, 0], [1.1, 0], [0, 1]]]}]}),
            json!({"version": 1, "lands": [{"id": "a", "polygons": [[[0, -0.1], [1, 0], [0, 1]]]}]}),
            json!({"version": 1, "lands": [{"id": "a", "polygons": [[[0, 0], [1, 0]]]}]}),
            json!({"version": 1, "lands": [{"id": "a", "polygons": []}]}),
            json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": {"x": 0.1, "y": 0.1, "z": 1}}]}),
            json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": [0.1, 0.1, 0.3]}]}),
            json!({"version": 1, "sites": [{"id": "s", "kind": "castle", "at": [0.1, 0.1]}]}),
            json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": [0.1, 0.1], "importance": 6}]}),
            json!({"version": 1, "rivers": [{"id": "r", "source": [0.1, 0.1], "mouth": [0.2, 0.2], "size": 0}]}),
            json!({"version": 1, "volcanoes": [{"id": "v", "at": [0.5, 0.5], "radius": 0}]}),
            json!({"version": 1, "ranges": [{"id": "r", "path": [[0.1, 0.1]]}]}),
            json!({"version": 1, "rivers": [{"id": "r", "source": {"sea": "s"}, "mouth": [0.2, 0.2]}]}),
            json!({"version": 1, "straits": [{"id": "s", "between": [[0.1, 0.1], [0.2, 0.2], [0.3, 0.3]]}]}),
            json!({"version": 1, "climate": {"windFrom": 360}}),
            json!({"version": 1, "climate": {"rainScale": 0}}),
            json!({"version": 1, "lands": [{"id": "a", "name": "bad\u{7}", "polygons": [square(0.1)]}]}),
            json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": [0.1, 0.1], "country": "abc"}]}),
        ];
        for (index, case) in cases.iter().enumerate() {
            assert!(!ok(case.clone()), "case {index} should be rejected: {case}");
        }
    }

    #[test]
    fn bounds_rings_paths_and_feature_arrays() {
        let ring = |count: usize| -> Value { Value::Array((0..count).map(|i| json!([i as f64 / count as f64, (i % 2) as f64 / 2.0])).collect()) };
        assert!(ok(json!({"version": 1, "lands": [{"id": "a", "polygons": [ring(GEOGRAPHY_MAX_RING_VERTICES)]}]})));
        assert!(!ok(json!({"version": 1, "lands": [{"id": "a", "polygons": [ring(GEOGRAPHY_MAX_RING_VERTICES + 1)]}]})));
        assert!(ok(json!({"version": 1, "ranges": [{"id": "r", "path": ring(GEOGRAPHY_MAX_PATH_VERTICES)}]})));
        assert!(!ok(json!({"version": 1, "ranges": [{"id": "r", "path": ring(GEOGRAPHY_MAX_PATH_VERTICES + 1)}]})));
        let many = |count: usize| -> Value { Value::Array((0..count).map(|i| json!({"id": format!("s{i}"), "kind": "city", "at": [0.5, 0.5]})).collect()) };
        assert!(!ok(json!({"version": 1, "sites": many(4_001)})));
        assert!(ok(json!({"version": 1, "sites": many(4_000)})));
        let polygons: Vec<Value> = (0..65).map(|_| square(0.1)).collect();
        assert!(!ok(json!({"version": 1, "lands": [{"id": "a", "polygons": polygons}]})));
    }

    #[test]
    fn reads_points_as_objects_and_pairs_and_path_vertices_with_overrides() {
        let model = geography_model_from_value(&json!({
            "version": 1,
            "lands": [{"id": "a", "polygons": [[{"x": 0.1, "y": 0.1}, [0.3, 0.1], {"x": 0.2, "y": 0.3}]]}],
            "ranges": [{"id": "r", "path": [{"x": 0.1, "y": 0.1, "halfWidth": 0.02, "peak": 0.5}, [0.2, 0.2]]}],
        }))
        .unwrap();
        let ring = &model.lands.as_ref().unwrap()[0].polygons[0];
        assert_eq!(ring[0].to_point(), GeoPoint { x: 0.1, y: 0.1 });
        assert_eq!(ring[1].to_point(), GeoPoint { x: 0.3, y: 0.1 });
        match &model.ranges.as_ref().unwrap()[0].path[0] {
            GeographyPathPointInput::Object(point) => assert_eq!((point.half_width, point.peak), (Some(0.02), Some(0.5))),
            other => panic!("expected an object vertex, got {other:?}"),
        }
    }

    #[test]
    fn reports_zod_paths_and_messages() {
        assert_eq!(first(json!({"version": 2})), ("version".into(), "Invalid input: expected 1".into()));
        assert_eq!(first(json!({"lands": []})), ("version".into(), "Invalid input: expected 1".into()));
        assert_eq!(first(json!({"version": 1, "mountains": []})), (String::new(), "Unrecognized key: \"mountains\"".into()));
        assert_eq!(first(json!([])), (String::new(), "Invalid input: expected object, received array".into()));
        assert_eq!(first(json!({"version": 1, "climate": {"windFrom": 360}})), ("climate.windFrom".into(), "Too big: expected number to be <360".into()));
        assert_eq!(first(json!({"version": 1, "climate": {"rainScale": 0}})), ("climate.rainScale".into(), "Too small: expected number to be >=0.1".into()));
        assert_eq!(
            first(json!({"version": 1, "lands": [{"id": "a", "polygons": []}]})),
            ("lands.0.polygons".into(), "Too small: expected array to have >=1 items".into())
        );
        // A one-branch failure of a union is reported as that branch fails.
        assert_eq!(
            first(json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": {"x": 0.1, "y": 0.1, "z": 1}}]})),
            ("sites.0.at".into(), "Unrecognized key: \"z\"".into())
        );
        assert_eq!(
            first(json!({"version": 1, "lands": [{"id": "a", "polygons": [[[0, 0], [1.1, 0], [0, 1]]]}]})),
            ("lands.0.polygons.0.1.0".into(), "Too big: expected number to be <=1".into())
        );
        // Two branches fail: the union has no better answer than "Invalid input".
        assert_eq!(
            first(json!({"version": 1, "rivers": [{"id": "r", "source": {"sea": "s"}, "mouth": [0.2, 0.2]}]})),
            ("rivers.0.source".into(), "Invalid input".into())
        );
        assert_eq!(
            first(json!({"version": 1, "sites": [{"id": "s", "kind": "city", "at": [0.1, 0.1], "country": "abc"}]})).1,
            "Invalid string: must match pattern /^[A-Z][A-Z0-9]{2}$/u"
        );
        assert_eq!(
            first(json!({"version": 1, "lands": [{"id": "a", "name": "bad\u{7}", "polygons": [square(0.1)]}]})).1,
            "Names must not contain control characters"
        );
        assert_eq!(
            first(json!({"version": 1, "rivers": [{"id": "r", "source": [0.1, 0.1], "mouth": [0.2, 0.2], "size": 2.5}]})).1,
            "Invalid input: expected int, received number"
        );
    }

    #[test]
    fn a_model_text_lists_unknown_keys_in_text_order() {
        let error = match geography_model_from_text(r#"{"version": 1, "zebra": 1, "apple": 2}"#) {
            Err(GeographyReadError::Schema(error)) => error,
            other => panic!("expected a schema error, got {other:?}"),
        };
        assert_eq!(error.issues[0].message, "Unrecognized keys: \"zebra\", \"apple\"");
        assert!(matches!(geography_model_from_text("{"), Err(GeographyReadError::Json(_))));
    }

    #[test]
    fn model_round_trips_through_serde() {
        let value = json!({
            "version": 1, "name": "W",
            "rivers": [{"id": "r", "source": {"lake": "m"}, "mouth": {"river": "q"}, "via": [[0.5, 0.5]]}],
            "straits": [{"id": "s", "between": [{"land": "a"}, [0.1, 0.1]]}],
        });
        let model = geography_model_from_value(&value).unwrap();
        let back = serde_json::to_value(&model).unwrap();
        assert_eq!(back["rivers"][0]["source"], json!({"lake": "m"}));
        assert_eq!(back["straits"][0]["between"][1], json!([0.1, 0.1]));
        assert_eq!(geography_model_from_value(&back).unwrap(), model);
    }

    #[test]
    fn geography_paths_must_be_workspace_relative_json_files() {
        for bad in [
            "../geography.json",
            "geography/../../world.json",
            "C:\\world.json",
            "/etc/world.json",
            "\\\\server\\share\\world.json",
            "world.png",
            "world.json:stream",
            "world.jsonl",
            "geography\u{0}.json",
        ] {
            assert!(!geography_path_issues(&Value::String(bad.to_string())).is_empty(), "{bad:?}");
        }
        for good in ["geography/world.json", "world.JSON", "a/b/c/model.json"] {
            assert!(geography_path_issues(&Value::String(good.to_string())).is_empty(), "{good:?}");
        }
    }
}
