//! Ported from `src/hoi4_agent_tools/map/world-partition.ts` (packet at5-map-world).
//!
//! The generator's side of the partition (ADR 0058): what `create_world` hands the partition when
//! a request asks for it, and the province-count guard both partitions share. Domain logic lives
//! in `partition/`; this file only adapts the generator's rasters to the partition's fields.

use serde::Serialize;
use serde_json::{Value, json};

use super::partition::PartitionMode;
use super::partition::fields::{PARTITION_KIND, PARTITION_TERRAIN, PartitionBitmapInput, PartitionFields, partition_fields_from_bitmaps};
use super::partition::geography::{GeographyPartitionOptions, partition_fields_from_geography, partition_fields_with_terrain_lines};
use super::partition::tuning::{PARTITION_PROVINCE_ERROR, PARTITION_PROVINCE_WARNING, PartitionTuning, js_max, js_min};
use crate::model::MapError;
use crate::relief::fields::TerrainFields;
use crate::relief::geography::ResolvedGeography;
use crate::relief::math::{js_round, to_uint8};

/// Opt-in partition request carried by the world spec. Absent means the legacy partition.
#[derive(Debug, Clone)]
pub struct WorldPartitionSpec {
    pub mode: PartitionMode,
    pub tuning: Option<PartitionTuning>,
    /// Fields from the relief, hydrology and geography stages; computed from the surface if absent.
    pub fields: Option<PartitionFields>,
}

/// Terrain class of each reference terrain code (`referenceTerrainNames` in `world.ts`).
fn reference_class(code: u8) -> u8 {
    let terrain = PARTITION_TERRAIN;
    // `REFERENCE_CLASSES[code] ?? PARTITION_TERRAIN.plains`.
    match code {
        0 => terrain.plains,
        1 => terrain.forest,
        2 => terrain.desert,
        3 => terrain.mountain,
        4 => terrain.snow,
        5 => terrain.mountain,
        6 => terrain.hills,
        7 => terrain.marsh,
        8 => terrain.jungle,
        _ => terrain.plains,
    }
}

/// The input of `surfacePartitionFields` (`SurfacePartitionInput`).
#[derive(Debug, Clone, Copy)]
pub struct SurfacePartitionInput<'a> {
    pub width: usize,
    pub height: usize,
    /// 0 = sea, 1 = land, 2 = lake.
    pub kind: &'a [u8],
    /// Land in [0, 1], water in [-1, 0].
    pub elevation: &'a [f32],
    pub moisture: &'a [f32],
    /// `rivers.bmp` indices: 0 to 11 river, 254 water, 255 land.
    pub river_pixels: &'a [u8],
    /// Reference terrain codes, when a picture supplied them.
    pub reference_terrain: Option<&'a [u8]>,
    /// `heightmap.bmp` values, when the terrain synthesis made them (land from 96). Slope and ridge
    /// are then read from them instead of from `elevation`, which stops at height 206.
    pub heights: Option<&'a [u8]>,
}

/// Value below which a share of the land lies, from a coarse histogram (no sort of 13 million).
fn land_quantiles(input: &SurfacePartitionInput<'_>, shares: &[f64]) -> Vec<f64> {
    const BINS: usize = 2048;
    let mut histogram = vec![0u32; BINS];
    let mut land = 0.0f64;
    for p in 0..input.kind.len() {
        if input.kind[p] != PARTITION_KIND.land {
            continue;
        }
        let value = js_min(1.0, js_max(0.0, f64::from(input.elevation[p])));
        let bin = js_min((BINS - 1) as f64, (value * BINS as f64).floor());
        // A NaN index is a property write on the typed array that changes no element.
        if !bin.is_nan() {
            histogram[bin as usize] += 1;
        }
        land += 1.0;
    }
    shares
        .iter()
        .map(|share| {
            let mut seen = 0.0f64;
            for (bin, count) in histogram.iter().enumerate() {
                seen += f64::from(*count);
                if seen >= share * land {
                    return (bin + 1) as f64 / BINS as f64;
                }
            }
            1.0
        })
        .collect()
}

