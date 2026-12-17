//! The `add_landmass` request (packet T4, new).
//!
//! The caller resolves the island's geography model with its own resolver (the same model and
//! schema `create_world` takes) and sends the resolved form; every other field is plain data the
//! engine checks itself.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::relief::colour::WorldLook;
use crate::relief::geography::ResolvedGeography;
use crate::relief::macro_relief::ReliefScaleName;

/// One `add_landmass` operation.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddLandmass {
    pub id: String,
    /// `add_landmass` when the caller passes its operation through unchanged.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    /// The island's resolved geography on the frame of the map (`provinces.bmp` size): at most one
    /// land (the island's outline, when no `maskImage` is given) and its ranges, passes, volcanoes,
    /// plateaus, rivers and lakes.
    pub geography: ResolvedGeography,
    /// A drawn mask instead of the land polygon.
    #[serde(default)]
    pub mask_image: Option<MaskImage>,
    pub seed: i64,
    #[serde(default)]
    pub relief: Option<ReliefInput>,
    #[serde(default)]
    pub rivers: Option<RiverInput>,
    #[serde(default)]
    pub provinces: Option<ProvinceInput>,
    /// Continent name from `continent.txt`; default: the continent of the nearest land province.
    #[serde(default)]
    pub continent: Option<String>,
    #[serde(default)]
    pub states: StatesInput,
    #[serde(default)]
    pub region: RegionInput,
    #[serde(default)]
    pub supply: Option<SupplyInput>,
    #[serde(default)]
    pub crossings: Vec<CrossingInput>,
    /// Colour look of the island's land colour map; default `vanilla-temperate`.
    #[serde(default)]
    pub look: Option<WorldLook>,
    /// A sea province the island covers whole becomes one of its land provinces, keeping its id
    /// and colour, in the island's new strategic region (its old region loses it). Off by default:
    /// a covered sea province is then refused (`MAP_LANDMASS_SEA_SPLIT`). Refused when anything
    /// uses the province as sea (`MAP_LANDMASS_SEA_REFERENCED`) or its old region would be left
    /// empty (`MAP_LANDMASS_REGION_EMPTY`) or in more pieces (`MAP_LANDMASS_REGION_SPLIT`).
    #[serde(default)]
    pub absorb_covered_sea_provinces: bool,
}

/// A drawn mask: every pixel that is neither black nor fully transparent is land. Its bytes follow
/// the map files in the payload; the caller has read it from inside the workspace roots.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaskImage {
    pub display_path: String,
    pub sha256: String,
    pub size: u64,
    /// Map pixel of the image's top-left corner.
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReliefInput {
    #[serde(default)]
    pub scale: Option<ReliefScaleName>,
    #[serde(default)]
    pub detail: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RiverInput {
    #[serde(default)]
    pub density: Option<f64>,
    #[serde(default)]
    pub count: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProvinceInput {
    /// Target size of a land province in pixels; default: the mean land province of the map.
    #[serde(default)]
    pub land_province_pixels: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatesInput {
    /// Land provinces per state (default 6); the island is one state when it has fewer.
    #[serde(default)]
    pub provinces_per_state: Option<f64>,
    /// Owner (and core holder) of every new state; unowned when absent.
    #[serde(default)]
    pub owner: Option<String>,
    /// `state_category` of every new state (default `rural`).
    #[serde(default)]
    pub category: Option<String>,
    /// Manpower of the whole island, shared by land pixels (default 1,000 per land province).
    #[serde(default)]
    pub manpower: Option<f64>,
    /// State-level buildings of every new state (default `infrastructure = 1`).
    #[serde(default)]
    pub buildings: Option<BTreeMap<String, f64>>,
    /// Victory points of each state's capital province (none when absent).
    #[serde(default)]
    pub capital_victory_points: Option<f64>,
    /// State name per new state, in id order, for the report and file names; localisation keys
    /// stay `STATE_<id>`.
    #[serde(default)]
    pub names: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegionInput {
    /// Name for the region file and the report; the localisation key stays `STRATEGICREGION_<id>`.
    #[serde(default)]
    pub name: Option<String>,
    /// Copy the weather of this existing strategic region instead of the latitude default.
    #[serde(default)]
    pub weather_from_region: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SupplyInput {
    /// A supply node in every new state's capital.
    #[serde(default)]
    pub nodes: bool,
    /// Railways between the new states' capitals (only on the island).
    #[serde(default)]
    pub railways: bool,
    #[serde(default)]
    pub railway_level: Option<f64>,
}

/// A sea crossing from the island to an existing land province through one sea province.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CrossingInput {
    /// A map pixel on the island; the new province there is the crossing's island end.
    pub from_x: u32,
    pub from_y: u32,
    pub to_province: i64,
    pub through_province: i64,
    #[serde(default)]
    pub rule: Option<String>,
}
