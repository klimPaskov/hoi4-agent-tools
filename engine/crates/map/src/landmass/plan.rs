//! The `add_landmass` plan (packet T4, new): relief, provinces, terrain, states, one new strategic
//! region, positions and supply for an island in open sea, as the file changes of one rewrite.
//!
//! It never edits an existing strategic region: the island's land provinces (and its lakes) form
//! one new region, one connected piece by construction (one land component), and no other region
//! file is in the plan (issue #223). The one exception is opt-in: with
//! `absorbCoveredSeaProvinces`, a sea province the island covers whole moves from its old region to
//! the island's, and the old region file loses that one id (it stays non-empty and connected).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};

use super::mask::{EDGE_MARGIN, PixelBounds, island_kind, refuse, settle_against_map};
use super::partition::{NewProvince, Partition, coastal_flags, partition_island};
use super::raster::{EditableBmp, EditableDds};
use super::request::AddLandmass;
use super::text::{StateDraft, append_lines, insert_before_marker, region_text, remove_region_provinces, set_coastal, set_land_row, slug, state_text};
use crate::model::{MapError, MapIndex};
use crate::positions::{DerivedFile, PositionKind, PositionsMode, PositionsRequest, plan_map_positions};
use crate::relief::classify::{
    EdgeMode, EdgeSpec, ProvinceArrays, ProvinceTerrainInput, SNOW_REGION_LATITUDE, SynthesizedSnow, TerrainPassInput, VisualTerrain,
    classify_province_terrain, terrain_pass, trees_pass,
};
use crate::relief::clusters::{Random, grow_clusters};
use crate::relief::colour::{CalibratedColourMapInput, WorldLook, calibrated_colour_map};
use crate::relief::context::build_world_context;
use crate::relief::geography::ResolvedGeography;
use crate::relief::grid::{LAKE, LAND, SEA};
use crate::relief::noise::fractal;
use crate::relief::terrain::{
    PartialReliefSettings, SynthesizedTerrain, TerrainRiverSettings, TerrainSynthesisInput, synthesize_terrain, unsupported_geography_parts,
};
use crate::relief::water::{WaterColourInput, land_distance_field, water_colour_level};
use crate::relief::weather::weather_block;
use crate::supply::{SupplyRequest, plan_supply_rebuild};

/// Land provinces per state when the request names none.
const DEFAULT_PROVINCES_PER_STATE: f64 = 6.0;
/// Manpower per land province when the request names none.
const DEFAULT_MANPOWER_PER_PROVINCE: f64 = 1_000.0;
/// Water colour reaches this far from land (`land_distance_field`'s limit).
const WATER_DISTANCE_LIMIT: u8 = 255;
/// The shallow ring of a new coast on a map of the base game's width: full to the first distance,
/// gone at the second. Around the base game's own small islands in open sea the light water holds to
/// about 8 pixels and is back at the colour of the open sea by about 16; the ring here falls slower,
/// because added islands are larger than those.
const SHELF_FULL_PX: f64 = 6.0;
const SHELF_END_PX: f64 = 28.0;
const VANILLA_MAP_WIDTH: f64 = 5632.0;
/// Deepest the island's sea shelf may lower the existing sea (heights stay water, below 95).
const SHELF_CEILING: u8 = 94;

/// One file of the plan.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedFile {
    pub relative_path: String,
    pub before_sha256: Option<String>,
    pub content: Vec<u8>,
    pub media_type: &'static str,
}

/// The plan and its report.
#[derive(Debug)]
pub struct LandmassPlan {
    pub files: Vec<PlannedFile>,
    pub summary: Value,
    pub warnings: Vec<Value>,
    /// Map pixels the plan changes (for the caller's changed-bounds check).
    pub bounds: PixelBounds,
    /// Pixels of provinces.bmp whose province the plan changes.
    pub changed_pixels: usize,
}

/// The planned bytes of each path, so later steps read what earlier steps wrote.
struct Files<'a> {
    index: &'a MapIndex,
    planned: BTreeMap<String, PlannedFile>,
}

impl<'a> Files<'a> {
    fn current(&self, relative: &str) -> Option<Vec<u8>> {
        if let Some(file) = self.planned.get(relative) {
            return Some(file.content.clone());
        }
        self.index.active_file(relative).map(|i| self.index.file(i).bytes.clone())
    }

    fn require(&self, relative: &str) -> Result<Vec<u8>, MapError> {
        self.current(relative)
            .ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("The map has no {relative}; add_landmass edits it"), json!({ "path": relative })))
    }

    /// Records new bytes. The stale-source hash is of the mod's own file when there is one; a file
    /// only a lower layer (the base game) has is new to the mod.
    fn put(&mut self, relative: &str, content: Vec<u8>, media_type: &'static str) {
        let before = self.planned.get(relative).map(|p| p.before_sha256.clone()).unwrap_or_else(|| {
            self.index
                .active_file(relative)
                .filter(|&i| self.index.file(i).root_kind == hoi4_core::files::RootKind::Mod)
                .map(|i| self.index.file(i).sha256.clone())
        });
        self.planned.insert(relative.to_string(), PlannedFile { relative_path: relative.to_string(), before_sha256: before, content, media_type });
    }
}

fn map_path(index: &MapIndex, name: &str) -> String {
    format!("{}/{name}", index.roots.map.first().map_or("map", String::as_str))
}

/// The selector of `default.map` (or its default), under the map root.
fn selected(index: &MapIndex, key: &str, fallback: &str) -> Result<String, MapError> {
    Ok(map_path(index, &index.selector(key, fallback)?))
}

/// Parts of the geography the island cannot use: the synthesis' own list, and the features of a
/// whole world (seas, regions, straits, sites, roads, places) that an island does not declare.
fn unrepresentable(raw: &Value, geography: &ResolvedGeography) -> Vec<String> {
    let mut parts = unsupported_geography_parts(geography);
    for key in ["seas", "regions", "straits", "sites", "roads", "places"] {
        let count = raw.get(key).and_then(Value::as_array).map_or(0, Vec::len);
        if count > 0 {
            parts.push(format!("{count} {key}"));
        }
    }
    parts
}