/// Partition fields from the generator's own rasters: heights as `heightmap.bmp` will hold them,
/// the drainage rivers, and a per-pixel terrain class (the reference picture's when there is one,
/// otherwise elevation and moisture rules like the province terrain rules).
pub fn surface_partition_fields(input: &SurfacePartitionInput<'_>) -> PartitionFields {
    let (width, height, kind, elevation, moisture) = (input.width, input.height, input.kind, input.elevation, input.moisture);
    let total = width * height;
    let mut heights = vec![0u8; total];
    let mut terrain = vec![PARTITION_TERRAIN.water; total];
    let mut wet = vec![0u8; total];
    let (hill_level, mountain_level) = if input.reference_terrain.is_none() {
        let levels = land_quantiles(input, &[0.72, 0.88]);
        (levels[0], levels[1])
    } else {
        (1.0, 1.0)
    };
    for p in 0..total {
        wet[p] = to_uint8(js_round(js_min(1.0, js_max(0.0, f64::from(moisture[p]))) * 255.0));
        if kind[p] != PARTITION_KIND.land {
            heights[p] = 89;
            continue;
        }
        let value = f64::from(elevation[p]);
        heights[p] = match input.heights {
            None => to_uint8(js_min(255.0, js_max(96.0, js_round(96.0 + value * 110.0)))),
            Some(given) => to_uint8(js_max(96.0, f64::from(given[p]))),
        };
        if let Some(reference) = input.reference_terrain {
            terrain[p] = reference_class(reference[p]);
            continue;
        }
        let y = p / width;
        let latitude = (y as f64 / height as f64 - 0.5).abs() * 2.0;
        let m = f64::from(moisture[p]);
        terrain[p] = if value >= mountain_level {
            PARTITION_TERRAIN.mountain
        } else if value >= hill_level {
            PARTITION_TERRAIN.hills
        } else if latitude < 0.3 && m > 0.55 {
            PARTITION_TERRAIN.jungle
        } else if latitude > 0.25 && latitude < 0.55 && m < 0.42 {
            PARTITION_TERRAIN.desert
        } else if m > 0.62 {
            PARTITION_TERRAIN.marsh
        } else if m > 0.5 {
            PARTITION_TERRAIN.forest
        } else {
            PARTITION_TERRAIN.plains
        };
    }
    let identity: Vec<u8> = (0..=255u8).collect();
    partition_fields_from_bitmaps(&PartitionBitmapInput {
        width,
        height,
        kind,
        heights: Some(&heights),
        rivers: Some(input.river_pixels),
        terrain: Some(&terrain),
        terrain_classes: Some(&identity),
        moisture: Some(&wet),
        ..Default::default()
    })
}

/// Partition fields of a world built from a geography model: the surface fields read from the
/// synthesised heights, with the model's regions, densities and wall ranges
/// (`partition_fields_from_geography`) and the walls, fort lines and crests the synthesis drew
/// (`partition_fields_with_terrain_lines`).
pub fn geography_partition_fields(
    input: &SurfacePartitionInput<'_>,
    geography: &ResolvedGeography,
    terrain: &TerrainFields,
) -> Result<PartitionFields, MapError> {
    partition_fields_with_terrain_lines(
        partition_fields_from_geography(surface_partition_fields(input), geography, &GeographyPartitionOptions::default()),
        &terrain.barrier,
    )
}

/// A province-count note: `{ code, severity: 'warning', message, details }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProvinceCountNote {
    pub code: String,
    pub severity: &'static str,
    pub message: String,
    pub details: Value,
}

