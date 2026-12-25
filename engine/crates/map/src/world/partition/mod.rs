//! Ported from `src/hoi4_agent_tools/map/partition.ts` (packet at5-map-world).
//!
//! The feature-aware partition as a reusable service (ADR 0058). [`partition_world`] cuts the map
//! into provinces along its natural lines and returns the provinces, the weighted province graph,
//! the barrier raster and the groupings (geography region and ground class per province) that the
//! state and region clustering reads. World generation calls it, and so can the territory
//! assignment service to grow countries over the same graph. The TS `signal` is dropped: the
//! engine has its own cancellation.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

pub mod fields;
pub mod geography;
pub mod graph;
pub mod groups;
pub mod provinces;
pub mod tuning;
pub mod watershed;

use self::fields::{PARTITION_KIND, PARTITION_TERRAIN, PartitionFields};
use self::graph::{ProvinceGraph, build_province_graph_from_provinces};
use self::groups::{ClusterHooks, ClusterOptions, cluster_provinces};
use self::provinces::{FeaturePartitionDiagnostics, FeaturePartitionInput, PartitionStatistics, partition_provinces};
use self::tuning::{PartitionBaseSizes, PartitionTuning, ResolvedPartitionTuning, resolve_partition_tuning};
use crate::model::{MapError, OrderedMap};
use crate::relief::provinces::WorldProvinces;

/// Which partition a request gets (`PartitionMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartitionMode {
    Legacy,
    FeatureAware,
}

impl PartitionMode {
    /// The TS string of the mode: `'legacy'` or `'feature-aware'`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::FeatureAware => "feature-aware",
        }
    }
}

/// Which partition a request gets. A request that names one gets it; otherwise a world described
/// by a geography model gets the feature-aware partition (the model has regions, walls and
/// densities that only it can use) and every other request keeps the legacy partition, so its
/// output stays byte-identical for a seed.
pub fn resolve_partition_mode(requested: Option<PartitionMode>, has_geography: bool) -> PartitionMode {
    requested.unwrap_or(if has_geography { PartitionMode::FeatureAware } else { PartitionMode::Legacy })
}

/// `WorldPartitionInput`. The fields are moved in and handed back in [`WorldPartition::fields`].
#[derive(Debug, Clone)]
pub struct WorldPartitionInput {
    pub fields: PartitionFields,
    pub tuning: ResolvedPartitionTuning,
    /// A safe integer.
    pub seed: f64,
    /// Land pixels that each get a province of their own (see `FeaturePartitionInput.pins`).
    pub pins: Option<Vec<usize>>,
}

/// The result of [`partition_world`] (`WorldPartition`).
#[derive(Debug, Clone)]
pub struct WorldPartition {
    pub fields: PartitionFields,
    pub tuning: ResolvedPartitionTuning,
    pub provinces: WorldProvinces,
    pub graph: ProvinceGraph,
    /// Natural-line strength, 0 to 255, at every pixel.
    pub barrier: Vec<u8>,
    /// Geography region (or named sea) of each province, 0 for none: the region holding most pixels.
    pub province_region: Vec<u16>,
    /// Ground class (`PARTITION_TERRAIN`) of each land province, the class holding most pixels. A
    /// sea province has 0 when it touches land (shelf) and 1 when it does not (open sea).
    pub province_ground: Vec<u8>,
    pub statistics: PartitionStatistics,
    pub notes: Vec<FeaturePartitionDiagnostics>,
}

/// The class or region holding most pixels of every province.
fn majority_per_province<T: Copy + Into<u16>>(pixel: &[i32], plane: &[T], count: usize, include: impl Fn(usize) -> bool, empty: u16) -> Vec<u16> {
    let mut best = vec![empty; count];
    let mut best_count = vec![0u32; count];
    let mut tally: HashMap<u64, u32> = HashMap::new();
    let mut last_key: Option<u64> = None;
    let mut run: u32 = 0;
    let mut flush = |last_key: Option<u64>, run: u32| {
        let Some(key) = last_key else { return };
        let total = tally.get(&key).copied().unwrap_or(0) + run;
        tally.insert(key, total);
        let id = (key / 65_536) as usize;
        let value = (key % 65_536) as u16;
        if total > best_count[id] || (total == best_count[id] && value < best[id]) {
            best_count[id] = total;
            best[id] = value;
        }
    };
    for (p, id) in pixel.iter().enumerate() {
        if !include(p) {
            continue;
        }
        let key = (*id as u64) * 65_536 + u64::from(plane[p].into());
        if Some(key) != last_key {
            flush(last_key, run);
            last_key = Some(key);
            run = 0;
        }
        run += 1;
    }
    flush(last_key, run);
    best
}