pub fn plan_add_landmass(index: &MapIndex, raw_geography: &Value, request: &AddLandmass, mask_bytes: &[u8]) -> Result<LandmassPlan, MapError> {
    let raster = index.raster.as_ref().ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", "The map has no readable provinces.bmp", json!({})))?;
    let (width, height) = (raster.width() as usize, raster.height() as usize);
    let (w32, h32) = (width as u32, height as u32);
    let parts = unrepresentable(raw_geography, &request.geography);
    if !parts.is_empty() {
        return Err(refuse(
            "MAP_LANDMASS_UNREPRESENTABLE",
            format!(
                "An island's geography cannot use {}; give only its land (or a mask image), ranges, passes, volcanoes, plateaus, rivers and lakes",
                parts.join(", ")
            ),
            json!({ "unrepresentable": parts }),
        ));
    }
    let context = build_world_context(index)?;
    check_references(index, request, &context)?;

    // 1. The island's surface and the checks against the map.
    let mut kind = island_kind(request, mask_bytes, width, height)?;
    let (facts, settled_ids) = settle_against_map(&mut kind, index, request.absorb_covered_sea_provinces)?;
    let absorbed: BTreeSet<i64> = facts.absorbed_sea.iter().copied().collect();
    let mut warnings: Vec<Value> = Vec::new();
    check_absorbed(index, &absorbed, &mut warnings)?;
    // The sea pieces the island moves must not split a strategic region; checked before the
    // relief is synthesised, and again once the coast repair has run.
    {
        let mut early: BTreeMap<i64, PixelBounds> = BTreeMap::new();
        for &(p, from, to) in &facts.moved {
            for id in [from, to] {
                let (x, y) = ((p % width) as u32, (p / width) as u32);
                let start = raster.geometry(id).map_or(PixelBounds { min_x: x, min_y: y, max_x: x, max_y: y }, |g| PixelBounds {
                    min_x: g.min_x,
                    min_y: g.min_y,
                    max_x: g.max_x,
                    max_y: g.max_y,
                });
                let entry = early.entry(id).or_insert(start);
                *entry = PixelBounds { min_x: entry.min_x.min(x), min_y: entry.min_y.min(y), max_x: entry.max_x.max(x), max_y: entry.max_y.max(y) };
            }
        }
        // The island's pixels belong to new provinces, which no existing region holds.
        let without_island: Vec<i32> = settled_ids.iter().zip(&kind).map(|(&id, &k)| if k == SEA { id } else { -1 }).collect();
        for &id in &absorbed {
            if let Some(g) = raster.geometry(id) {
                early.insert(id, PixelBounds { min_x: g.min_x, min_y: g.min_y, max_x: g.max_x, max_y: g.max_y });
            }
        }
        check_region_connectivity(index, &raster.inner.province_ids, &without_island, &early, &absorbed, width, height)?;
    }

    // 2. Relief on the map's own frame, so its scale matches the rest of the map.
    let terrain = synthesize_terrain(&TerrainSynthesisInput {
        geography: &request.geography,
        width,
        height,
        seed: request.seed as f64,
        kind: &kind,
        relief: request.relief.as_ref().map(|r| PartialReliefSettings { scale: r.scale, detail: r.detail }),
        rivers: request.rivers.as_ref().map(|r| TerrainRiverSettings { density: r.density, count: r.count }),
        rainfall: None,
        adjust_height: None,
        painted: None,
    })?;
    for note in &terrain.notes {
        let value = serde_json::to_value(note).unwrap_or(Value::Null);
        if value.get("severity").and_then(Value::as_str) == Some("error") {
            return Err(MapError::new(&note.code, note.message.clone(), note.details.clone().unwrap_or(json!({}))));
        }
        warnings.push(value);
    }

    // 3. Provinces.
    let land_province_pixels = request.provinces.as_ref().and_then(|p| p.land_province_pixels);
    let partition = partition_island(index, &kind, &facts, &terrain.elevation, request.seed, land_province_pixels, &settled_ids)?;
    // Every existing sea province whose pixels change, with the bounds to scan it in; the pixels
    // the plan changes go into `bounds`.
    let mut bounds = facts.bounds.grown(EDGE_MARGIN / 2, w32, h32);
    let mut affected: BTreeMap<i64, PixelBounds> = BTreeMap::new();
    let note_pixel = |affected: &mut BTreeMap<i64, PixelBounds>, id: i64, p: usize| {
        let (x, y) = ((p % width) as u32, (p / width) as u32);
        let start = raster.geometry(id).map_or(PixelBounds { min_x: x, min_y: y, max_x: x, max_y: y }, |g| PixelBounds {
            min_x: g.min_x,
            min_y: g.min_y,
            max_x: g.max_x,
            max_y: g.max_y,
        });
        let entry = affected.entry(id).or_insert(start);
        *entry = PixelBounds { min_x: entry.min_x.min(x), min_y: entry.min_y.min(y), max_x: entry.max_x.max(x), max_y: entry.max_y.max(y) };
    };
    let changed: Vec<usize> = facts.moved.iter().map(|&(p, _, _)| p).chain(partition.returned_to_sea.iter().copied()).collect();
    for &(p, from, to) in &facts.moved {
        note_pixel(&mut affected, from, p);
        note_pixel(&mut affected, to, p);
    }
    for &p in &partition.returned_to_sea {
        note_pixel(&mut affected, i64::from(raster.id_at(p)), p);
        note_pixel(&mut affected, i64::from(partition.ids[p]), p);
    }
    for &id in facts.taken.keys() {
        if let Some(g) = raster.geometry(id) {
            note_pixel(&mut affected, id, g.min_y as usize * width + g.min_x as usize);
        }
    }
    for &p in &changed {
        let (x, y) = ((p % width) as u32, (p / width) as u32);
        bounds = PixelBounds { min_x: bounds.min_x.min(x), min_y: bounds.min_y.min(y), max_x: bounds.max_x.max(x), max_y: bounds.max_y.max(y) };
    }
    check_region_connectivity(index, &settled_ids_before(index), &partition.ids, &affected, &absorbed, width, height)?;
    // A sea province the new coast touches without losing a pixel to it is coastal now: its flag
    // is checked with the others.
    for y in bounds.min_y as usize..=bounds.max_y as usize {
        for x in bounds.min_x as usize..=bounds.max_x as usize {
            let p = y * width + x;
            if partition.kind[p] != LAND {
                continue;
            }
            for q in [(x > 0).then(|| p - 1), (x + 1 < width).then_some(p + 1), (y > 0).then(|| p - width), (y + 1 < height).then_some(p + width)]
                .into_iter()
                .flatten()
            {
                let id = i64::from(partition.ids[q]);
                if !affected.contains_key(&id) && !absorbed.contains(&id) && index.definition(id).is_some_and(|d| d.kind == "sea") {
                    note_pixel(&mut affected, id, q);
                }
            }
        }
    }

    // 4. States and the region.
    let land: Vec<&NewProvince> = partition.provinces.iter().filter(|p| p.kind == LAND).collect();
    let states = plan_states(index, request, &partition)?;
    let region_id = index.regions.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    let members: Vec<i64> = partition.provinces.iter().map(|p| p.id).collect();

    // 5. Province terrain, terrain.bmp, trees, colour.
    let surface = &partition.kind;
    let slots: HashMap<i32, i32> = partition.provinces.iter().enumerate().map(|(i, p)| (p.id as i32, i as i32)).collect();
    let local: Vec<i32> = partition.ids.iter().map(|id| slots.get(id).copied().unwrap_or(-1)).collect();
    let mut kinds: Vec<u8> = partition.provinces.iter().map(|p| p.kind).collect();
    kinds.push(SEA);
    let sizes: Vec<f64> = partition.provinces.iter().map(|p| p.pixels as f64).collect();
    let sum_y: Vec<f64> = partition.provinces.iter().map(|p| p.sum_y as f64).collect();
    let arrays = ProvinceArrays { pixel: &local, kind: &kinds[..partition.provinces.len()], size: &sizes, sum_y: &sum_y };
    let moisture = island_moisture(request.seed, request.look.unwrap_or_default(), surface, bounds, width, height);
    let classified = classify_province_terrain(&ProvinceTerrainInput {
        width,
        height,
        provinces: arrays,
        surface_kind: surface,
        elevation: &terrain.elevation,
        moisture: &moisture,
        reference_terrain: None,
    });
    let mut province_terrain: Vec<Option<&str>> = classified.terrain.clone();
    let city_pixels = city_footprints(&partition, &states, &local, width, height);
    for state in &states {
        for &(province, _) in &state.victory_points {
            if let Some(i) = partition.provinces.iter().position(|p| p.id == province) {
                province_terrain[i] = Some("urban");
            }
        }
    }
    let merged_heights = merge_heights(index, &terrain, &partition, bounds, width)?;
    let visual =
        VisualTerrain { city_pixels: &city_pixels, surface_kind: surface, reference_terrain: None, province_pixel: &local, terrain: &province_terrain };
    // An island has no world edge: no rim, wall or sea band.
    let edge = EdgeSpec { mode: EdgeMode::None, band_px: 0.0, polar_px: 0.0, rim_px: 0.0, wall_terrain: None };
    let pass = terrain_pass(&TerrainPassInput {
        width,
        height,
        seed: request.seed as f64,
        surface_kind: surface,
        moisture: &moisture,
        heights: &merged_heights,
        provinces: arrays,
        visual,
        synthesized: Some(SynthesizedSnow { snow: &terrain.snow, painted_snow: &terrain.painted_snow }),
        context: context.terrain_context(),
        calibrated: true,
        permanent_snow: None,
        wall_mask: None,
        edge: &edge,
    });
    if let Some(note) = &pass.note {
        warnings.push(serde_json::to_value(note).unwrap_or(Value::Null));
    }

    let mut files = Files { index, planned: BTreeMap::new() };
    // provinces.bmp and definition.csv.
    let provinces_path = selected(index, "provinces", "provinces.bmp")?;
    let mut bmp = EditableBmp::decode(&files.require(&provinces_path)?, &provinces_path, 24, w32, h32)?;
    for y in bounds.min_y..=bounds.max_y {
        for x in bounds.min_x..=bounds.max_x {
            let p = y as usize * width + x as usize;
            if let Some(i) = usize::try_from(local[p]).ok().filter(|&i| i < partition.provinces.len()) {
                bmp.set_rgb(x, y, partition.provinces[i].rgb);
            }
        }
    }
    for &p in &changed {
        let id = i64::from(partition.ids[p]);
        let colour = index
            .definition(id)
            .map(|d| [d.color.r, d.color.g, d.color.b])
            .ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("sea province {id} has no definition"), json!({})))?;
        bmp.set_rgb((p % width) as u32, (p / width) as u32, colour);
    }
    files.put(&provinces_path, bmp.into_bytes(), "image/bmp");
    let coastal = coastal_flags(index, &partition, width, height, &affected);
    let continent = continent_of(index, request, &partition)?;
    let definition_path = selected(index, "definitions", "definition.csv")?;
    let definitions = files.require(&definition_path)?;
    // An absorbed sea province's own row becomes a land row; every other island province is a new row.
    let mut definitions = set_coastal(&definitions, &coastal.sea)?;
    for (i, p) in partition.provinces.iter().enumerate().filter(|(_, p)| partition.absorbed.contains(&p.id)) {
        definitions = set_land_row(&definitions, p.id, coastal.new_land.contains(&p.id), province_terrain[i].unwrap_or("plains"), continent)?;
    }
    let rows: Vec<String> = partition
        .provinces
        .iter()
        .enumerate()
        .filter(|(_, p)| !partition.absorbed.contains(&p.id))
        .map(|(i, p)| {
            let [r, g, b] = p.rgb;
            if p.kind == LAKE {
                format!("{};{r};{g};{b};lake;false;lakes;0", p.id)
            } else {
                format!("{};{r};{g};{b};land;{};{};{continent}", p.id, coastal.new_land.contains(&p.id), province_terrain[i].unwrap_or("plains"))
            }
        })
        .collect();
    files.put(&definition_path, append_lines(&definitions, &rows), "text/csv");

    // heightmap, rivers, terrain, trees, normals, colour maps, cities.
    write_index_bitmap(&mut files, &selected(index, "heightmap", "heightmap.bmp")?, w32, h32, bounds, |p, _| Some(merged_heights[p]))?;
    write_index_bitmap(&mut files, &selected(index, "rivers", "rivers.bmp")?, w32, h32, bounds, |p, _| match surface[p] {
        LAND => Some(terrain.river_bitmap[p]),
        LAKE => Some(254),
        _ if partition.returned_to_sea.binary_search(&p).is_ok() => Some(254),
        _ => None,
    })?;
    write_index_bitmap(&mut files, &selected(index, "terrain", "terrain.bmp")?, w32, h32, bounds, |p, _| (surface[p] != SEA).then(|| pass.terrain_pixels[p]))?;
    write_trees(&mut files, index, request, &moisture, &visual, surface, width, height)?;
    write_normals(&mut files, index, &terrain, surface, &partition, bounds, width, height)?;
    write_colour_maps(&mut files, index, request, &pass, &moisture, &merged_heights, &city_pixels, &partition, bounds, width, height)?;
    let cities_path = selected(index, "cities", "cities.bmp")?;
    if files.current(&cities_path).is_some() {
        write_index_bitmap(&mut files, &cities_path, w32, h32, bounds, |p, _| (city_pixels[p] == 15).then_some(15))?;
    }

    // States and the region.
    let states_root = index.roots.states.first().map_or("history/states", String::as_str).to_string();
    for (n, state) in states.iter().enumerate() {
        let name = request.states.names.get(n).cloned().unwrap_or_else(|| format!("STATE_{}", state.id));
        let path = format!("{states_root}/{}-{}.txt", state.id, slug(&name, "State"));
        files.put(&path, state_text(state, "\n")?.into_bytes(), "text/plain");
    }
    let weather = region_weather(index, request, &partition, &province_terrain, &classified.snow_provinces, height)?;
    let region_name = request.region.name.clone().unwrap_or_else(|| format!("Region {region_id}"));
    let region_path = format!("{}/{region_id}-{}.txt", map_path(index, "strategicregions"), slug(&region_name, "Region"));
    files.put(&region_path, region_text(region_id, &members, &weather, "\n").into_bytes(), "text/plain");
    // The old regions of absorbed sea provinces lose them.
    for region in index.regions.iter().filter(|r| r.provinces.iter().any(|p| absorbed.contains(p))) {
        let path =
            index.files.iter().find(|f| f.display_path == region.path || f.relative_path == region.path).map(|f| f.relative_path.clone()).ok_or_else(|| {
                refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("The file of strategic region {} is not in the scan", region.id), json!({ "path": region.path }))
            })?;
        let ids: Vec<i64> = region.provinces.iter().copied().filter(|p| absorbed.contains(p)).collect();
        let bytes = files.require(&path)?;
        files.put(&path, remove_region_provinces(&bytes, &path, &ids)?, "text/plain");
    }

    // Crossings.
    if !request.crossings.is_empty() {
        let path = selected(index, "adjacencies", "adjacencies.csv")?;
        let mut rows = Vec::new();
        for crossing in &request.crossings {
            let p = crossing.from_y as usize * width + crossing.from_x as usize;
            let from = (crossing.from_x < w32 && crossing.from_y < h32 && surface.get(p) == Some(&LAND)).then(|| partition.ids[p]).ok_or_else(|| {
                refuse(
                    "MAP_LANDMASS_UNKNOWN_REFERENCE",
                    format!("Crossing start {},{} is not on the island's land", crossing.from_x, crossing.from_y),
                    json!({ "x": crossing.from_x, "y": crossing.from_y }),
                )
            })?;
            rows.push(format!("{from};{};sea;{};-1;-1;-1;-1;{};", crossing.to_province, crossing.through_province, crossing.rule.clone().unwrap_or_default()));
        }
        let bytes = files.require(&path)?;
        files.put(&path, insert_before_marker(&bytes, "-1;", &rows), "text/csv");
    }

    // Positions and supply against the map as planned so far.
    let planned_index = index_with(index, &files.planned)?;
    let new_states: Vec<i64> = states.iter().map(|s| s.id).collect();
    let positions = plan_map_positions(
        &planned_index,
        &PositionsRequest {
            positions: None,
            state_ids: Some(new_states.clone()),
            province_ids: Some(members.clone()),
            region_ids: Some(vec![region_id]),
            mode: None,
        },
    )?;
    put_derived(&mut files, positions);
    let repaired = repair_positions(index, &files, &affected, &changed, &absorbed, width)?;
    put_derived(&mut files, repaired);
    if let Some(supply) = &request.supply
        && (supply.nodes || supply.railways)
    {
        let derived = plan_supply_rebuild(
            &index_with(index, &files.planned)?,
            &SupplyRequest {
                state_ids: Some(&new_states),
                mode: None,
                railway_level: supply.railway_level,
                capital_railway_level: None,
                rail_cost: None,
                trunk_railway_level: None,
            },
        )?;
        put_derived(&mut files, derived);
    }
    check_region_shape(&partition, region_id)?;

    let summary = json!({
        "provinces": { "land": land.len(), "lakes": partition.provinces.len() - land.len(), "firstId": partition.provinces.first().map(|p| p.id), "lastId": partition.provinces.last().map(|p| p.id) },
        "states": new_states,
        "stateCapitals": states.iter().map(|s| json!({ "state": s.id, "capital": s.provinces[0], "victoryPoints": !s.victory_points.is_empty() })).collect::<Vec<_>>(),
        "strategicRegion": region_id,
        "seaProvincesShrunk": facts.taken.keys().filter(|id| !absorbed.contains(id)).collect::<Vec<_>>(),
        "seaProvincesAbsorbed": facts.absorbed_sea,
        "seaCoastalFlagsChanged": coastal.sea,
        "seaPixelsMovedBetweenProvinces": facts.moved.len(),
        "coastPixelsReturnedToSea": partition.returned_to_sea.len(),
        "seaSliversAbsorbed": facts.absorbed,
        "landPixels": facts.land_pixels,
        "lakePixels": facts.lake_pixels,
        "bounds": [bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y],
        "relief": terrain.relief,
        "rivers": terrain.river_statistics,
    });
    let changed_pixels = partition.provinces.iter().map(|p| p.pixels).sum::<usize>() + changed.len();
    Ok(LandmassPlan { files: files.planned.into_values().collect(), summary, warnings, bounds, changed_pixels })
}