/// A province-count note for the legacy partition and the final check of the feature-aware one.
pub fn province_count_note(provinces: usize, mode: PartitionMode) -> Option<ProvinceCountNote> {
    if provinces <= PARTITION_PROVINCE_WARNING {
        return None;
    }
    Some(ProvinceCountNote {
        code: "MAP_PARTITION_PROVINCE_COUNT_HIGH".into(),
        severity: "warning",
        message: format!(
            "The world has {provinces} provinces. Vanilla has about 13,400 and the wiki advises at most about 21,000; the text tables (definitions, positions, buildings) near 16 MiB each stop loading beyond that. Raise landProvincePixels and seaProvincePixels to reduce the count"
        ),
        details: json!({
            "provinces": provinces,
            "warningAbove": PARTITION_PROVINCE_WARNING,
            "errorAbove": PARTITION_PROVINCE_ERROR,
            "mode": mode.as_str(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_above_14000_provinces_and_says_which_fields_to_change() {
        assert_eq!(province_count_note(13_999, PartitionMode::Legacy), None);
        let note = province_count_note(15_000, PartitionMode::FeatureAware).unwrap();
        assert_eq!(note.code, "MAP_PARTITION_PROVINCE_COUNT_HIGH");
        assert_eq!(note.severity, "warning");
        assert!(note.message.contains("landProvincePixels"));
        assert_eq!(note.details, json!({ "errorAbove": 21_000, "provinces": 15_000, "warningAbove": 14_000, "mode": "feature-aware" }));
        assert!(province_count_note(14_000, PartitionMode::Legacy).is_none());
        assert!(province_count_note(14_001, PartitionMode::Legacy).is_some());
    }

    #[test]
    fn terrain_classes_follow_elevation_moisture_and_latitude() {
        // A land strip: low dry land in the horse latitudes, wet low land at the equator, high ground.
        let (width, height) = (64usize, 64usize);
        let total = width * height;
        let kind = vec![1u8; total];
        let mut elevation = vec![0.1f32; total];
        let mut moisture = vec![0.52f32; total];
        for x in 0..width {
            elevation[x] = 0.99;
        }
        let equator = (height / 2) * width;
        for x in 0..width {
            moisture[equator + x] = 0.7;
        }
        let dry = (height / 8) * width;
        for x in 0..width {
            moisture[dry + x] = 0.3;
        }
        let rivers = vec![255u8; total];
        let fields = surface_partition_fields(&SurfacePartitionInput {
            width,
            height,
            kind: &kind,
            elevation: &elevation,
            moisture: &moisture,
            river_pixels: &rivers,
            reference_terrain: None,
            heights: None,
        });
        // The highest row is above the 88th percentile level: mountain.
        assert_eq!(fields.terrain_class[3], PARTITION_TERRAIN.mountain);
        // Latitude 0 and wet: jungle (the elevation of this row is below the hill level).
        assert_eq!(fields.terrain_class[equator + 5], PARTITION_TERRAIN.jungle);
        // Latitude 0.75 is outside the desert band (0.25 to 0.55), so a dry row of it is plains or forest.
        assert_ne!(fields.terrain_class[dry + 5], PARTITION_TERRAIN.desert);
        // Heights are land from 96.
        assert!(fields.fertility.len() == total);
    }

    #[test]
    fn a_reference_terrain_picture_supplies_the_classes() {
        let (width, height) = (32usize, 32usize);
        let total = width * height;
        let mut kind = vec![1u8; total];
        kind[0] = 0;
        let elevation = vec![0.2f32; total];
        let moisture = vec![0.5f32; total];
        let mut reference = vec![0u8; total];
        reference[40] = 2;
        reference[41] = 5;
        reference[42] = 200;
        let rivers = vec![255u8; total];
        let fields = surface_partition_fields(&SurfacePartitionInput {
            width,
            height,
            kind: &kind,
            elevation: &elevation,
            moisture: &moisture,
            river_pixels: &rivers,
            reference_terrain: Some(&reference),
            heights: None,
        });
        assert_eq!(fields.terrain_class[0], PARTITION_TERRAIN.water);
        assert_eq!(fields.terrain_class[40], PARTITION_TERRAIN.desert);
        assert_eq!(fields.terrain_class[41], PARTITION_TERRAIN.mountain);
        assert_eq!(fields.terrain_class[42], PARTITION_TERRAIN.plains);
    }
}
