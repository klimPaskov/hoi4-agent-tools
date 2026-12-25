//! Ported from `src/hoi4_agent_tools/map/partition-fields.ts` (packet at5-map-world).
//!
//! Inputs of the feature-aware partition (ADR 0058): one byte (or two) per pixel describing the
//! natural lines and the character of the land, in one typed contract. The contract exists so the
//! partition does not care where the numbers come from. [`partition_fields_from_bitmaps`]
//! computes a basic version from the height, terrain and river bitmaps a map already has; the
//! generator fills them from its own rasters and, for a geography world, from the synthesised
//! heights, the model (`partition_fields_from_geography` adds regions and wall ranges) and the
//! lines of the synthesis (`partition_fields_with_terrain_lines`). Only `+ - * /` and `sqrt` are
//! used, so every field is identical on every platform.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::model::MapError;
use crate::relief::math::js_round;

/// Terrain classes of `PARTITION_TERRAIN`; `water` marks pixels that are not land.
#[derive(Debug, Clone, Copy)]
pub struct PartitionTerrain {
    pub plains: u8,
    pub farmland: u8,
    pub forest: u8,
    pub hills: u8,
    pub mountain: u8,
    pub desert: u8,
    pub marsh: u8,
    pub jungle: u8,
    pub snow: u8,
    pub urban: u8,
    pub water: u8,
}

/// Terrain classes the partition distinguishes; `water` marks pixels that are not land.
pub const PARTITION_TERRAIN: PartitionTerrain =
    PartitionTerrain { plains: 0, farmland: 1, forest: 2, hills: 3, mountain: 4, desert: 5, marsh: 6, jungle: 7, snow: 8, urban: 9, water: 255 };

/// Pixel kinds of `PARTITION_KIND`, as the province generator already uses them.
#[derive(Debug, Clone, Copy)]
pub struct PartitionKind {
    pub sea: u8,
    pub land: u8,
    pub lake: u8,
}

/// Pixel kinds, as the province generator already uses them.
pub const PARTITION_KIND: PartitionKind = PartitionKind { sea: 0, land: 1, lake: 2 };

/// Values of `PartitionFields.wallSide`.
#[derive(Debug, Clone, Copy)]
pub struct WallSideValues {
    pub none: u8,
    pub left: u8,
    pub right: u8,
    pub line: u8,
}

/// Values of `PartitionFields.wallSide`.
pub const WALL_SIDE: WallSideValues = WallSideValues { none: 0, left: 1, right: 2, line: 3 };

/// Whether a region of the table is land or sea (`PartitionRegion.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartitionRegionKind {
    Land,
    Sea,
}

/// A named region (or sea) of the geography model, with the density it asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionRegion {
    /// The value of `regionId` for its pixels, from 1.
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kind: PartitionRegionKind,
    /// Typical land province area in pixels inside the region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub province_area_px: Option<f64>,
    /// `[smallest, usual, largest]` provinces per state inside the region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provinces_per_state: Option<[f64; 3]>,
}

/// Per-pixel inputs of the partition. Every plane has `width * height` entries in row-major order
/// from the top left. Scalars are quantised to bytes so a 13-million pixel map needs about 100 MB.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionFields {
    pub width: usize,
    pub height: usize,
    /// 0 = sea, 1 = land, 2 = lake. The partition preserves this mask exactly.
    pub kind: Vec<u8>,
    /// Distance in pixels to the nearest river pixel (0 on the river), 255 when the nearest river
    /// is 255 pixels or more away or there is none. Only land pixels are read.
    pub river_distance: Vec<u8>,
    /// Ridge-crest strength, 0 (not a crest) to 255 (a sharp, high crest).
    pub ridge: Vec<u8>,
    /// Height gradient magnitude per pixel times 16, clamped to 255. The border metric calls a
    /// gradient of 2 per pixel steep, which is 32 here.
    pub slope: Vec<u8>,
    /// `PARTITION_TERRAIN` class of each land pixel (255 elsewhere).
    pub terrain_class: Vec<u8>,
    /// Id of the geography region (land) or sea the pixel lies in; 0 for none.
    pub region_id: Vec<u16>,
    /// Fertility, 0 (barren) to 255 (rich valley).
    pub fertility: Vec<u8>,
    /// Barrier strength drawn by the model itself (a wall range, a declared natural boundary): 0
    /// for none, up to 255 for a line that no province may straddle.
    pub barrier: Vec<u8>,
    /// Side of the nearest wall line (a range with profile `wall` or barrier `impassable`) within
    /// its reach: `WALL_SIDE` values. Where a wall's barrier band is wider than its line, the
    /// split along it gives each band pixel to a province on its own side, so the province border
    /// runs on the line itself and the crossings can block it.
    pub wall_side: Option<Vec<u8>>,
    pub regions: Option<Vec<PartitionRegion>>,
}