/// Sea provinces the island absorbs may not be used as sea by any map record, and their old
/// strategic region may not be left empty. Script and unit-history references (fleets, naval
/// bases in scripts, scripted provinces) are the caller's to check: they lie outside the map files.
fn check_absorbed(index: &MapIndex, absorbed: &BTreeSet<i64>, warnings: &mut Vec<Value>) -> Result<(), MapError> {
    if absorbed.is_empty() {
        return Ok(());
    }
    // A province name (`PROV<id>`) written for the sea now names land; the write still happens.
    // Localisation keys are indexed as `language:key`.
    let named: BTreeSet<i64> = index
        .localisation_keys
        .iter()
        .filter_map(|key| key.split_once(':').and_then(|(_, key)| key.strip_prefix("PROV")).and_then(|id| id.parse::<i64>().ok()))
        .filter(|id| absorbed.contains(id))
        .collect();
    for id in &named {
        warnings.push(json!({
            "code": "MAP_LANDMASS_ABSORBED_NAME",
            "severity": "warning",
            "message": format!("Absorbed sea province {id} keeps its localised name PROV{id}, written for the sea; rename it for the land if it should read differently"),
            "details": { "province": id },
        }));
    }
    let named = |value: f64| crate::model::as_id(value).is_some_and(|id| absorbed.contains(&id));
    let mut references: Vec<Value> = Vec::new();
    for record in &index.adjacencies {
        for (role, value) in [("from", record.from), ("to", record.to), ("through", record.through)] {
            if named(value) {
                references.push(json!({ "province": value as i64, "kind": "adjacency", "role": role, "row": record.index, "type": record.kind }));
            }
        }
    }
    for record in &index.supply_nodes {
        if absorbed.contains(&record.province_id) {
            references.push(json!({ "province": record.province_id, "kind": "supply_node", "line": record.line }));
        }
    }
    for record in &index.railways {
        for id in record.provinces.iter().filter(|id| absorbed.contains(id)) {
            references.push(json!({ "province": id, "kind": "railway", "line": record.line }));
        }
    }
    for record in &index.building_positions {
        if named(record.adjacent_sea_province) {
            references.push(json!({
                "province": record.adjacent_sea_province as i64,
                "kind": "building_position",
                "building": record.building,
                "state": record.state_id,
                "line": record.line,
            }));
        }
    }
    for state in &index.states {
        for id in state.provinces.iter().filter(|id| absorbed.contains(id)) {
            references.push(json!({ "province": id, "kind": "state", "state": state.id }));
        }
    }
    // default.map lists the sea provinces where the oceans start (and the lakes): a listed province
    // must stay water.
    if let Some(file) = index.default_map_file.map(|f| index.file(f)) {
        let listed = crate::parse::script::with_script(&file.bytes, &file.display_path, |script| {
            let mut out: Vec<(String, i64)> = Vec::new();
            for key in ["sea_starts", "lakes"] {
                for assignment in crate::parse::script::assignments(script.root(), key) {
                    if let hoi4_engine::symbol_index::reader::Value::Block(block) = &assignment.value {
                        for value in crate::parse::script::scalar_list(Some(block)) {
                            if let Ok(id) = value.parse::<i64>() {
                                out.push((key.to_string(), id));
                            }
                        }
                    }
                }
            }
            out
        });
        for (key, id) in listed.into_iter().filter(|(_, id)| absorbed.contains(id)) {
            references.push(json!({ "province": id, "kind": "default_map", "list": key, "path": file.display_path }));
        }
    }
    if !references.is_empty() {
        let listed: BTreeSet<i64> = references.iter().filter_map(|r| r["province"].as_i64()).collect();
        return Err(refuse(
            "MAP_LANDMASS_SEA_REFERENCED",
            format!(
                "Sea province(s) {} that the island would absorb are used as sea ({} reference(s): adjacencies, supply nodes, railways, naval building positions or states); remove those references or move the island",
                listed.iter().map(i64::to_string).collect::<Vec<_>>().join(", "),
                references.len()
            ),
            json!({ "references": references }),
        ));
    }
    for region in &index.regions {
        if region.provinces.iter().any(|p| absorbed.contains(p)) && region.provinces.iter().all(|p| absorbed.contains(p)) {
            return Err(refuse(
                "MAP_LANDMASS_REGION_EMPTY",
                format!("Absorbing its sea provinces would leave strategic region {} without provinces; move or reshape the island", region.id),
                json!({ "region": region.id, "provinces": region.provinces }),
            ));
        }
    }
    Ok(())
}

