//! Ported from `src/hoi4_agent_tools/map/relief/fields.ts`.
//!
//! The typed interface between terrain synthesis and the stages that read its fields: the
//! feature-aware partition (ADR 0058), the border-naturalness metric (ADR 0059), climate and biome and the
//! composite renders. Every field is a plain array with its grid size, so a consumer needs
//! no knowledge of how it was made (ADR 0056).

use serde::{Deserialize, Serialize};

/// A raster over the map: `scale` map pixels per cell on each axis (1 for full size, 2 for half).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldRaster<T> {
    pub width: usize,
    pub height: usize,
    /// 1 or 2.
    pub scale: u8,
    pub data: Vec<T>,
}

/// What makes a pixel a barrier; the flags combine in `BarrierField::sources`.
pub const BARRIER_RIVER: u8 = 1;
pub const BARRIER_CREST: u8 = 2;
pub const BARRIER_STEEP: u8 = 4;
pub const BARRIER_LAKE_SHORE: u8 = 8;
/// A range declared `barrier: 'impassable'`, outside its pass gaps.
pub const BARRIER_WALL: u8 = 16;
/// A range declared `barrier: 'fort-line'`, outside its pass gaps.
pub const BARRIER_FORT_LINE: u8 = 32;

/// Where a border should prefer to run. `strength` is 0 to 255 (rivers by width 100 to 212, steep
/// ground 60 to 200, crests 150, lake shores 90, walls 255, fort lines 180); `sources` holds the
/// flags of everything that contributed. Both are full size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarrierField {
    pub width: usize,
    pub height: usize,
    pub strength: Vec<u8>,
    pub sources: Vec<u8>,
}

/// Valleys and floodplains the rivers carved, at half size: 0 where nothing was carved, 255 for a
/// cut of 25 height units or more. Fertility and settlement read it: river plains are flat and wet.
pub type ValleyField = FieldRaster<u8>;

/// Distance in map pixels to the nearest range crest, clipped at 255, at half size.
pub type CrestDistanceField = FieldRaster<u8>;

/// How much of a pixel belongs to mountains, 0 to 255, at half size (0 on plains and water).
pub type MountainField = FieldRaster<u8>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerrainFields {
    pub barrier: BarrierField,
    pub valley: ValleyField,
    pub crest_distance: CrestDistanceField,
    pub mountain: MountainField,
}

/// Where a river ends (`RiverReportEntry.mouth`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RiverMouth {
    Sea,
    Lake,
    Edge,
    River,
}

/// How a river meets its parent (`RiverReportEntry.junction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RiverJunction {
    None,
    Tributary,
    Distributary,
}

/// One named or unnamed river as written, for reports and for stages that need river topology.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RiverReportEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub named: bool,
    pub pixels: f64,
    /// Straight-line to path length: 1 is a straight river.
    pub sinuosity: f64,
    pub mouth: RiverMouth,
    /// The river this one joins or branches from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub junction: RiverJunction,
    /// Widest index (3 to 11) and the highest tributary order.
    pub width: f64,
    pub order: f64,
    /// False when the river could not be routed to its end at full resolution.
    pub complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReliefStatistics {
    pub land_pixels: f64,
    pub median: f64,
    pub p99: f64,
    pub maximum: f64,
    /// Mean absolute central height step over land, per half-resolution pixel (vanilla: 0.97).
    pub mean_step: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RiverStatistics {
    pub pixels: f64,
    /// Share of land pixels.
    pub land_share: f64,
    pub count: f64,
    /// Rivers the model names, not counting their distributaries.
    pub named: f64,
    /// Distributary channels of named deltas.
    pub distributaries: f64,
    /// Rivers of the accumulation network.
    pub streams: f64,
    /// Share of river pixels on straight 41-pixel stretches (the base game: 0.011).
    pub straight_share: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_entries_serialise_in_the_ts_shape() {
        let entry = RiverReportEntry {
            id: "r".into(),
            name: None,
            named: false,
            pixels: 3.0,
            sinuosity: 1.0,
            mouth: RiverMouth::Sea,
            parent: Some("p".into()),
            junction: RiverJunction::Distributary,
            width: 4.0,
            order: 1.0,
            complete: true,
        };
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["mouth"], "sea");
        assert_eq!(json["junction"], "distributary");
        assert!(json.get("name").is_none());
        let back: RiverReportEntry = serde_json::from_value(json).unwrap();
        assert_eq!(back, entry);
        let flags = [BARRIER_RIVER, BARRIER_CREST, BARRIER_STEEP, BARRIER_LAKE_SHORE, BARRIER_WALL, BARRIER_FORT_LINE];
        assert_eq!(flags.iter().fold(0, |a, b| a | b), 63);
    }
}