/// Cut a map into provinces along its natural lines and build the weighted province graph.
pub fn partition_world(input: WorldPartitionInput) -> Result<WorldPartition, MapError> {
    let WorldPartitionInput { fields, tuning, seed, pins } = input;
    let result = partition_provinces(&FeaturePartitionInput { fields: &fields, tuning: &tuning, seed, pins: pins.as_deref() })?;
    let provinces = result.provinces;
    let graph = build_province_graph_from_provinces(fields.width, fields.height, &provinces, Some(&result.barrier))?;
    let count = provinces.kind.len();
    let province_region = majority_per_province(&provinces.pixel, &fields.region_id, count, |p| fields.kind[p] != PARTITION_KIND.lake, 0);
    let mut province_ground: Vec<u8> =
        majority_per_province(&provinces.pixel, &fields.terrain_class, count, |p| fields.kind[p] == PARTITION_KIND.land, u16::from(PARTITION_TERRAIN.water))
            .into_iter()
            .map(|value| value as u8)
            .collect();
    for (id, ground) in province_ground[..count].iter_mut().enumerate() {
        if provinces.kind[id] == PARTITION_KIND.sea {
            let mut shelf = false;
            for e in graph.offsets[id]..graph.offsets[id + 1] {
                if graph.kind[graph.to[e as usize] as usize] == PARTITION_KIND.land {
                    shelf = true;
                }
            }
            *ground = u8::from(!shelf);
        }
    }
    Ok(WorldPartition {
        fields,
        tuning,
        provinces,
        graph,
        barrier: result.barrier,
        province_region,
        province_ground,
        statistics: result.statistics,
        notes: result.notes,
    })
}

/// Resolve tuning against a request and partition in one call. The tuning is resolved (and
/// refused) first, as the TS evaluates it before the partition starts.
pub fn partition_world_from_request(
    fields: PartitionFields,
    seed: f64,
    tuning: Option<&PartitionTuning>,
    base: &PartitionBaseSizes,
    pins: Option<Vec<usize>>,
) -> Result<WorldPartition, MapError> {
    let resolved = resolve_partition_tuning(tuning, &base.with_size(fields.width, fields.height))?;
    partition_world(WorldPartitionInput { fields, seed, pins, tuning: resolved })
}

/// Cluster land provinces into states. `members` are one country's provinces of one strategic
/// region (or any group the caller chose); the clusters follow natural lines, never join provinces
/// of different geography regions and prefer like ground. Returns the cluster of every member,
/// numbered from 0 by smallest member id.
pub fn cluster_states(partition: &WorldPartition, members: &[usize]) -> OrderedMap<usize, usize> {
    let states = partition.tuning.states;
    let region = &partition.province_region;
    let ground = &partition.province_ground;
    let table: HashMap<u32, &fields::PartitionRegion> = partition.fields.regions.as_deref().unwrap_or(&[]).iter().map(|entry| (entry.id, entry)).collect();
    // A geography region may ask for its own state size; its provinces never mix with another's.
    let mut by_region: BTreeMap<u16, Vec<usize>> = BTreeMap::new();
    for &id in members {
        by_region.entry(region[id]).or_default().push(id);
    }
    let mut combined: HashMap<usize, usize> = HashMap::new();
    let mut offset = 0usize;
    for (region_id, list) in &by_region {
        let options = match table.get(&u32::from(*region_id)).and_then(|entry| entry.provinces_per_state) {
            None => ClusterOptions { min: states.min, target: states.target, max: states.max, ..Default::default() },
            Some(per) => ClusterOptions { min: per[0], target: per[1], max: tuning::js_max(per[2], per[1]), ..Default::default() },
        };
        let label = |id: usize| i64::from(ground[id]);
        let clusters = cluster_provinces(list, &partition.graph, &options, &ClusterHooks { group: None, label: Some(&label) });
        let mut largest: i64 = -1;
        for (id, cluster) in clusters.iter() {
            combined.insert(*id, offset + cluster);
            if *cluster as i64 > largest {
                largest = *cluster as i64;
            }
        }
        offset = (offset as i64 + largest + 1) as usize;
    }
    // Number the clusters by their smallest member, as every clustering here does.
    let mut dense: HashMap<usize, usize> = HashMap::new();
    let mut result: OrderedMap<usize, usize> = OrderedMap::default();
    let mut sorted: Vec<usize> = members.to_vec();
    sorted.sort_unstable();
    for id in sorted {
        let cluster = combined[&id];
        let next = dense.len();
        let number = *dense.entry(cluster).or_insert(next);
        result.set(id, number);
    }
    result
}

