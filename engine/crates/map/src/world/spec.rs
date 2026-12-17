//! Ported from `src/hoi4_agent_tools/map/world.ts` (lines 1 to 272 and the permanent-snow input):
//! the types of `generateWorld`: `WorldCountry`, `WorldRealm`, `WorldRealms`, `WorldRealmSummary`,
//! `WorldSpec`, `WorldContext`, `WorldFile`, `WorldNote`, `GeneratedWorld`, `PermanentSnowInput`
//! and `VANILLA_PERMANENT_SNOW`. The code of `generateWorld` is [`super::generate`].
//!
//! Numbers follow the crate rule: sizes and counts that index arrays are `usize`, every number the
//! TS only computes with (seeds, shares, pixel sizes, per-state counts) stays `f64`. Optional TS
//! fields are `Option`. Typed arrays are owned `Vec`s (a `Buffer` is `Vec<u8>`).

use crate::parse::bmp::Rgb;
use crate::relief::colour::{ColourClass, ColourMapProfile, WorldLook};
use crate::relief::geography::ResolvedGeography;
use crate::relief::macro_relief::ReliefScaleName;
use crate::relief::painted::PaintedReliefSettings;
use crate::relief::terrain::{PartialReliefSettings, SynthesizedTerrain};
use crate::supply::RailCostModel;

// `external`: types that belong to packet at5-map-refs and to the partition agent and may not exist
// yet. While `world::external_stub` stands, they come from it. To adapt, replace this block with:
//   use crate::gameplay::crossings::CrossingPlan;
//   use crate::gameplay::economy::EconomyPlan;
//   use crate::references::reference_world::ReferenceWorldRaster;
//   use crate::world::partition_spec::WorldPartitionSpec;
pub use super::external_stub::{CrossingPlan, EconomyPlan, ReferenceWorldRaster, WorldPartitionSpec};

pub use crate::relief::classify::EdgeSpec;
pub use crate::relief::classify::{PermanentSnowInput, WorldNote};
/// `WorldContext` of `world.ts`: the conventions of the installed sources (defined with
/// `buildWorldContext` in `relief/context.rs`).
pub use crate::relief::context::WorldContext;

/// `WorldCountry.ideology`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldIdeology {
    Democratic,
    Communism,
    Fascism,
    Neutrality,
}

impl WorldIdeology {
    /// The TS string of the ideology.
    pub fn name(self) -> &'static str {
        match self {
            WorldIdeology::Democratic => "democratic",
            WorldIdeology::Communism => "communism",
            WorldIdeology::Fascism => "fascism",
            WorldIdeology::Neutrality => "neutrality",
        }
    }

    /// The ideology of a TS string.
    pub fn from_name(name: &str) -> Option<WorldIdeology> {
        [WorldIdeology::Democratic, WorldIdeology::Communism, WorldIdeology::Fascism, WorldIdeology::Neutrality]
            .into_iter()
            .find(|ideology| ideology.name() == name)
    }
}

/// `WorldCountry`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldCountry {
    pub tag: String,
    pub name: String,
    pub adjective: Option<String>,
    pub color: Option<Rgb>,
    /// Relative share of the land; default 1.
    pub share: Option<f64>,
    pub ideology: Option<WorldIdeology>,
}

/// `WorldPoint` (not exported by `world.ts`): a point in top-left pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldPoint {
    pub x: f64,
    pub y: f64,
}

/// `WorldPolygon`: a ring of points.
pub type WorldPolygon = Vec<WorldPoint>;

/// `WorldRealm`: a country the workspace owns; the world places it and writes none of its country
/// files.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldRealm {
    pub tag: String,
    pub capital: WorldPoint,
    pub seeds: Option<Vec<WorldPoint>>,
    pub claim: Option<Vec<WorldPolygon>>,
    pub exclude: Option<Vec<WorldPolygon>>,
}

/// `WorldRealms.islands`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealmIslands {
    Nearest,
    OneOwner,
    Unowned,
}

impl RealmIslands {
    /// The TS string of the rule.
    pub fn name(self) -> &'static str {
        match self {
            RealmIslands::Nearest => "nearest",
            RealmIslands::OneOwner => "one-owner",
            RealmIslands::Unowned => "unowned",
        }
    }

    /// The rule of a TS string.
    pub fn from_name(name: &str) -> Option<RealmIslands> {
        [RealmIslands::Nearest, RealmIslands::OneOwner, RealmIslands::Unowned].into_iter().find(|rule| rule.name() == name)
    }
}

/// `WorldRealms`: workspace-owned countries (ADR 0069); `countries` then carries their tags, names
/// and weights.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldRealms {
    pub list: Vec<WorldRealm>,
    pub unowned: Option<Vec<WorldPolygon>>,
    pub islands: Option<RealmIslands>,
}