fn check_references(index: &MapIndex, request: &AddLandmass, context: &crate::relief::context::WorldContext) -> Result<(), MapError> {
    if let Some(owner) = &request.states.owner
        && !declared_country_tags(index).contains(owner)
    {
        return Err(refuse(
            "MAP_LANDMASS_UNKNOWN_REFERENCE",
            format!("Country tag {owner} is not declared in common/country_tags; create the country first"),
            json!({ "owner": owner }),
        ));
    }
    if let (Some(category), Some(known)) = (&request.states.category, &context.state_categories)
        && !known.iter().any(|c| c == category)
    {
        return Err(refuse(
            "MAP_LANDMASS_UNKNOWN_REFERENCE",
            format!("State category {category} is not defined in common/state_category"),
            json!({ "category": category, "known": known }),
        ));
    }
    if let Some(region) = request.region.weather_from_region
        && !index.has_region(region)
    {
        return Err(refuse("MAP_LANDMASS_UNKNOWN_REFERENCE", format!("Strategic region {region} does not exist"), json!({ "region": region })));
    }
    for crossing in &request.crossings {
        for (id, want) in [(crossing.to_province, "land"), (crossing.through_province, "sea")] {
            if index.definition(id).is_none_or(|d| d.kind != want) {
                return Err(refuse(
                    "MAP_LANDMASS_UNKNOWN_REFERENCE",
                    format!("Crossing province {id} is not an existing {want} province"),
                    json!({ "province": id, "expected": want }),
                ));
            }
        }
    }
    Ok(())
}

/// Every country tag an active `common/country_tags/*.txt` declares, a generated world's own tag
/// file and dynamic tags included: any of them may own a state.
fn declared_country_tags(index: &MapIndex) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    for file in index.active.iter().map(|&i| index.file(i)) {
        let name = crate::model::normalized_path(&file.relative_path);
        let Some(rest) = name.strip_prefix("common/country_tags/") else { continue };
        if rest.contains('/') || !rest.ends_with(".txt") {
            continue;
        }
        crate::parse::script::with_script(&file.bytes, &file.display_path, |script| {
            for entry in script.root().assignments() {
                let key = entry.key.value.as_ref();
                let valid = key.len() == 3
                    && key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
                if valid && matches!(entry.value, hoi4_engine::symbol_index::reader::Value::Scalar(_)) {
                    tags.insert(key.to_string());
                }
            }
        });
    }
    tags
}

/// A state group under a third of the median group's land is merged into the neighbouring group it
/// shares the most province borders with, smallest first, so the coast gets no sliver states. A
/// group with no neighbour stays.
fn merge_small_state_groups(groups: &mut Vec<Vec<usize>>, partition: &Partition) {
    let pixels = |g: &Vec<usize>| g.iter().map(|&i| partition.provinces[i].pixels).sum::<usize>();
    if groups.len() < 2 {
        return;
    }
    let mut sizes: Vec<usize> = groups.iter().map(&pixels).collect();
    sizes.sort_unstable();
    let minimum = sizes[sizes.len() / 2] / 3;
    loop {
        let Some(small) = (0..groups.len()).filter(|&g| pixels(&groups[g]) < minimum).min_by_key(|&g| (pixels(&groups[g]), g)) else { return };
        let mut shared: BTreeMap<usize, usize> = BTreeMap::new();
        for &i in &groups[small] {
            for &j in &partition.land_neighbours[i] {
                if let Some(other) = (0..groups.len()).find(|&g| g != small && groups[g].contains(&j)) {
                    *shared.entry(other).or_default() += 1;
                }
            }
        }
        let Some((&receiver, _)) = shared.iter().max_by_key(|(g, count)| (**count, std::cmp::Reverse(**g))) else {
            return;
        };
        let moved = groups.remove(small);
        let receiver = if receiver > small { receiver - 1 } else { receiver };
        groups[receiver].extend(moved);
    }
}