/// What [`cluster_regions`] clusters (`'land' | 'sea'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionClusterKind {
    Land,
    Sea,
}

/// Cluster provinces into strategic regions: land by basin and ground inside each geography
/// region, sea by named sea and by shelf against open water. Pass the land provinces or the sea
/// provinces as `members`.
pub fn cluster_regions(partition: &WorldPartition, members: &[usize], kind: RegionClusterKind) -> OrderedMap<usize, usize> {
    let options = match kind {
        RegionClusterKind::Land => partition.tuning.regions,
        RegionClusterKind::Sea => partition.tuning.sea_regions,
    };
    let region = &partition.province_region;
    let ground = &partition.province_ground;
    let group = |id: usize| i64::from(region[id]);
    let label = |id: usize| i64::from(ground[id]);
    cluster_provinces(
        members,
        &partition.graph,
        &ClusterOptions { min: options.min, target: options.target, max: options.max, ..Default::default() },
        &ClusterHooks { group: Some(&group), label: Some(&label) },
    )
}

#[cfg(test)]
mod tests {
    use super::fields::{PartitionBitmapInput, PartitionRegion, PartitionRegionKind, partition_fields_from_bitmaps};
    use super::*;

    const BASE: PartitionBaseSizes = PartitionBaseSizes {
        land_province_pixels: 300.0,
        sea_province_pixels: 1_500.0,
        provinces_per_state: 6.0,
        land_provinces_per_region: 25.0,
        sea_provinces_per_region: 10.0,
    };

    fn input(fields: PartitionFields, tuning: Option<&PartitionTuning>, seed: f64, base: &PartitionBaseSizes) -> Result<WorldPartition, MapError> {
        let resolved = resolve_partition_tuning(tuning, &base.with_size(fields.width, fields.height))?;
        partition_world(WorldPartitionInput { fields, tuning: resolved, seed, pins: None })
    }

    fn ids_of(provinces: &WorldProvinces, kind: u8) -> Vec<usize> {
        provinces.kind.iter().enumerate().filter(|(_, value)| **value == kind).map(|(id, _)| id).collect()
    }

    #[test]
    fn chooses_the_partition_from_the_request_and_the_geography() {
        assert_eq!(resolve_partition_mode(None, false), PartitionMode::Legacy);
        assert_eq!(resolve_partition_mode(None, true), PartitionMode::FeatureAware);
        assert_eq!(resolve_partition_mode(Some(PartitionMode::Legacy), true), PartitionMode::Legacy);
        assert_eq!(resolve_partition_mode(Some(PartitionMode::FeatureAware), false), PartitionMode::FeatureAware);
        assert_eq!(PartitionMode::FeatureAware.as_str(), "feature-aware");
        assert_eq!(serde_json::to_string(&PartitionMode::FeatureAware).unwrap(), "\"feature-aware\"");
    }