const MAP_PIXEL_LIMIT: usize = 13_238_272;

fn invalid(message: &str, details: serde_json::Value) -> MapError {
    MapError::new("MAP_PARTITION_FIELDS_INVALID", message, details)
}

/// Check the sizes, kinds and region table of a set of fields; fails with
/// `MAP_PARTITION_FIELDS_INVALID`. The TS type checks of the planes (`instanceof Uint8Array`)
/// are the Rust types.
pub fn assert_partition_fields(fields: &PartitionFields) -> Result<(), MapError> {
    let (width, height) = (fields.width, fields.height);
    if width < 16 || height < 16 {
        return Err(invalid("Partition dimensions must be integers of at least 16 pixels", json!({ "width": width, "height": height })));
    }
    let total = width.saturating_mul(height);
    if total > MAP_PIXEL_LIMIT {
        return Err(invalid("Partition dimensions exceed the 13,238,272-pixel map limit", json!({ "width": width, "height": height })));
    }
    let planes: [(&str, usize); 8] = [
        ("kind", fields.kind.len()),
        ("riverDistance", fields.river_distance.len()),
        ("ridge", fields.ridge.len()),
        ("slope", fields.slope.len()),
        ("terrainClass", fields.terrain_class.len()),
        ("regionId", fields.region_id.len()),
        ("fertility", fields.fertility.len()),
        ("barrier", fields.barrier.len()),
    ];
    for (name, length) in planes {
        if length != total {
            return Err(invalid(
                &format!("Partition field {name} does not match the map dimensions"),
                json!({ "field": name, "length": length, "expected": total }),
            ));
        }
    }
    if let Some(wall_side) = &fields.wall_side {
        if wall_side.len() != total {
            return Err(invalid("Partition field wallSide must be a Uint8Array matching the map dimensions", json!({ "field": "wallSide" })));
        }
        for (p, value) in wall_side.iter().enumerate() {
            if *value > WALL_SIDE.line {
                return Err(invalid("Partition wallSide contains a value other than 0 to 3", json!({ "pixel": p, "value": value })));
            }
        }
    }
    for (p, value) in fields.kind.iter().enumerate() {
        if *value > 2 {
            return Err(invalid("Partition kind contains a value other than sea (0), land (1) or lake (2)", json!({ "pixel": p, "value": value })));
        }
    }
    let mut ids: HashSet<u32> = HashSet::new();
    for region in fields.regions.as_deref().unwrap_or(&[]) {
        if region.id < 1 || region.id > 65_535 || ids.contains(&region.id) {
            return Err(invalid("Partition region ids must be unique integers from 1 to 65,535", json!({ "id": region.id })));
        }
        ids.insert(region.id);
        if let Some(area) = region.province_area_px
            && (!area.is_finite() || area < 20.0)
        {
            return Err(invalid("A region province area must be at least 20 pixels", json!({ "id": region.id })));
        }
        if let Some(per) = region.provinces_per_state
            && (per.iter().any(|value| !(value.is_finite() && value.fract() == 0.0) || *value < 1.0) || per[0] > per[1] || per[1] > per[2])
        {
            return Err(invalid("A region provincesPerState must be three increasing positive integers", json!({ "id": region.id })));
        }
    }
    if !ids.is_empty() {
        for (p, id) in fields.region_id.iter().enumerate() {
            if *id != 0 && !ids.contains(&u32::from(*id)) {
                return Err(invalid("A pixel names a region that the region table does not list", json!({ "pixel": p, "id": id })));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Diagonal contacts

/// Remove the one mask pattern no partition can represent: a 2 x 2 block whose diagonals are two
/// kinds (land and sea, say) so that each kind touches itself only at a corner. Four provinces
/// would meet there ("X crossing"), and neither pair can be merged because the pieces are not
/// four-connected. One pixel of the non-land kind becomes the other kind (land beats sea and lake,
/// sea beats lake: the pixel of the weaker kind on the north-east or north-west corner changes),
/// repeating until no block is left. Returns the changed pixel indices; `kind` is modified in
/// place. The east-west seam wraps. `max_passes` is `8` where the TS leaves it out.
pub fn smooth_diagonal_contacts(kind: &mut [u8], width: usize, height: usize, max_passes: usize) -> Vec<usize> {
    let mut changed = Vec::new();
    // The kind that survives: land over lake over sea; the other diagonal gives way.
    let rank = |value: u8| -> u8 {
        if value == PARTITION_KIND.land {
            2
        } else if value == PARTITION_KIND.lake {
            0
        } else {
            1
        }
    };
    for _ in 0..max_passes {
        let mut found = false;
        for y in 0..height.saturating_sub(1) {
            let row = y * width;
            for x in 0..width {
                let next = if x + 1 < width { x + 1 } else { 0 };
                let nw = row + x;
                let ne = row + next;
                let sw = nw + width;
                let se = ne + width;
                let a = kind[nw];
                let b = kind[ne];
                if a == b || kind[se] != a || kind[sw] != b {
                    continue;
                }
                let keep = if rank(a) >= rank(b) { a } else { b };
                let target = if keep == a { ne } else { nw };
                kind[target] = keep;
                changed.push(target);
                found = true;
            }
        }
        if !found {
            break;
        }
    }
    changed
}

/// Province parts never join across the east-west seam, so a 2x2 window that straddles it holds
/// four provinces whenever the kind changes vertically on both sides (a coast that crosses the
/// seam). Make the east column (x = 0) agree with its upper pixel there, one pixel per crossing,
/// and return the changed pixels. `max_passes` is `8` where the TS leaves it out.
pub fn repair_seam_corners(kind: &mut [u8], width: usize, height: usize, max_passes: usize) -> Vec<usize> {
    let mut changed = Vec::new();
    if width < 2 {
        return changed;
    }
    for _ in 0..max_passes {
        let mut found = false;
        for y in 0..height.saturating_sub(1) {
            let west = y * width + width - 1;
            let east = y * width;
            if kind[west] == kind[west + width] || kind[east] == kind[east + width] {
                continue;
            }
            kind[east + width] = kind[east];
            changed.push(east + width);
            found = true;
        }
        if !found {
            break;
        }
    }
    changed
}

// ---------------------------------------------------------------------------------------------
// Adapter from bitmaps

/// Terrain class of each graphical terrain index of the base game's `terrain.bmp`: 0 plains,
/// 1 forest, 2 and 17 hills, 3 desert, 4 sparse forest, 5 farmland, 6, 16 and 20 mountain, 9 marsh,
/// 13 urban, 15 ocean, 19 permanent snow, 21 and 22 jungle. Others are plains. A mod with other
/// indices passes its own table (the border metric derives one from `common/terrain`).
pub fn default_terrain_class_table() -> Vec<u8> {
    let mut table = vec![PARTITION_TERRAIN.plains; 256];
    let mut set = |class: u8, indices: &[usize]| {
        for index in indices {
            table[*index] = class;
        }
    };
    set(PARTITION_TERRAIN.forest, &[1, 4]);
    set(PARTITION_TERRAIN.hills, &[2, 17]);
    set(PARTITION_TERRAIN.desert, &[3]);
    set(PARTITION_TERRAIN.farmland, &[5]);
    set(PARTITION_TERRAIN.mountain, &[6, 16, 20]);
    set(PARTITION_TERRAIN.marsh, &[9]);
    set(PARTITION_TERRAIN.urban, &[13]);
    set(PARTITION_TERRAIN.water, &[15, 14]);
    set(PARTITION_TERRAIN.snow, &[19]);
    set(PARTITION_TERRAIN.jungle, &[21, 22]);
    table
}

/// The input of `partitionFieldsFromBitmaps` (`PartitionBitmapInput`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PartitionBitmapInput<'a> {
    pub width: usize,
    pub height: usize,
    /// 0 = sea, 1 = land, 2 = lake.
    pub kind: &'a [u8],
    /// `heightmap.bmp` indices; land is 96 and up. Without it slope and ridge are zero.
    pub heights: Option<&'a [u8]>,
    /// `rivers.bmp` indices; 0 to `river_max_index` are river pixels. Without it there are no rivers.
    pub rivers: Option<&'a [u8]>,
    /// TS default `11` when absent.
    pub river_max_index: Option<u8>,
    /// `terrain.bmp` indices. Without it every land pixel is plains.
    pub terrain: Option<&'a [u8]>,
    /// Class per terrain index (256 entries); defaults to [`default_terrain_class_table`].
    pub terrain_classes: Option<&'a [u8]>,
    /// Optional moisture, 0 to 255, that raises fertility.
    pub moisture: Option<&'a [u8]>,
    /// Optional model-drawn planes and the region table.
    pub region_id: Option<&'a [u16]>,
    pub regions: Option<&'a [PartitionRegion]>,
    pub barrier: Option<&'a [u8]>,
}

/// Three-four chamfer distance in pixels (capped at 255) to the nearest pixel of `source`.
pub fn chamfer_distance(source: impl Fn(usize) -> bool, width: usize, height: usize) -> Vec<u8> {
    const CAP: u32 = 255 * 3;
    let total = width * height;
    let mut distance = vec![0u32; total];
    let mut any = false;
    for (p, slot) in distance.iter_mut().enumerate() {
        if source(p) {
            *slot = 0;
            any = true;
        } else {
            *slot = CAP;
        }
    }
    if !any {
        return vec![255; total];
    }
    // The east-west seam wraps, so two sweeps of both directions reach every pixel.
    for _ in 0..2 {
        for y in 0..height {
            let row = y * width;
            for x in 0..width {
                let left = if x == 0 { width - 1 } else { x - 1 };
                let right = if x == width - 1 { 0 } else { x + 1 };
                let mut best = distance[row + x];
                let west = distance[row + left] + 3;
                if west < best {
                    best = west;
                }
                if y > 0 {
                    let above = row - width;
                    let n = distance[above + x] + 3;
                    let nw = distance[above + left] + 4;
                    let ne = distance[above + right] + 4;
                    best = best.min(n).min(nw).min(ne);
                }
                distance[row + x] = best.min(CAP);
            }
        }
        for y in (0..height).rev() {
            let row = y * width;
            for x in (0..width).rev() {
                let left = if x == 0 { width - 1 } else { x - 1 };
                let right = if x == width - 1 { 0 } else { x + 1 };
                let mut best = distance[row + x];
                let east = distance[row + right] + 3;
                if east < best {
                    best = east;
                }
                if y < height - 1 {
                    let below = row + width;
                    let s = distance[below + x] + 3;
                    let sw = distance[below + left] + 4;
                    let se = distance[below + right] + 4;
                    best = best.min(s).min(sw).min(se);
                }
                distance[row + x] = best.min(CAP);
            }
        }
    }
    distance.iter().map(|value| if *value >= CAP { 255 } else { ((value + 1) / 3).min(254) as u8 }).collect()
}

/// Central-difference gradient magnitude times 16, clamped to 255; zero off land.
pub fn slope_field(heights: &[u8], kind: &[u8], width: usize, height: usize) -> Vec<u8> {
    let land = PARTITION_KIND.land;
    let mut output = vec![0u8; width * height];
    for y in 0..height {
        let row = y * width;
        let above = (if y > 0 { y - 1 } else { y }) * width;
        let below = (if y < height - 1 { y + 1 } else { y }) * width;
        for x in 0..width {
            if kind[row + x] != land {
                continue;
            }
            let left = if x == 0 { width - 1 } else { x - 1 };
            let right = if x == width - 1 { 0 } else { x + 1 };
            // The step down to the water is not a slope: a neighbour that is not land counts as level.
            let here = i32::from(heights[row + x]);
            let hl = if kind[row + left] == land { i32::from(heights[row + left]) } else { here };
            let hr = if kind[row + right] == land { i32::from(heights[row + right]) } else { here };
            let ha = if kind[above + x] == land { i32::from(heights[above + x]) } else { here };
            let hb = if kind[below + x] == land { i32::from(heights[below + x]) } else { here };
            let dx = f64::from(hr - hl);
            let dy = f64::from(hb - ha);
            // |gradient| = sqrt(dx^2 + dy^2) / 2 per pixel; times 16.
            let value = (dx * dx + dy * dy).sqrt() * 8.0;
            output[row + x] = if value > 255.0 { 255 } else { js_round(value) as u8 };
        }
    }
    output
}

/// Ridge strength: how far a land pixel stands above the mean of its two neighbours `reach`
/// pixels away along the best of four axes, times 10. A crest line is a band a few pixels wide.
/// `reach` is `3` where the TS leaves it out.
pub fn ridge_field(heights: &[u8], kind: &[u8], width: usize, height: usize, reach: usize) -> Vec<u8> {
    let mut output = vec![0u8; width * height];
    let axes: [(i64, i64); 4] = [(1, 0), (0, 1), (1, 1), (1, -1)];
    let (w, h, reach) = (width as i64, height as i64, reach as i64);
    for y in 0..h {
        let row = (y * w) as usize;
        for x in 0..w {
            let p = row + x as usize;
            if kind[p] != PARTITION_KIND.land {
                continue;
            }
            let here = f64::from(heights[p]);
            let mut best = 0.0f64;
            for (ax, ay) in axes {
                let y0 = y - ay * reach;
                let y1 = y + ay * reach;
                if y0 < 0 || y1 >= h || y0 >= h || y1 < 0 {
                    continue;
                }
                let x0 = (x - ax * reach).rem_euclid(w);
                let x1 = (x + ax * reach) % w;
                let p0 = (y0 * w + x0) as usize;
                let p1 = (y1 * w + x1) as usize;
                // Water at either end is no valley: it counts as level ground.
                let h0 = if kind[p0] == PARTITION_KIND.land { f64::from(heights[p0]) } else { here };
                let h1 = if kind[p1] == PARTITION_KIND.land { f64::from(heights[p1]) } else { here };
                let lift = here - (h0 + h1) / 2.0;
                if lift > best {
                    best = lift;
                }
            }
            let value = best * 10.0;
            output[p] = if value > 255.0 { 255 } else { js_round(value) as u8 };
        }
    }
    output
}

/// `FERTILITY_BASE[class] ?? 100`.
fn fertility_base(class: u8) -> f64 {
    let terrain = PARTITION_TERRAIN;
    match class {
        c if c == terrain.plains => 150.0,
        c if c == terrain.farmland => 225.0,
        c if c == terrain.forest => 110.0,
        c if c == terrain.hills => 85.0,
        c if c == terrain.mountain => 20.0,
        c if c == terrain.desert => 25.0,
        c if c == terrain.marsh => 70.0,
        c if c == terrain.jungle => 95.0,
        c if c == terrain.snow => 5.0,
        c if c == terrain.urban => 140.0,
        _ => 100.0,
    }
}

/// Fertility from terrain class, river proximity (valleys are rich), slope and optional moisture.
/// The relief and climate stages replace it with their own field; the partition only reads bytes.
pub fn fertility_field(kind: &[u8], terrain_class: &[u8], river_distance: &[u8], slope: &[u8], moisture: Option<&[u8]>) -> Vec<u8> {
    let mut output = vec![0u8; kind.len()];
    for p in 0..kind.len() {
        if kind[p] != PARTITION_KIND.land {
            continue;
        }
        let mut value = fertility_base(terrain_class[p]);
        let river = river_distance[p];
        if river <= 14 {
            value += f64::from(14 - river) * 4.0;
        }
        value -= f64::from(slope[p]) * 0.5;
        if let Some(moisture) = moisture {
            value += (f64::from(moisture[p]) - 128.0) * 0.25;
        }
        output[p] = if value < 0.0 {
            0
        } else if value > 255.0 {
            255
        } else {
            js_round(value) as u8
        };
    }
    output
}

/// Compute the partition fields from the bitmaps a map already has.
pub fn partition_fields_from_bitmaps(input: &PartitionBitmapInput<'_>) -> PartitionFields {
    let (width, height, kind) = (input.width, input.height, input.kind);
    let total = width * height;
    let river_max = input.river_max_index.unwrap_or(11);
    let river_distance = match input.rivers {
        None => vec![255u8; total],
        Some(rivers) => chamfer_distance(|p| rivers[p] <= river_max && kind[p] == PARTITION_KIND.land, width, height),
    };
    let slope = match input.heights {
        None => vec![0u8; total],
        Some(heights) => slope_field(heights, kind, width, height),
    };
    let ridge = match input.heights {
        None => vec![0u8; total],
        Some(heights) => ridge_field(heights, kind, width, height, 3),
    };
    let mut terrain_class = vec![PARTITION_TERRAIN.water; total];
    let default_table;
    let table: &[u8] = match input.terrain_classes {
        Some(table) => table,
        None => {
            default_table = default_terrain_class_table();
            &default_table
        }
    };
    for p in 0..total {
        if kind[p] == PARTITION_KIND.land {
            terrain_class[p] = match input.terrain {
                None => PARTITION_TERRAIN.plains,
                // An index past the table reads `undefined`, which a `Uint8Array` stores as 0.
                Some(terrain) => table.get(usize::from(terrain[p])).copied().unwrap_or(0),
            };
        }
    }
    for p in 0..total {
        if kind[p] == PARTITION_KIND.land && terrain_class[p] == PARTITION_TERRAIN.water {
            terrain_class[p] = PARTITION_TERRAIN.plains;
        }
    }
    let fertility = fertility_field(kind, &terrain_class, &river_distance, &slope, input.moisture);
    PartitionFields {
        width,
        height,
        kind: kind.to_vec(),
        river_distance,
        ridge,
        slope,
        terrain_class,
        region_id: input.region_id.map_or_else(|| vec![0u16; total], <[u16]>::to_vec),
        fertility,
        barrier: input.barrier.map_or_else(|| vec![0u8; total], <[u8]>::to_vec),
        wall_side: None,
        regions: input.regions.map(<[PartitionRegion]>::to_vec),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 64;
    const H: usize = 48;

    fn land() -> Vec<u8> {
        vec![1; W * H]
    }

    fn base() -> PartitionFields {
        let kind = land();
        partition_fields_from_bitmaps(&PartitionBitmapInput { width: W, height: H, kind: &kind, ..Default::default() })
    }

    fn code(result: Result<(), MapError>) -> String {
        result.expect_err("expected a refusal").code
    }

    #[test]
    fn measures_the_distance_to_the_nearest_river_with_a_wrap_across_the_seam() {
        let source = HashSet::from([24 * W]);
        let distance = chamfer_distance(|p| source.contains(&p), W, H);
        assert_eq!(distance[24 * W], 0);
        assert_eq!(distance[24 * W + 5], 5);
        assert_eq!(distance[24 * W + (W - 2)], 2);
        assert_eq!(distance[19 * W], 5);
        // Three diagonal steps are about four pixels in the three-four chamfer.
        assert!((4..=5).contains(&distance[21 * W + 3]));
        assert!(chamfer_distance(|_| false, W, H).iter().all(|v| *v == 255));
    }

    #[test]
    fn reads_slope_as_the_central_gradient_times_sixteen_and_ignores_the_step_down_to_water() {
        let mut kind = land();
        let mut heights = vec![0u8; W * H];
        for y in 0..H {
            for x in 0..W {
                heights[y * W + x] = (100 + 3 * (x % 32)) as u8;
            }
        }
        for y in 0..H {
            kind[y * W + 40] = 0;
        }
        let slope = slope_field(&heights, &kind, W, H);
        // A ramp of 3 per pixel is a gradient of 3, which is 48.
        assert_eq!(slope[10 * W + 10], 48);
        // The land pixel next to the water has no neighbour on that side: its slope is half.
        assert!(slope[10 * W + 39] < 48);
        // Water pixels carry no slope.
        assert_eq!(slope[10 * W + 40], 0);
        // A flat plain has none.
        assert!(slope_field(&vec![100u8; W * H], &kind, W, H).iter().all(|v| *v == 0));
    }

    #[test]
    fn finds_a_crest_and_nothing_on_flat_ground_or_on_a_coast() {
        let mut kind = land();
        let mut heights = vec![100u8; W * H];
        for y in 0..H {
            for x in 0..W {
                heights[y * W + x] = (100 + i64::max(0, 12 - (x as i64 - 30).abs() * 2)) as u8;
            }
        }
        let ridge = ridge_field(&heights, &kind, W, H, 3);
        assert_eq!(ridge[20 * W + 30], 60);
        assert_eq!(ridge[20 * W + 10], 0);
        for y in 0..H {
            for x in 50..W {
                kind[y * W + x] = 0;
            }
        }
        // The edge of the land above the water is not a ridge.
        let coast = ridge_field(&vec![100u8; W * H], &kind, W, H, 3);
        assert!(coast.iter().all(|v| *v == 0));
    }

    #[test]
    fn builds_every_plane_from_the_bitmaps_a_map_has_and_defaults_the_ones_it_lacks() {
        let mut kind = land();
        for x in 0..W {
            kind[x] = 0;
        }
        let plain = partition_fields_from_bitmaps(&PartitionBitmapInput { width: W, height: H, kind: &kind, ..Default::default() });
        assert!(plain.river_distance.iter().all(|v| *v == 255));
        assert!(plain.slope.iter().all(|v| *v == 0));
        assert_eq!(plain.terrain_class[0], PARTITION_TERRAIN.water);
        assert_eq!(plain.terrain_class[W + 1], PARTITION_TERRAIN.plains);
        assert!(assert_partition_fields(&plain).is_ok());

        let mut rivers = vec![255u8; W * H];
        for y in 1..H {
            rivers[y * W + 20] = 4;
        }
        // 254 and 255 are not river indices.
        rivers[5 * W + 40] = 254;
        let mut terrain = vec![6u8; W * H];
        terrain[10 * W + 50] = 5;
        let fields = partition_fields_from_bitmaps(&PartitionBitmapInput {
            width: W,
            height: H,
            kind: &kind,
            rivers: Some(&rivers),
            terrain: Some(&terrain),
            ..Default::default()
        });
        assert_eq!(fields.river_distance[10 * W + 20], 0);
        assert_eq!(fields.river_distance[10 * W + 23], 3);
        assert!(fields.river_distance[5 * W + 40] > 10);
        assert_eq!(fields.terrain_class[10 * W + 10], PARTITION_TERRAIN.mountain);
        assert_eq!(fields.terrain_class[10 * W + 50], PARTITION_TERRAIN.farmland);
        // The valley is richer than the mountain, and farmland richer than both.
        assert!(fields.fertility[10 * W + 21] > fields.fertility[10 * W + 10]);
        assert!(fields.fertility[10 * W + 50] > fields.fertility[10 * W + 21]);
        // A custom class table replaces the default.
        let mut table = default_terrain_class_table();
        table[6] = PARTITION_TERRAIN.desert;
        let custom = partition_fields_from_bitmaps(&PartitionBitmapInput {
            width: W,
            height: H,
            kind: &kind,
            terrain: Some(&terrain),
            terrain_classes: Some(&table),
            ..Default::default()
        });
        assert_eq!(custom.terrain_class[10 * W + 10], PARTITION_TERRAIN.desert);
    }

    #[test]
    fn turns_one_pixel_of_the_weaker_kind_of_a_checker_block_into_the_stronger_kind() {
        let mut kind = vec![0u8; W * H];
        // Land at (10,10) and (11,11), sea at (11,10) and (10,11): a corner contact.
        kind[10 * W + 10] = 1;
        kind[11 * W + 11] = 1;
        let changed = smooth_diagonal_contacts(&mut kind, W, H, 8);
        assert_eq!(changed, vec![10 * W + 11]);
        assert_eq!(kind[10 * W + 11], 1);
        // A second call finds nothing.
        assert!(smooth_diagonal_contacts(&mut kind, W, H, 8).is_empty());
    }

    #[test]
    fn lets_sea_beat_lake_and_land_beat_both_and_wraps_across_the_seam() {
        let mut lake_sea = vec![2u8; W * H];
        lake_sea[10 * W + 10] = 0;
        lake_sea[11 * W + 11] = 0;
        smooth_diagonal_contacts(&mut lake_sea, W, H, 8);
        // The sea pixels survive; one lake pixel of the checker block became sea.
        assert_eq!(lake_sea[10 * W + 10], 0);
        assert!(lake_sea[10 * W + 11] + lake_sea[11 * W + 10] < 4);
        let mut seam = vec![0u8; W * H];
        seam[10 * W + (W - 1)] = 1;
        seam[11 * W] = 1;
        assert_eq!(smooth_diagonal_contacts(&mut seam, W, H, 8).len(), 1);
        // Plain edges and solid areas are untouched.
        let mut plain = vec![1u8; W * H];
        plain[5 * W + 5] = 0;
        assert!(smooth_diagonal_contacts(&mut plain, W, H, 8).is_empty());
    }

    #[test]
    fn repairs_a_coast_that_crosses_the_seam() {
        let mut kind = vec![0u8; W * H];
        // West column: land above, sea below. East column: sea above, land below.
        kind[10 * W + W - 1] = 1;
        kind[11 * W] = 1;
        let changed = repair_seam_corners(&mut kind, W, H, 8);
        assert_eq!(changed, vec![11 * W]);
        assert_eq!(kind[11 * W], kind[10 * W]);
        assert!(repair_seam_corners(&mut kind, W, H, 8).is_empty());
    }

    #[test]
    fn refuses_planes_of_the_wrong_size_kind_or_type() {
        let mut fields = base();
        fields.slope = vec![0; 10];
        assert_eq!(code(assert_partition_fields(&fields)), "MAP_PARTITION_FIELDS_INVALID");
        let mut fields = base();
        fields.kind[7] = 3;
        assert_eq!(code(assert_partition_fields(&fields)), "MAP_PARTITION_FIELDS_INVALID");
        let fields = PartitionFields { width: 8, height: 8, ..base() };
        assert_eq!(code(assert_partition_fields(&fields)), "MAP_PARTITION_FIELDS_INVALID");
        let fields = PartitionFields { width: 4_096, height: 4_096, ..base() };
        assert_eq!(code(assert_partition_fields(&fields)), "MAP_PARTITION_FIELDS_INVALID");
        let mut fields = base();
        fields.wall_side = Some(vec![4; W * H]);
        assert_eq!(code(assert_partition_fields(&fields)), "MAP_PARTITION_FIELDS_INVALID");
        let error = assert_partition_fields(&PartitionFields { slope: vec![0; 10], ..base() }).unwrap_err();
        assert_eq!(error.message, "Partition field slope does not match the map dimensions");
        assert_eq!(error.details, json!({ "field": "slope", "length": 10, "expected": W * H }));
    }

    fn region(id: u32, kind: PartitionRegionKind) -> PartitionRegion {
        PartitionRegion { id, name: None, kind, province_area_px: None, provinces_per_state: None }
    }

    #[test]
    fn refuses_a_region_plane_that_disagrees_with_its_table() {
        let fields = base();
        let mut region_id = vec![0u16; W * H];
        region_id[100] = 3;
        let with =
            |region_id: &Vec<u16>, regions: Vec<PartitionRegion>| PartitionFields { region_id: region_id.clone(), regions: Some(regions), ..fields.clone() };
        let zero = vec![0u16; W * H];
        assert_eq!(code(assert_partition_fields(&with(&region_id, vec![region(1, PartitionRegionKind::Land)]))), "MAP_PARTITION_FIELDS_INVALID");
        let bad_tables = [
            vec![region(1, PartitionRegionKind::Land), region(1, PartitionRegionKind::Sea)],
            vec![region(0, PartitionRegionKind::Land)],
            vec![PartitionRegion { province_area_px: Some(5.0), ..region(1, PartitionRegionKind::Land) }],
            vec![PartitionRegion { provinces_per_state: Some([6.0, 4.0, 9.0]), ..region(1, PartitionRegionKind::Land) }],
        ];
        for table in bad_tables {
            assert_eq!(code(assert_partition_fields(&with(&zero, table))), "MAP_PARTITION_FIELDS_INVALID");
        }
        let good = PartitionRegion { province_area_px: Some(90.0), provinces_per_state: Some([4.0, 6.0, 9.0]), ..region(3, PartitionRegionKind::Land) };
        assert!(assert_partition_fields(&with(&region_id, vec![good])).is_ok());
    }
}