/// The new states: land provinces grown into clusters (`growClusters`), each capital its largest
/// province, ids from the map's highest state id up.
fn plan_states(index: &MapIndex, request: &AddLandmass, partition: &Partition) -> Result<Vec<StateDraft>, MapError> {
    let land: Vec<usize> = (0..partition.provinces.len()).filter(|&i| partition.provinces[i].kind == LAND).collect();
    let per_state = request.states.provinces_per_state.unwrap_or(DEFAULT_PROVINCES_PER_STATE);
    if !(per_state.is_finite() && per_state >= 1.0) {
        return Err(refuse("MAP_LANDMASS_UNREPRESENTABLE", format!("provincesPerState must be at least 1, not {per_state}"), json!({})));
    }
    let members: Vec<i64> = land.iter().map(|&i| i as i64).collect();
    let mut random = Random::new(request.seed as f64 + 4111.0);
    let clusters = grow_clusters(&members, |i| partition.land_neighbours[i as usize].iter().map(|&j| j as i64).collect(), per_state, &mut random, |_| 1.0);
    let mut by_cluster: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (member, cluster) in clusters {
        by_cluster.entry(cluster).or_default().push(member as usize);
    }
    let mut groups: Vec<Vec<usize>> = by_cluster.into_values().collect();
    merge_small_state_groups(&mut groups, partition);
    groups.sort_by_key(|g| g.iter().copied().min().unwrap_or(0));
    let first_state = index.state_ids().max().unwrap_or(0) + 1;
    let total_land: f64 = land.iter().map(|&i| partition.provinces[i].pixels as f64).sum();
    let manpower = request.states.manpower.unwrap_or(DEFAULT_MANPOWER_PER_PROVINCE * land.len() as f64);
    let buildings = request.states.buildings.clone().unwrap_or_else(|| BTreeMap::from([("infrastructure".to_string(), 1.0)]));
    let mut states = Vec::new();
    for (n, mut group) in groups.into_iter().enumerate() {
        group.sort_by(|&a, &b| partition.provinces[b].pixels.cmp(&partition.provinces[a].pixels).then(a.cmp(&b)));
        let pixels: f64 = group.iter().map(|&i| partition.provinces[i].pixels as f64).sum();
        let capital = partition.provinces[group[0]].id;
        states.push(StateDraft {
            id: first_state + n as i64,
            provinces: group.iter().map(|&i| partition.provinces[i].id).collect(),
            owner: request.states.owner.clone(),
            manpower: (manpower * pixels / total_land).round().max(1.0),
            category: request.states.category.clone().unwrap_or_else(|| "rural".to_string()),
            buildings: buildings.clone(),
            victory_points: request.states.capital_victory_points.map(|v| vec![(capital, v)]).unwrap_or_default(),
        });
    }
    Ok(states)
}

/// Urban footprints around victory points (`generateWorld`'s city pixels).
fn city_footprints(partition: &Partition, states: &[StateDraft], local: &[i32], width: usize, height: usize) -> Vec<u8> {
    let mut city = vec![0u8; width * height];
    for state in states {
        for &(province, value) in &state.victory_points {
            let Some(i) = partition.provinces.iter().position(|p| p.id == province) else { continue };
            let (cx, cy) = partition.provinces[i].center();
            // The province pixel nearest its centre.
            let mut best: Option<(f64, usize)> = None;
            let radius = 64i64;
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let (x, y) = (cx.round() as i64 + dx, cy.round() as i64 + dy);
                    if x < 0 || y < 0 || x >= width as i64 || y >= height as i64 {
                        continue;
                    }
                    let p = y as usize * width + x as usize;
                    if local[p] == i as i32 {
                        let d = (x as f64 - cx).powi(2) + (y as f64 - cy).powi(2);
                        if best.is_none_or(|(bd, _)| d < bd) {
                            best = Some((d, p));
                        }
                    }
                }
            }
            let Some((_, pixel)) = best else { continue };
            let r: i64 = if value >= 20.0 {
                6
            } else if value >= 5.0 {
                4
            } else {
                2
            };
            let (px, py) = ((pixel % width) as i64, (pixel / width) as i64);
            for dy in -r..=r {
                for dx in -r..=r {
                    let (x, y) = (px + dx, py + dy);
                    if x < 0 || y < 0 || x >= width as i64 || y >= height as i64 || dx * dx + dy * dy > r * r {
                        continue;
                    }
                    let p = y as usize * width + x as usize;
                    if local[p] == i as i32 && partition.kind[p] == LAND {
                        city[p] = 15;
                    }
                }
            }
        }
    }
    city
}

/// The heightmap after the island: its land and lakes from the relief, the sea within the coast
/// ramp raised toward the relief's shelf (never above `SHELF_CEILING`, so it stays water), every
/// other pixel unchanged. Coast pixels the repair gave back to the sea take the shelf height.
fn merge_heights(index: &MapIndex, terrain: &SynthesizedTerrain, partition: &Partition, bounds: PixelBounds, width: usize) -> Result<Vec<u8>, MapError> {
    let path = selected(index, "heightmap", "heightmap.bmp")?;
    let file = index.active_file(&path).ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("The map has no {path}"), json!({})))?;
    let height = index.raster.as_ref().map_or(0, |r| r.height());
    let bmp = EditableBmp::decode(&index.file(file).bytes, &path, 8, width as u32, height)?;
    let mut merged = vec![0u8; width * height as usize];
    for y in 0..height {
        for x in 0..width as u32 {
            merged[y as usize * width + x as usize] = bmp.index_at(x, y);
        }
    }
    for y in bounds.min_y as usize..=bounds.max_y as usize {
        for x in bounds.min_x as usize..=bounds.max_x as usize {
            let p = y * width + x;
            if partition.kind[p] != SEA {
                merged[p] = terrain.heights[p];
            } else if terrain.heights[p] > merged[p] {
                merged[p] = terrain.heights[p].min(SHELF_CEILING);
            }
        }
    }
    Ok(merged)
}

/// The island's own moisture. The world's noise is hundreds of pixels wide, so a small island took
/// one value from it and a whole temperate island could classify as desert (#412). The noise here
/// follows the island's size and is stretched over its land: only the `arid` look reaches below
/// the desert level of `classify_province_terrain` (0.42).
fn island_moisture(seed: i64, look: WorldLook, surface: &[u8], bounds: PixelBounds, width: usize, height: usize) -> Vec<f32> {
    let extent = (bounds.max_x - bounds.min_x).max(bounds.max_y - bounds.min_y);
    let wavelength = (f64::from(extent) / 2.5).max(16.0);
    let columns = || bounds.min_x as usize..=bounds.max_x as usize;
    let pixels = || (bounds.min_y as usize..=bounds.max_y as usize).flat_map(move |y| columns().map(move |x| (x, y)));
    let mut moisture = vec![0f32; width * height];
    let (mut low, mut high) = (f32::MAX, f32::MIN);
    for (x, y) in pixels() {
        let p = y * width + x;
        moisture[p] = fractal(seed as f64 + 7919.0, x as f64, y as f64, wavelength, 4) as f32;
        if surface[p] == LAND {
            low = low.min(moisture[p]);
            high = high.max(moisture[p]);
        }
    }
    let floor = if look == WorldLook::Arid { 0.18 } else { 0.43 };
    for (x, y) in pixels() {
        let p = y * width + x;
        moisture[p] = floor + 0.2 * ((moisture[p] - low) / (high - low).max(f32::EPSILON)).clamp(0.0, 1.0);
    }
    moisture
}