    #[test]
    fn refuses_a_plan_that_needs_more_provinces_than_the_engine_and_the_text_tables_allow() {
        let size = 1_024;
        let kind = vec![1u8; size * 512];
        let fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width: size, height: 512, kind: &kind, ..Default::default() });
        let tuning = PartitionTuning {
            land_area: Some(tuning::LandAreaTuning { fertile: Some(20.0), hills: Some(20.0), mountain: Some(20.0), waste: Some(20.0) }),
            min_province_pixels: Some(20.0),
            ..Default::default()
        };
        let base = PartitionBaseSizes { land_province_pixels: 20.0, ..BASE };
        let error = input(fields, Some(&tuning), 1.0, &base).unwrap_err();
        assert_eq!(error.code, "MAP_PARTITION_PROVINCE_COUNT_HIGH");
    }

    #[test]
    fn refuses_fields_that_do_not_match_the_map_with_the_fields_code() {
        let kind = vec![1u8; 256 * 128];
        let fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width: 256, height: 128, kind: &kind, ..Default::default() });
        let mut short = fields.clone();
        short.slope = vec![0; 4];
        assert_eq!(input(short, None, 7.0, &BASE).unwrap_err().code, "MAP_PARTITION_FIELDS_INVALID");
        assert_eq!(input(fields, None, 1.5, &BASE).unwrap_err().code, "MAP_PARTITION_FIELDS_INVALID");
    }

    #[test]
    fn refuses_a_mask_that_needs_more_than_65000_provinces_before_it_plans_anything() {
        let (width, height) = (1_024, 512);
        let mut kind = vec![0u8; width * height];
        // Isolated land pixels on a checkerboard: every one needs its own province.
        for y in (0..height).step_by(2) {
            for x in (0..width).step_by(2) {
                kind[y * width + x] = 1;
            }
        }
        let fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width, height, kind: &kind, ..Default::default() });
        assert_eq!(input(fields, None, 7.0, &BASE).unwrap_err().code, "MAP_WORLD_TOO_MANY_PROVINCES");
    }

    /// The `partition inputs from the geography model` world of the TS test: two land regions side by
    /// side, the west one dense with its own state size, and a wall at x = 200.
    fn modelled() -> PartitionFields {
        let (width, height) = (1_024usize, 512usize);
        let kind = vec![1u8; width * height];
        let mut fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width, height, kind: &kind, ..Default::default() });
        for y in 0..height {
            for x in 0..width {
                fields.region_id[y * width + x] = if x < width / 2 { 1 } else { 2 };
            }
        }
        // A wall along x = 200, three pixels thick.
        for y in 80..432 {
            for x in 199..=201 {
                fields.barrier[y * width + x] = 255;
            }
        }
        fields.regions = Some(vec![
            PartitionRegion {
                id: 1,
                name: Some("Dense".into()),
                kind: PartitionRegionKind::Land,
                province_area_px: Some(100.0),
                provinces_per_state: Some([2.0, 3.0, 4.0]),
            },
            PartitionRegion { id: 2, name: Some("Wild".into()), kind: PartitionRegionKind::Land, province_area_px: Some(600.0), provinces_per_state: None },
        ]);
        fields
    }

    #[test]
    fn cuts_along_region_borders_and_honours_the_density_each_region_asks_for() {
        let width = 1_024;
        let base = PartitionBaseSizes { land_province_pixels: 300.0, ..BASE };
        let fields = modelled();
        let region_id = fields.region_id.clone();
        let result = input(fields, None, 4.0, &base).unwrap();
        // No province straddles the border between the regions.
        let mut regions_of: HashMap<i32, std::collections::HashSet<u16>> = HashMap::new();
        for (p, id) in result.provinces.pixel.iter().enumerate() {
            regions_of.entry(*id).or_default().insert(region_id[p]);
        }
        assert_eq!(regions_of.values().filter(|set| set.len() > 1).count(), 0);
        let (mut dense, mut wild) = (Vec::new(), Vec::new());
        for id in ids_of(&result.provinces, 1) {
            let size = result.provinces.size[id] as f64;
            if result.province_region[id] == 1 { dense.push(size) } else { wild.push(size) }
        }
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        assert!(mean(&wild) / mean(&dense) > 3.0);
        // A wall: no province straddles it and a border lies on it.
        let (mut straddling, mut on_wall) = (0, 0);
        for y in 100..412 {
            let at = |x: usize| result.provinces.pixel[y * width + x];
            if at(197) == at(203) {
                straddling += 1;
            }
            if at(198) != at(202) {
                on_wall += 1;
            }
        }
        assert!(straddling < 16, "{straddling} rows straddle the wall");
        assert!(on_wall > 280, "{on_wall} rows have a border on the wall");
        // States inside a region have the size the region asks for.
        let members = ids_of(&result.provinces, 1);
        let states = cluster_states(&result, &members);
        let mut sizes: HashMap<usize, usize> = HashMap::new();
        let mut first_of: HashMap<usize, usize> = HashMap::new();
        for (id, cluster) in states.iter() {
            *sizes.entry(*cluster).or_default() += 1;
            let peer = *first_of.entry(*cluster).or_insert(*id);
            // No state mixes the two regions.
            assert_eq!(result.province_region[*id], result.province_region[peer]);
        }
        let dense_max = states.iter().filter(|(id, _)| result.province_region[**id] == 1).map(|(_, cluster)| sizes[cluster]).max().unwrap();
        assert!(dense_max <= 4);
        assert_eq!(states.len(), members.len());
    }

    #[test]
    fn clusters_regions_of_land_and_sea_never_mixing_the_groups_the_caller_names() {
        let result = input(modelled(), None, 4.0, &BASE).unwrap();
        let land = ids_of(&result.provinces, 1);
        let regions = cluster_regions(&result, &land, RegionClusterKind::Land);
        assert_eq!(regions.len(), land.len());
        // The two geography regions are two groups: no region cluster mixes them.
        let mut owner: HashMap<usize, u16> = HashMap::new();
        for (id, cluster) in regions.iter() {
            let region = *owner.entry(*cluster).or_insert(result.province_region[*id]);
            assert_eq!(region, result.province_region[*id]);
        }
        // Clusters are numbered from 0 by their smallest member.
        let mut previous = -1i64;
        let mut seen = std::collections::HashSet::new();
        for (_, cluster) in regions.iter() {
            if seen.insert(*cluster) {
                assert_eq!(*cluster as i64, previous + 1);
                previous = *cluster as i64;
            }
        }
        // A single province and an empty group cluster too.
        assert!(cluster_states(&result, &[]).is_empty());
        let one = cluster_states(&result, &[land[0]]);
        assert_eq!(one.iter().map(|(a, b)| (*a, *b)).collect::<Vec<_>>(), vec![(land[0], 0)]);
    }

    #[test]
    fn the_ground_of_a_sea_province_says_whether_it_touches_land() {
        // A land block in the middle of a sea.
        let (width, height) = (256usize, 128usize);
        let mut kind = vec![0u8; width * height];
        for y in 30..100 {
            for x in 60..200 {
                kind[y * width + x] = 1;
            }
        }
        let fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width, height, kind: &kind, ..Default::default() });
        let result = input(fields, None, 3.0, &BASE).unwrap();
        let mut shelf = 0;
        let mut open = 0;
        for id in ids_of(&result.provinces, 0) {
            let touches = (result.graph.offsets[id]..result.graph.offsets[id + 1]).any(|e| result.graph.kind[result.graph.to[e as usize] as usize] == 1);
            assert_eq!(result.province_ground[id], u8::from(!touches));
            if touches { shelf += 1 } else { open += 1 }
        }
        assert!(shelf > 0 && open > 0, "shelf {shelf} open {open}");
        // A land province has the ground class that holds most of its pixels.
        for id in ids_of(&result.provinces, 1) {
            assert_eq!(result.province_ground[id], PARTITION_TERRAIN.plains);
            assert_eq!(result.province_region[id], 0);
        }
    }

    #[test]
    fn the_request_entry_refuses_the_tuning_before_the_fields() {
        let kind = vec![1u8; 256 * 128];
        let mut fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width: 256, height: 128, kind: &kind, ..Default::default() });
        fields.slope = vec![0; 4];
        let tuning = PartitionTuning { provinces_per_state: Some([9.0, 3.0]), ..Default::default() };
        let error = partition_world_from_request(fields, 7.0, Some(&tuning), &BASE, None).unwrap_err();
        assert_eq!(error.code, "MAP_PARTITION_STATE_SIZE_CONTRADICTORY");
    }
}