/// `WorldRealmSummary`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldRealmSummary {
    pub tag: String,
    pub capital_state: i64,
    pub capital_province: i64,
    pub states: Vec<i64>,
    pub provinces: usize,
    pub land_share: f64,
    pub target_share: f64,
}

/// `WorldSpec.referenceCities`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldReferenceCity {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub country_tag: Option<String>,
}

/// `WorldSpec.referenceLabels[].kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldLabelKind {
    State,
    Country,
    City,
    Sea,
    Region,
    Mountain,
    Geography,
}

impl WorldLabelKind {
    /// The TS string of the kind.
    pub fn name(self) -> &'static str {
        match self {
            WorldLabelKind::State => "state",
            WorldLabelKind::Country => "country",
            WorldLabelKind::City => "city",
            WorldLabelKind::Sea => "sea",
            WorldLabelKind::Region => "region",
            WorldLabelKind::Mountain => "mountain",
            WorldLabelKind::Geography => "geography",
        }
    }

    /// The kind of a TS string.
    pub fn from_name(name: &str) -> Option<WorldLabelKind> {
        [
            WorldLabelKind::State,
            WorldLabelKind::Country,
            WorldLabelKind::City,
            WorldLabelKind::Sea,
            WorldLabelKind::Region,
            WorldLabelKind::Mountain,
            WorldLabelKind::Geography,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
}

/// `WorldSpec.referenceLabels[]`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldReferenceLabel {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub kind: WorldLabelKind,
}

/// `WorldSpec.inheritedContinents`: `keep` (default) also lists the continents of the active
/// `continent.txt`; `drop` writes only the generated continents and reports the dropped keys in
/// `droppedContinents`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InheritedContinents {
    Keep,
    Drop,
}

/// `WorldSpec.autoStraits`: also write a crossing for every narrow channel the model does not
/// declare (ADR 0062); the largest gap in pixels. Needs a geography.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoStraits {
    pub max_gap_px: f64,
}

/// `WorldSpec.developmentModel`: `geography` (default for a geography world) plans ports,
/// development, resources, victory points and names from the model; `legacy` keeps the random
/// economy (ADR 0063).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevelopmentModel {
    Geography,
    Legacy,
}

/// `WorldSpec`.
#[derive(Clone, Debug)]
pub struct WorldSpec {
    pub world_name: Option<String>,
    pub starting_scenario: Option<bool>,
    pub width: usize,
    pub height: usize,
    pub seed: f64,
    pub land_coverage: f64,
    pub continents: usize,
    /// Optional land outlines in top-left pixel coordinates; they replace generated land.
    pub land_polygons: Option<Vec<WorldPolygon>>,
    pub land_province_pixels: f64,
    pub sea_province_pixels: f64,
    /// True when the caller gave neither province size: the sizes may then grow so the world stays
    /// near the base game's province count instead of failing.
    pub province_sizes_defaulted: Option<bool>,
    pub provinces_per_state: f64,
    pub land_provinces_per_region: f64,
    pub sea_provinces_per_region: f64,
    pub countries: Vec<WorldCountry>,
    /// When present the workspace owns the countries; `countries` lists them in the same order.
    pub realms: Option<WorldRealms>,
    pub continent_names: Option<Vec<String>>,
    pub inherited_continents: Option<InheritedContinents>,
    /// Where land drawn as snow stays permanent snow; the rest is ordinary land with seasonal snow.
    pub permanent_snow: Option<PermanentSnowInput>,
    pub start_date: String,
    pub rivers: usize,
    /// Resolved reference data is internal; callers provide a guarded workspace image path.
    pub reference_surface: Option<ReferenceWorldRaster>,
    pub reference_cities: Option<Vec<WorldReferenceCity>>,
    pub reference_labels: Option<Vec<WorldReferenceLabel>>,
    /// Resolved world edge policy (ADR 0061); absent keeps the previous behaviour.
    pub edge: Option<EdgeSpec>,
    /// Write the base map's north and south frame borders in `ambient_object.txt`.
    pub ambient_frame: Option<bool>,
    /// A resolved geography model (ADR 0056): land, relief and rivers are synthesised from it. The
    /// model must have been resolved for this map size. A reference picture, when given, still
    /// supplies the coast and the terrain classes.
    pub geography: Option<ResolvedGeography>,
    /// `Partial<ReliefSettings>`.
    pub relief: Option<PartialReliefSettings>,
    /// Raise the relief toward the reference picture's painted classes (ZR-27); needs both inputs.
    pub painted_relief: Option<PaintedReliefSettings>,
    /// Share of land pixels the river network covers (geography worlds); default 2%.
    pub river_density: Option<f64>,
    /// Largest number of unnamed river systems (geography worlds); absent keeps every system.
    pub river_count: Option<f64>,
    /// `legacy` keeps the original flat tints; `calibrated` follows ADR 0054.
    pub colormap_profile: Option<ColourMapProfile>,
    pub look: Option<WorldLook>,
    /// Opt-in feature-aware provinces, states and regions (ADR 0058). Absent or `legacy` keeps the
    /// warped Voronoi provinces and breadth-first clusters, byte for byte.
    pub partition: Option<WorldPartitionSpec>,
    /// Colour overrides by class for `look: 'custom'`, in the order given (a later entry of a class
    /// wins, as in `colour_table`).
    pub colormap_palette: Option<Vec<(ColourClass, [f64; 3])>>,
    pub auto_straits: Option<AutoStraits>,
    pub development_model: Option<DevelopmentModel>,
    /// Most impassable adjacency rows (default 2,000); lowered by tests of the limit.
    pub impassable_row_limit: Option<usize>,
}