fn write_index_bitmap(
    files: &mut Files,
    path: &str,
    width: u32,
    height: u32,
    bounds: PixelBounds,
    value: impl Fn(usize, u8) -> Option<u8>,
) -> Result<(), MapError> {
    let mut bmp = EditableBmp::decode(&files.require(path)?, path, 8, width, height)?;
    let mut unknown: BTreeSet<u8> = BTreeSet::new();
    for y in bounds.min_y..=bounds.max_y {
        for x in bounds.min_x..=bounds.max_x {
            let p = y as usize * width as usize + x as usize;
            let current = bmp.index_at(x, y);
            if let Some(next) = value(p, current) {
                if !bmp.has_palette_index(next) {
                    unknown.insert(next);
                    continue;
                }
                bmp.set_index(x, y, next);
            }
        }
    }
    if !unknown.is_empty() {
        return Err(refuse(
            "MAP_LANDMASS_SOURCE_UNSAFE",
            format!("{path} has no palette entry for index {}", unknown.iter().map(u8::to_string).collect::<Vec<_>>().join(", ")),
            json!({ "path": path, "indices": unknown.iter().collect::<Vec<_>>() }),
        ));
    }
    files.put(path, bmp.into_bytes(), "image/bmp");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_trees(
    files: &mut Files,
    index: &MapIndex,
    request: &AddLandmass,
    moisture: &[f32],
    visual: &VisualTerrain,
    surface: &[u8],
    width: usize,
    height: usize,
) -> Result<(), MapError> {
    let path = selected(index, "tree_definition", "trees.bmp")?;
    let Some(bytes) = files.current(&path) else { return Ok(()) };
    let trees = trees_pass(width, height, request.seed as f64, moisture, visual);
    let existing = crate::parse::bmp::BmpImage::decode(&bytes)?;
    if existing.width as usize != trees.width || existing.height as usize != trees.height {
        return Err(refuse(
            "MAP_LANDMASS_SOURCE_UNSAFE",
            format!(
                "{path} is {}x{}; add_landmass draws trees only at 75/256 of the map ({}x{}), the base game's ratio",
                existing.width, existing.height, trees.width, trees.height
            ),
            json!({ "path": path }),
        ));
    }
    let mut bmp = EditableBmp::decode(&bytes, &path, 8, trees.width as u32, trees.height as u32)?;
    for ty in 0..trees.height {
        for tx in 0..trees.width {
            let source = ((ty as f64 * height as f64) / trees.height as f64).floor() as usize * width
                + ((tx as f64 * width as f64) / trees.width as f64).floor() as usize;
            if surface[source] == LAND {
                bmp.set_index(tx as u32, ty as u32, trees.pixels[ty * trees.width + tx]);
            }
        }
    }
    files.put(&path, bmp.into_bytes(), "image/bmp");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_normals(
    files: &mut Files,
    index: &MapIndex,
    terrain: &SynthesizedTerrain,
    surface: &[u8],
    partition: &Partition,
    bounds: PixelBounds,
    width: usize,
    height: usize,
) -> Result<(), MapError> {
    let path = map_path(index, "world_normal.bmp");
    let Some(bytes) = files.current(&path) else { return Ok(()) };
    let (hw, hh) = (width / 2, height / 2);
    let mut bmp = EditableBmp::decode(&bytes, &path, 24, hw as u32, hh as u32)?;
    let _ = partition;
    for y in (bounds.min_y as usize / 2)..=(bounds.max_y as usize / 2).min(hh - 1) {
        for x in (bounds.min_x as usize / 2)..=(bounds.max_x as usize / 2).min(hw - 1) {
            let island = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().any(|&(dx, dy)| surface[(2 * y + dy) * width + 2 * x + dx] != SEA);
            if island {
                let at = (y * hw + x) * 3;
                bmp.set_rgb(x as u32, y as u32, [terrain.normals[at], terrain.normals[at + 1], terrain.normals[at + 2]]);
            }
        }
    }
    files.put(&path, bmp.into_bytes(), "image/bmp");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_colour_maps(
    files: &mut Files,
    index: &MapIndex,
    request: &AddLandmass,
    pass: &crate::relief::classify::TerrainPass,
    moisture: &[f32],
    heights: &[u8],
    city_pixels: &[u8],
    partition: &Partition,
    bounds: PixelBounds,
    width: usize,
    height: usize,
) -> Result<(), MapError> {
    let (hw, hh) = (width / 2, height / 2);
    // Land colour: the island's half-resolution pixels from the calibrated colour map.
    let path = map_path(index, "terrain/colormap_rgb_cityemissivemask_a.dds");
    if let (Some(bytes), Some(classes)) = (files.current(&path), pass.colour_classes.as_ref()) {
        let mut dds = EditableDds::decode(&bytes, &path, hw as u32, hh as u32)?;
        let lights = crate::relief::classify::city_lights(city_pixels);
        let colour = calibrated_colour_map(&CalibratedColourMapInput {
            width,
            height,
            seed: request.seed as f64,
            classes,
            moisture,
            heights,
            lights: &lights,
            look: request.look.unwrap_or_default(),
            overrides: None,
        });
        for y in (bounds.min_y as usize / 2)..=(bounds.max_y as usize / 2).min(hh - 1) {
            for x in (bounds.min_x as usize / 2)..=(bounds.max_x as usize / 2).min(hw - 1) {
                if partition.kind[2 * y * width + 2 * x] == LAND {
                    let at = (y * hw + x) * 4;
                    dds.bgra[at..at + 4].copy_from_slice(&colour[at..at + 4]);
                }
            }
        }
        files.put(&path, dds.encode(), "image/vnd-ms.dds");
    }
    // Water colour: the shallow tint around the new coast, from the whole map's land.
    let mut whole = vec![SEA; width * height];
    for (p, &id) in partition.ids.iter().enumerate() {
        whole[p] = match index.definition(i64::from(id)).map(|d| d.kind.as_str()) {
            Some("land") => LAND,
            Some("lake") => LAKE,
            _ => match partition.kind[p] {
                LAND => LAND,
                LAKE => LAKE,
                _ => SEA,
            },
        };
    }
    let distance = land_distance_field(&whole, width, height, WATER_DISTANCE_LIMIT);
    let scale = (width as f64 / VANILLA_MAP_WIDTH).clamp(0.35, 1.5);
    let (full, end) = (SHELF_FULL_PX * scale, SHELF_END_PX * scale);
    let reach = bounds.grown(end.ceil() as u32, width as u32, height as u32);
    let island = IslandDistance::new(&partition.kind, width, reach);
    for level in 0..3u32 {
        let path = map_path(index, &format!("terrain/colormap_water_{level}.dds"));
        let Some(bytes) = files.current(&path) else { continue };
        let factor = 1usize << (level + 1);
        let (lw, lh) = (width / factor, height / factor);
        let mut dds = EditableDds::decode(&bytes, &path, lw as u32, lh as u32)?;
        let tint =
            water_colour_level(&WaterColourInput { width, height, kind: &whole, land_distance: &distance, seed: request.seed as f64, darken: None }, level);
        for y in (reach.min_y as usize / factor)..=(reach.max_y as usize / factor).min(lh - 1) {
            for x in (reach.min_x as usize / factor)..=(reach.max_x as usize / factor).min(lw - 1) {
                let weight = shelf_weight(island.at(x * factor, y * factor, end), full, end);
                if weight > 0.0 {
                    let at = (y * lw + x) * 4;
                    for (old, &new) in dds.bgra[at..at + 4].iter_mut().zip(&tint[at..at + 4]) {
                        *old = (f64::from(*old) + (f64::from(new) - f64::from(*old)) * weight).round() as u8;
                    }
                }
            }
        }
        files.put(&path, dds.encode(), "image/vnd-ms.dds");
    }
    Ok(())
}

/// True distances to the island inside `bounds`. The step counts of `land_distance_field` would
/// draw the ring as a diamond.
struct IslandDistance {
    bounds: PixelBounds,
    columns: usize,
    /// Rows to the nearest island pixel of the same column.
    vertical: Vec<f64>,
}

impl IslandDistance {
    fn new(kind: &[u8], width: usize, bounds: PixelBounds) -> IslandDistance {
        let columns = (bounds.max_x - bounds.min_x) as usize + 1;
        let rows = (bounds.max_y - bounds.min_y) as usize + 1;
        let mut vertical = vec![f64::INFINITY; columns * rows];
        for x in 0..columns {
            let mut sweep = |order: &mut dyn Iterator<Item = usize>| {
                let mut distance = f64::INFINITY;
                for y in order {
                    let pixel = (bounds.min_y as usize + y) * width + bounds.min_x as usize + x;
                    distance = if kind[pixel] == SEA { distance + 1.0 } else { 0.0 };
                    let cell = &mut vertical[y * columns + x];
                    *cell = cell.min(distance);
                }
            };
            sweep(&mut (0..rows));
            sweep(&mut (0..rows).rev());
        }
        IslandDistance { bounds, columns, vertical }
    }

    /// The distance of map pixel (`x`, `y`), or infinity outside the bounds or beyond `limit`.
    fn at(&self, x: usize, y: usize, limit: f64) -> f64 {
        let b = self.bounds;
        if x < b.min_x as usize || x > b.max_x as usize || y < b.min_y as usize || y > b.max_y as usize {
            return f64::INFINITY;
        }
        let (column, row) = (x - b.min_x as usize, y - b.min_y as usize);
        let reach = limit.ceil() as usize;
        (column.saturating_sub(reach)..=(column + reach).min(self.columns - 1))
            .map(|other| (other.abs_diff(column) as f64).hypot(self.vertical[row * self.columns + other]))
            .fold(f64::INFINITY, f64::min)
    }
}

/// How much of the shallow tint a texel takes at this distance from the island: all of it beside
/// the coast, then a smooth fall to none, so the sea floor around the island stays as it was.
fn shelf_weight(distance: f64, full: f64, end: f64) -> f64 {
    let t = ((end - distance) / (end - full)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn continent_of(index: &MapIndex, request: &AddLandmass, partition: &Partition) -> Result<i64, MapError> {
    if let Some(name) = &request.continent {
        let list = index.continents.as_ref().ok_or_else(|| refuse("MAP_LANDMASS_UNKNOWN_REFERENCE", "The map has no continent.txt", json!({})))?;
        return list.iter().position(|c| c == name).map(|i| i as i64 + 1).ok_or_else(|| {
            refuse("MAP_LANDMASS_UNKNOWN_REFERENCE", format!("Continent {name} is not in continent.txt"), json!({ "continent": name, "known": list }))
        });
    }
    // The continent of the nearest existing land province (by centre).
    let raster = index.raster.as_ref().ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", "no raster", json!({})))?;
    let (sx, sy, n) = partition.provinces.iter().fold((0.0, 0.0, 0.0), |(x, y, n), p| (x + p.sum_x as f64, y + p.sum_y as f64, n + p.pixels as f64));
    let (cx, cy) = (sx / n, sy / n);
    let mut best: Option<(f64, i64, i64)> = None;
    for definition in &index.definitions {
        if definition.kind != "land" || definition.continent <= 0 {
            continue;
        }
        let Some(g) = raster.geometry(definition.id) else { continue };
        let d = (g.sum_x as f64 / g.count as f64 - cx).powi(2) + (g.sum_y as f64 / g.count as f64 - cy).powi(2);
        if best.is_none_or(|(bd, bid, _)| d < bd || (d == bd && definition.id < bid)) {
            best = Some((d, definition.id, definition.continent));
        }
    }
    Ok(best.map_or(1, |(_, _, c)| c))
}

fn region_weather(
    index: &MapIndex,
    request: &AddLandmass,
    partition: &Partition,
    terrain: &[Option<&str>],
    snow_provinces: &[usize],
    height: usize,
) -> Result<String, MapError> {
    if let Some(region) = request.region.weather_from_region {
        return copied_weather(index, region);
    }
    let land: Vec<usize> = (0..partition.provinces.len()).filter(|&i| partition.provinces[i].kind == LAND).collect();
    let mean_latitude = land.iter().map(|&i| 1.0 - 2.0 * partition.provinces[i].center().1 / height as f64).sum::<f64>() / land.len() as f64;
    let desert = land.iter().filter(|&&i| terrain[i] == Some("desert")).count() * 2 > land.len();
    let snowy = land.iter().filter(|&&i| snow_provinces.contains(&i)).count() * 2 > land.len();
    let latitude = if snowy && mean_latitude.abs() < SNOW_REGION_LATITUDE { mean_latitude.signum() * SNOW_REGION_LATITUDE } else { mean_latitude };
    Ok(weather_block(latitude, desert))
}

/// The `weather = { ... }` block of an existing region, as its file writes it.
fn copied_weather(index: &MapIndex, region: i64) -> Result<String, MapError> {
    let record = index
        .regions
        .iter()
        .find(|r| r.id == region)
        .ok_or_else(|| refuse("MAP_LANDMASS_UNKNOWN_REFERENCE", format!("Strategic region {region} does not exist"), json!({})))?;
    let file = index.files.iter().find(|f| f.display_path == record.path || f.relative_path == record.path).ok_or_else(|| {
        refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("The file of strategic region {region} is not in the scan"), json!({ "path": record.path }))
    })?;
    let bytes = file.bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&file.bytes);
    let text = String::from_utf8_lossy(bytes);
    let unsafe_copy = || {
        refuse(
            "MAP_LANDMASS_SOURCE_UNSAFE",
            format!("The weather of strategic region {region} cannot be copied from {}", record.path),
            json!({ "region": region }),
        )
    };
    crate::parse::script::with_script(&file.bytes, &file.display_path, |script| {
        let root = script.root();
        let block = crate::parse::script::assignments(root, "strategic_region").next().and_then(|a| match &a.value {
            hoi4_engine::symbol_index::reader::Value::Block(b) => Some(b),
            hoi4_engine::symbol_index::reader::Value::Scalar(_) => None,
        });
        let weather = block.and_then(|b| crate::parse::script::assignments(b, "weather").next());
        let Some(weather) = weather else { return Err(unsafe_copy()) };
        let hoi4_engine::symbol_index::reader::Value::Block(value) = &weather.value else { return Err(unsafe_copy()) };
        let (start, end) = (weather.key.start as usize, value.end as usize);
        let slice = text.get(start..end).filter(|s| s.starts_with("weather")).ok_or_else(unsafe_copy)?;
        Ok(format!("\t{}", slice.replace("\r\n", "\n")))
    })
}

/// The region is one connected piece: every province borders another one of the island's
/// provinces, unless it is the only one (issue #223).
fn check_region_shape(partition: &Partition, region: i64) -> Result<(), MapError> {
    let n = partition.provinces.len();
    if n <= 1 {
        return Ok(());
    }
    let mut seen = vec![false; n];
    let mut queue = vec![0usize];
    seen[0] = true;
    // Lakes border land provinces through the raster; land neighbours cover land, and every lake
    // lies inside the land, so it borders at least one land province.
    while let Some(i) = queue.pop() {
        for &j in &partition.land_neighbours[i] {
            if !seen[j] {
                seen[j] = true;
                queue.push(j);
            }
        }
    }
    if let Some(lonely) = seen.iter().position(|s| !s) {
        return Err(refuse(
            "MAP_LANDMASS_UNREPRESENTABLE",
            format!("Strategic region {region} would not be one connected piece: province {} touches none of the others", partition.provinces[lonely].id),
            json!({ "region": region, "province": partition.provinces[lonely].id }),
        ));
    }
    Ok(())
}

/// The province ids before the plan.
fn settled_ids_before(index: &MapIndex) -> Vec<i32> {
    index.raster.as_ref().map_or_else(Vec::new, |r| r.inner.province_ids.clone())
}

/// No strategic region of an affected sea province may fall into more connected pieces than it
/// had, over four-neighbour pixel borders between its provinces (issue #223: a region shape the
/// game cannot load).
fn check_region_connectivity(
    index: &MapIndex,
    before: &[i32],
    after: &[i32],
    affected: &BTreeMap<i64, PixelBounds>,
    removed: &BTreeSet<i64>,
    width: usize,
    height: usize,
) -> Result<(), MapError> {
    let raster = index.raster.as_ref().ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", "no raster", json!({})))?;
    let mut regions: BTreeSet<i64> = BTreeSet::new();
    for region in &index.regions {
        if region.provinces.iter().any(|p| affected.contains_key(p)) {
            regions.insert(region.id);
        }
    }
    for region in index.regions.iter().filter(|r| regions.contains(&r.id)) {
        let members: BTreeSet<i64> = region.provinces.iter().copied().collect();
        // Provinces the island absorbs leave their region: it must hold together without them.
        let kept: BTreeSet<i64> = members.difference(removed).copied().collect();
        let mut scan: Option<PixelBounds> = None;
        for &id in &members {
            let mut grow = |b: PixelBounds| {
                scan = Some(match scan {
                    None => b,
                    Some(s) => {
                        PixelBounds { min_x: s.min_x.min(b.min_x), min_y: s.min_y.min(b.min_y), max_x: s.max_x.max(b.max_x), max_y: s.max_y.max(b.max_y) }
                    }
                });
            };
            if let Some(g) = raster.geometry(id) {
                grow(PixelBounds { min_x: g.min_x, min_y: g.min_y, max_x: g.max_x, max_y: g.max_y });
            }
            if let Some(&b) = affected.get(&id) {
                grow(b);
            }
        }
        let Some(scan) = scan else { continue };
        let pieces = |ids: &[i32], members: &BTreeSet<i64>| -> usize {
            let mut parent: BTreeMap<i64, i64> = BTreeMap::new();
            fn root(parent: &mut BTreeMap<i64, i64>, a: i64) -> i64 {
                let mut r = a;
                while let Some(&p) = parent.get(&r).filter(|&&p| p != r) {
                    r = p;
                }
                parent.insert(a, r);
                r
            }
            for y in scan.min_y as usize..=scan.max_y as usize {
                for x in scan.min_x as usize..=scan.max_x as usize {
                    let a = i64::from(ids[y * width + x]);
                    if !members.contains(&a) {
                        continue;
                    }
                    parent.entry(a).or_insert(a);
                    for q in [(x + 1 < width).then(|| y * width + x + 1), (y + 1 < height).then(|| (y + 1) * width + x)].into_iter().flatten() {
                        let b = i64::from(ids[q]);
                        if b != a && members.contains(&b) {
                            parent.entry(b).or_insert(b);
                            let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
                            if ra != rb {
                                parent.insert(ra.max(rb), ra.min(rb));
                            }
                        }
                    }
                }
            }
            let keys: Vec<i64> = parent.keys().copied().collect();
            keys.into_iter().map(|k| root(&mut parent, k)).collect::<BTreeSet<_>>().len()
        };
        let (was, now) = (pieces(before, &members), pieces(after, &kept));
        if now > was {
            return Err(refuse(
                "MAP_LANDMASS_REGION_SPLIT",
                format!("The island would leave strategic region {} in {now} separate pieces instead of {was}; move or reshape the island", region.id),
                json!({ "region": region.id, "piecesBefore": was, "piecesAfter": now }),
            ));
        }
    }
    Ok(())
}

/// Positions of existing provinces, states and regions that the plan leaves outside their own
/// province or region (a sea pixel the island took, or a piece moved to another sea province),
/// planned again in place; every other record is kept.
fn repair_positions(
    index: &MapIndex,
    files: &Files,
    affected: &BTreeMap<i64, PixelBounds>,
    changed: &[usize],
    absorbed: &BTreeSet<i64>,
    width: usize,
) -> Result<Vec<DerivedFile>, MapError> {
    if affected.is_empty() {
        return Ok(Vec::new());
    }
    let planned = index_with(index, &files.planned)?;
    let region_of: BTreeMap<i64, i64> = planned.regions.iter().flat_map(|r| r.provinces.iter().map(move |&p| (p, r.id))).collect();
    // An absorbed sea province's unit positions were planned for sea: plan them again as land.
    let mut provinces: BTreeSet<i64> = absorbed.clone();
    for record in &index.unit_positions {
        let Some(id) = crate::model::as_id(record.province_id) else { continue };
        if affected.contains_key(&id) && planned.province_at(record.x, record.z) != Some(id) {
            provinces.insert(id);
        }
    }
    let mut regions: BTreeSet<i64> = BTreeSet::new();
    let affected_regions: BTreeSet<i64> = affected.keys().filter_map(|id| region_of.get(id).copied()).collect();
    for record in &index.weather_positions {
        if affected_regions.contains(&record.strategic_region_id)
            && planned.province_at(record.x, record.z).and_then(|p| region_of.get(&p).copied()) != Some(record.strategic_region_id)
        {
            regions.insert(record.strategic_region_id);
        }
    }
    // States with a land province beside a moved sea pixel: their naval positions name a sea
    // province that may no longer border them.
    let mut states: BTreeSet<i64> = BTreeSet::new();
    let height = planned.raster.as_ref().map_or(0, |r| r.height() as usize);
    for &p in changed {
        let (x, y) = (p % width, p / width);
        for q in
            [(x > 0).then(|| p - 1), (x + 1 < width).then_some(p + 1), (y > 0).then(|| p - width), (y + 1 < height).then_some(p + width)].into_iter().flatten()
        {
            let id = planned.raster.as_ref().map_or(-1, |r| r.id_at(q));
            if index.definition(i64::from(id)).is_some_and(|d| d.kind == "land") {
                for &s in index.states_of(i64::from(id)) {
                    states.insert(index.states[s].id);
                }
            }
        }
    }
    let mut out = Vec::new();
    let replace = |positions: Vec<PositionKind>, state_ids: Option<Vec<i64>>, province_ids: Option<Vec<i64>>, region_ids: Option<Vec<i64>>| PositionsRequest {
        positions: Some(positions),
        state_ids,
        province_ids,
        region_ids,
        mode: Some(PositionsMode::Replace),
    };
    let mut current = planned;
    for request in [
        (!provinces.is_empty()).then(|| replace(vec![PositionKind::Units], None, Some(provinces.iter().copied().collect()), None)),
        (!regions.is_empty()).then(|| replace(vec![PositionKind::Weather], None, None, Some(regions.iter().copied().collect()))),
        (!states.is_empty()).then(|| replace(vec![PositionKind::Buildings], Some(states.iter().copied().collect()), None, None)),
    ]
    .into_iter()
    .flatten()
    {
        let derived = plan_map_positions(&current, &request)?;
        let mut overlay: BTreeMap<String, PlannedFile> = files.planned.clone();
        for file in out.iter().chain(derived.iter()) {
            let file: &DerivedFile = file;
            overlay.insert(
                file.relative_path.clone(),
                PlannedFile { relative_path: file.relative_path.clone(), before_sha256: None, content: file.content.clone(), media_type: "text/plain" },
            );
        }
        out.extend(derived);
        current = index_with(index, &overlay)?;
    }
    Ok(out)
}

fn put_derived(files: &mut Files, derived: Vec<DerivedFile>) {
    for file in derived {
        files.put(&file.relative_path, file.content, "text/plain");
    }
}

/// The map index with the planned files in place of the active ones (a mod file of the same path
/// is replaced; a lower layer's file is shadowed by a new mod file).
fn index_with(base: &MapIndex, planned: &BTreeMap<String, PlannedFile>) -> Result<MapIndex, MapError> {
    let load_order = base.files.iter().map(|f| f.load_order).max().unwrap_or(0) + 1;
    let mut files: Vec<hoi4_core::files::ScannedFile> =
        base.files.iter().filter(|f| !(f.root_kind == hoi4_core::files::RootKind::Mod && planned.contains_key(&f.relative_path))).cloned().collect();
    for file in planned.values() {
        files.push(hoi4_core::files::ScannedFile {
            absolute_path: String::new(),
            display_path: format!("virtual://{}", file.relative_path),
            relative_path: file.relative_path.clone(),
            root_kind: hoi4_core::files::RootKind::Mod,
            load_order,
            size: file.content.len() as u64,
            modified_ms: 0,
            sha256: hoi4_core::canonical::sha256_hex(&file.content),
            bytes: file.content.clone(),
            shadowed_by: None,
        });
    }
    MapIndex::build(files, base.roots.clone())
}