/// `WorldFile`: one generated file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldFile {
    pub relative_path: String,
    pub content: Vec<u8>,
    pub media_type: String,
}

/// `GeneratedWorld.gameplay`: the crossing and economy plans of a geography world, for reports and
/// tests.
#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedGameplay {
    pub crossings: CrossingPlan,
    pub economy: Option<EconomyPlan>,
}

/// `GeneratedWorld.summary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeneratedWorldSummary {
    pub width: usize,
    pub height: usize,
    pub land_provinces: usize,
    pub sea_provinces: usize,
    pub lake_provinces: usize,
    pub states: usize,
    pub land_regions: usize,
    pub sea_regions: usize,
    pub countries: usize,
    pub rivers: usize,
}

/// `GeneratedWorld.realms`: workspace-owned countries and the states nobody owns (ADR 0069).
#[derive(Clone, Debug, PartialEq)]
pub struct GeneratedRealms {
    pub countries: Vec<WorldRealmSummary>,
    pub unowned_states: Vec<i64>,
}

/// `GeneratedWorld`.
pub struct GeneratedWorld {
    pub files: Vec<WorldFile>,
    /// The synthesised terrain and its fields, for worlds built from a geography model (ADR 0056).
    pub terrain: Option<SynthesizedTerrain>,
    /// Terrain-aware railway costs for `planSupplyRebuild` (geography worlds, ADR 0063).
    pub rail_cost: Option<Box<dyn RailCostModel>>,
    pub gameplay: Option<GeneratedGameplay>,
    pub warnings: Vec<String>,
    pub notes: Vec<WorldNote>,
    pub summary: GeneratedWorldSummary,
    pub realms: Option<GeneratedRealms>,
    /// Keys of the active `continent.txt` left out with `inheritedContinents: 'drop'`, sorted.
    pub dropped_continents: Option<Vec<String>>,
}

/// `VANILLA_PERMANENT_SNOW`: permanent snow in the base game 1.19.4.2 `terrain.bmp`, over its land
/// pixels: 10,628 mountain and 22,626 plains pixels, the plains almost all in the tenth of rows
/// nearest each pole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VanillaPermanentSnow {
    pub pixels: u64,
    pub land: u64,
    pub share: f64,
}

/// `VANILLA_PERMANENT_SNOW` (the same numbers as `classify::VANILLA_PERMANENT_SNOW`).
pub const VANILLA_PERMANENT_SNOW: VanillaPermanentSnow = VanillaPermanentSnow {
    pixels: crate::relief::classify::VANILLA_PERMANENT_SNOW.0,
    land: crate::relief::classify::VANILLA_PERMANENT_SNOW.1,
    share: crate::relief::classify::VANILLA_PERMANENT_SNOW.2,
};

/// The relief scale name of `WorldSpec.relief.scale` (re-exported for callers building a spec).
pub type WorldReliefScale = ReliefScaleName;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for name in ["democratic", "communism", "fascism", "neutrality"] {
            assert_eq!(WorldIdeology::from_name(name).map(WorldIdeology::name), Some(name));
        }
        for name in ["nearest", "one-owner", "unowned"] {
            assert_eq!(RealmIslands::from_name(name).map(RealmIslands::name), Some(name));
        }
        for name in ["state", "country", "city", "sea", "region", "mountain", "geography"] {
            assert_eq!(WorldLabelKind::from_name(name).map(WorldLabelKind::name), Some(name));
        }
        assert_eq!(WorldIdeology::from_name("monarchy"), None);
    }

    #[test]
    fn vanilla_permanent_snow_is_the_base_game_measure() {
        assert_eq!((VANILLA_PERMANENT_SNOW.pixels, VANILLA_PERMANENT_SNOW.land), (33_254, 4_353_170));
        assert_eq!(VANILLA_PERMANENT_SNOW.share, 0.0076);
    }
}
