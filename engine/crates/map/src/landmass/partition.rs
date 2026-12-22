//! The island's provinces (packet T4, new): land provinces from the shared world partition
//! (`relief::provinces::generate_land_provinces`, the port of `generateWorldProvinces`), one lake
//! province per lake, new ids and colours, and the coast repair the partition cannot make alone:
//! it sees the surrounding sea as one class, but on the real map that sea is several provinces, so
//! a 2x2 corner at the coast can show four provinces (`MAP_INVALID_X_CROSSING`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::json;

use super::mask::{MaskFacts, PixelBounds, refuse};
use crate::model::{MapError, MapIndex};
use crate::relief::grid::{LAKE, LAND, SEA};
use crate::relief::math::Rng;
use crate::relief::noise::fractal;
use crate::relief::provinces::{ProvinceExtent, WorldProvinceInput, generate_land_provinces};

/// The HOI4 province id ceiling the base game's tools work within (`natural-lands.ts`).
pub const MAX_PROVINCES: i64 = 65_535;
/// Pixels around the island the partition window adds on each side.
const WINDOW_MARGIN: u32 = 4;
/// Largest number of corner repairs one island may need before it is refused.
const REPAIR_LIMIT: usize = 100_000;

/// A new province of the island.
#[derive(Clone, Debug, PartialEq)]
pub struct NewProvince {
    pub id: i64,
    pub rgb: [u8; 3],
    /// `LAND` or `LAKE`.
    pub kind: u8,
    pub pixels: usize,
    pub sum_x: u64,
    pub sum_y: u64,
}

impl NewProvince {
    pub fn center(&self) -> (f64, f64) {
        (self.sum_x as f64 / self.pixels as f64, self.sum_y as f64 / self.pixels as f64)
    }
}

/// The island's provinces over the whole map.
#[derive(Debug)]
pub struct Partition {
    /// Province id per pixel after the write: existing ids, new ids on the island.
    pub ids: Vec<i32>,
    /// The island's surface after the coast repair (land pixels that became sea are 0 again).
    pub kind: Vec<u8>,
    pub provinces: Vec<NewProvince>,
    /// Island pixels the coast repair gave to a neighbouring sea province.
    pub returned_to_sea: Vec<usize>,
    /// Existing sea provinces absorbed as land (`absorbCoveredSeaProvinces`). They keep their id
    /// and colour and come last in `provinces`.
    pub absorbed: BTreeSet<i64>,
    /// Neighbouring new land provinces (by index into `provinces`), ascending.
    pub land_neighbours: Vec<BTreeSet<usize>>,
}

/// Mean pixel count of the map's land provinces, the default island province size.
pub fn mean_land_province_pixels(index: &MapIndex) -> f64 {
    let Some(raster) = index.raster.as_ref() else { return 0.0 };
    let (mut total, mut count) = (0u64, 0u64);
    for definition in &index.definitions {
        if definition.kind == "land"
            && let Some(geometry) = raster.geometry(definition.id)
        {
            total += geometry.count;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { total as f64 / count as f64 }
}

fn mean_sea_province_pixels(index: &MapIndex) -> f64 {
    let Some(raster) = index.raster.as_ref() else { return 0.0 };
    let (mut total, mut count) = (0u64, 0u64);
    for definition in &index.definitions {
        if definition.kind == "sea"
            && let Some(geometry) = raster.geometry(definition.id)
        {
            total += geometry.count;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { total as f64 / count as f64 }
}

/// Deterministic province colours the map does not use yet (never black).
fn fresh_colours(index: &MapIndex, count: usize, seed: i64) -> Vec<[u8; 3]> {
    let mut used: HashSet<u32> = index.definitions.iter().map(|d| d.color.packed()).collect();
    if let Some(raster) = index.raster.as_ref() {
        used.extend(raster.inner.unknown_colors.iter().map(|c| c.rgb));
    }
    used.insert(0);
    let mut rng = Rng::new(seed as f64 + 6007.0);
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let channel = |rng: &mut Rng| (rng.next() * 256.0).floor().clamp(0.0, 255.0) as u8;
        let rgb = [channel(&mut rng), channel(&mut rng), channel(&mut rng)];
        let packed = (u32::from(rgb[0]) << 16) | (u32::from(rgb[1]) << 8) | u32::from(rgb[2]);
        if used.insert(packed) {
            out.push(rgb);
        }
    }
    out
}

/// Partitions the island. `elevation` is the relief's land elevation (0..1) per map pixel.
pub fn partition_island(
    index: &MapIndex,
    kind: &[u8],
    facts: &MaskFacts,
    elevation: &[f32],
    seed: i64,
    land_province_pixels: Option<f64>,
    settled_ids: &[i32],
) -> Result<Partition, MapError> {
    let absorbed: &[i64] = &facts.absorbed_sea;
    let absorbed_ids: HashSet<i32> = absorbed.iter().map(|&id| id as i32).collect();
    let raster = index.raster.as_ref().ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", "The map has no readable provinces.bmp", json!({})))?;
    let (width, height) = (raster.width() as usize, raster.height() as usize);
    let target = land_province_pixels.unwrap_or_else(|| mean_land_province_pixels(index));
    if !(target.is_finite() && target >= 20.0) {
        return Err(refuse(
            "MAP_LANDMASS_TOO_SMALL",
            format!("A land province of {target} pixels is below the 20-pixel minimum"),
            json!({ "landProvincePixels": target }),
        ));
    }
    if (facts.land_pixels as f64) < target / 2.0 {
        return Err(refuse(
            "MAP_LANDMASS_TOO_SMALL",
            format!("The island has {} land pixels, less than half of one {target}-pixel province", facts.land_pixels),
            json!({ "landPixels": facts.land_pixels, "landProvincePixels": target }),
        ));
    }
    // The window the partition runs on, with the map's own coordinates for noise.
    let window = facts.bounds.grown(WINDOW_MARGIN, width as u32, height as u32);
    let (ww, wh) = ((window.max_x - window.min_x + 1) as usize, (window.max_y - window.min_y + 1) as usize);
    let at = |x: usize, y: usize| (window.min_y as usize + y) * width + window.min_x as usize + x;
    let scale = width.max(height) as f64 / 6.0;
    let mut window_kind = vec![SEA; ww * wh];
    let mut window_elevation = vec![0f32; ww * wh];
    let mut window_moisture = vec![0f32; ww * wh];
    for y in 0..wh {
        for x in 0..ww {
            let p = at(x, y);
            // Lakes are their own provinces here: the land partition sees them as water.
            // An absorbed sea province is split with the rest of the island's land (its id stays on
            // the piece that covers most of it, below).
            let new_land = kind[p] == LAND;
            window_kind[y * ww + x] = if new_land { LAND } else { SEA };
            window_elevation[y * ww + x] = if new_land { elevation[p] } else { -0.2 };
            let (mx, my) = ((window.min_x as usize + x) as f64, (window.min_y as usize + y) as f64);
            window_moisture[y * ww + x] = fractal(seed as f64 + 7919.0, mx, my, scale * 0.8, 4) as f32;
        }
    }
    let land = generate_land_provinces(
        &WorldProvinceInput {
            width: ww,
            height: wh,
            seed,
            kind: &window_kind,
            elevation: &window_elevation,
            moisture: &window_moisture,
            land_province_pixels: target,
            sea_province_pixels: mean_sea_province_pixels(index).max(target),
        },
        ProvinceExtent { width, height },
    )?;
    // Lakes: one province per four-connected lake.
    let mut lake_label = vec![-1i32; ww * wh];
    let mut lake_count = 0i32;
    for start in 0..ww * wh {
        if lake_label[start] >= 0 || kind[at(start % ww, start / ww)] != LAKE {
            continue;
        }
        lake_label[start] = lake_count;
        let mut queue = vec![start];
        while let Some(p) = queue.pop() {
            let (x, y) = (p % ww, p / ww);
            for (q, ok) in [(p.wrapping_sub(1), x > 0), (p + 1, x + 1 < ww), (p.wrapping_sub(ww), y > 0), (p + ww, y + 1 < wh)] {
                if ok && lake_label[q] < 0 && kind[at(q % ww, q / ww)] == LAKE {
                    lake_label[q] = lake_count;
                    queue.push(q);
                }
            }
        }
        lake_count += 1;
    }
    let land_count_pieces = land.kind.len();
    // Each absorbed sea province keeps its id and colour on the partition piece that covers most
    // of its old pixels. Every other piece gets a new id, in order.
    let mut absorbed_piece: HashMap<usize, i64> = HashMap::new();
    for &a in absorbed {
        let mut overlap: BTreeMap<usize, usize> = BTreeMap::new();
        for y in 0..wh {
            for x in 0..ww {
                let w = y * ww + x;
                if land.pixel[w] >= 0 && settled_ids[at(x, y)] == a as i32 && !absorbed_piece.contains_key(&(land.pixel[w] as usize)) {
                    *overlap.entry(land.pixel[w] as usize).or_default() += 1;
                }
            }
        }
        let best = overlap.iter().max_by_key(|(piece, count)| (**count, std::cmp::Reverse(**piece))).map(|(piece, _)| *piece);
        let Some(piece) = best else {
            return Err(refuse("MAP_LANDMASS_UNREPRESENTABLE", format!("The partition left no piece on absorbed sea province {a}"), json!({ "province": a })));
        };
        absorbed_piece.insert(piece, a);
    }
    // Compactness: a piece under a third of the target size is merged into the neighbouring piece it
    // shares the longest border with, smallest first. A piece that holds an absorbed sea province
    // is only ever a receiver.
    let (mut pixel, absorbed_piece, land_count_all) = merge_small_pieces(&land.pixel, land_count_pieces, ww, wh, target / 3.0, absorbed_piece);
    erode_spurs(&mut pixel, land_count_all, ww, wh);
    let land_count = land_count_all - absorbed_piece.len();
    // Land piece index -> final id.
    let mut piece_id = vec![0i64; land_count_all];
    let mut next_piece = 0i64;
    let first_id_pending = index.definitions.iter().map(|d| d.id).max().unwrap_or(0) + 1;
    for (i, slot) in piece_id.iter_mut().enumerate() {
        *slot = match absorbed_piece.get(&i) {
            Some(&a) => a,
            None => {
                next_piece += 1;
                first_id_pending + next_piece - 1
            }
        };
    }
    let total = land_count + lake_count as usize;
    let first_id = index.definitions.iter().map(|d| d.id).max().unwrap_or(0) + 1;
    let last_id = first_id + total as i64 - 1;
    if last_id > MAX_PROVINCES {
        return Err(refuse(
            "MAP_LANDMASS_PROVINCE_LIMIT",
            format!("The island needs {total} provinces, ids {first_id} to {last_id}, above the {MAX_PROVINCES} province id limit"),
            json!({ "provinces": total, "firstId": first_id, "limit": MAX_PROVINCES }),
        ));
    }
    let colours = fresh_colours(index, total, seed);
    let mut ids = settled_ids.to_vec();
    let mut final_kind = kind.to_vec();
    for y in 0..wh {
        for x in 0..ww {
            let p = at(x, y);
            let w = y * ww + x;
            if pixel[w] >= 0 {
                ids[p] = piece_id[pixel[w] as usize] as i32;
            } else if lake_label[w] >= 0 {
                ids[p] = (first_id + land_count as i64 + i64::from(lake_label[w])) as i32;
            }
        }
    }
    let new_id = |id: i32| -> Option<usize> { (i64::from(id) >= first_id && i64::from(id) <= last_id).then(|| (i64::from(id) - first_id) as usize) };
    let returned = repair_coast_corners(&mut ids, &mut final_kind, width, window, new_id, |id| new_id(id).is_some() || absorbed_ids.contains(&id))?;
    // Province records from the final raster.
    let mut provinces: Vec<NewProvince> = (0..total)
        .map(|i| NewProvince { id: first_id + i as i64, rgb: colours[i], kind: if i < land_count { LAND } else { LAKE }, pixels: 0, sum_x: 0, sum_y: 0 })
        .collect();
    // Absorbed sea provinces last, with their own id and colour.
    for &id in absorbed {
        let definition = index
            .definition(id)
            .ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("sea province {id} has no definition"), json!({ "province": id })))?;
        provinces.push(NewProvince { id, rgb: [definition.color.r, definition.color.g, definition.color.b], kind: LAND, pixels: 0, sum_x: 0, sum_y: 0 });
    }
    let slot: HashMap<i32, usize> = provinces.iter().enumerate().map(|(i, p)| (p.id as i32, i)).collect();
    let island_slot = |id: i32| -> Option<usize> { new_id(id).or_else(|| slot.get(&id).copied()) };
    let mut land_neighbours = vec![BTreeSet::new(); provinces.len()];
    for y in window.min_y as usize..=window.max_y as usize {
        for x in window.min_x as usize..=window.max_x as usize {
            let p = y * width + x;
            let Some(i) = island_slot(ids[p]) else { continue };
            let province = &mut provinces[i];
            province.pixels += 1;
            province.sum_x += x as u64;
            province.sum_y += y as u64;
            for q in [p + 1, p + width] {
                if let Some(j) = island_slot(ids[q])
                    && j != i
                {
                    land_neighbours[i].insert(j);
                    land_neighbours[j].insert(i);
                }
            }
        }
    }
    if let Some(empty) = provinces.iter().find(|p| p.pixels == 0) {
        return Err(refuse(
            "MAP_LANDMASS_UNREPRESENTABLE",
            format!("The coast repair left new province {} without pixels; reshape the island's coast", empty.id),
            json!({ "province": empty.id }),
        ));
    }
    Ok(Partition { ids, kind: final_kind, provinces, returned_to_sea: returned, absorbed: absorbed.iter().copied().collect(), land_neighbours })
}

/// Gives each one-pixel spur of a land piece to the neighbouring land piece it touches most, until
/// none is left: a pixel with at most one 4-neighbour of its own piece is a spur tip, and eroding
/// tips one by one removes a whole one-pixel tail. The game's map check reports such a tail as a
/// one-pixel corridor. A tip with no other land piece beside it stays, and so does a piece's last
/// pixel.
fn erode_spurs(pixel: &mut [i32], pieces: usize, ww: usize, wh: usize) {
    let mut size = vec![0usize; pieces];
    for &label in pixel.iter() {
        if label >= 0 {
            size[label as usize] += 1;
        }
    }
    for _ in 0..(ww + wh) {
        let mut changed = false;
        for y in 0..wh {
            for x in 0..ww {
                let w = y * ww + x;
                let own = pixel[w];
                if own < 0 || size[own as usize] <= 1 {
                    continue;
                }
                let mut same = 0;
                let mut others: BTreeMap<i32, usize> = BTreeMap::new();
                for (nx, ny) in [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)] {
                    if nx >= ww || ny >= wh {
                        continue;
                    }
                    let label = pixel[ny * ww + nx];
                    if label == own {
                        same += 1;
                    } else if label >= 0 {
                        *others.entry(label).or_default() += 1;
                    }
                }
                if same > 1 {
                    continue;
                }
                // Most touching neighbour, ties to the lowest label.
                let Some((&to, _)) = others.iter().max_by_key(|(label, count)| (**count, std::cmp::Reverse(**label))) else { continue };
                pixel[w] = to;
                size[own as usize] -= 1;
                size[to as usize] += 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Merges every land piece smaller than `minimum` pixels into the neighbour it shares the longest
/// border with (smallest first, ties to the lowest label). Returns the relabelled pixels (labels
/// 0..n), the absorbed-province pieces under their new labels and n. A piece in `keep` is never
/// merged away.
fn merge_small_pieces(pixel: &[i32], pieces: usize, ww: usize, wh: usize, minimum: f64, keep: HashMap<usize, i64>) -> (Vec<i32>, HashMap<usize, i64>, usize) {
    let mut size = vec![0usize; pieces];
    let mut border: Vec<BTreeMap<usize, usize>> = vec![BTreeMap::new(); pieces];
    for y in 0..wh {
        for x in 0..ww {
            let a = pixel[y * ww + x];
            if a < 0 {
                continue;
            }
            size[a as usize] += 1;
            for (nx, ny) in [(x + 1, y), (x, y + 1)] {
                if nx < ww && ny < wh {
                    let b = pixel[ny * ww + nx];
                    if b >= 0 && b != a {
                        *border[a as usize].entry(b as usize).or_default() += 1;
                        *border[b as usize].entry(a as usize).or_default() += 1;
                    }
                }
            }
        }
    }
    let mut into: Vec<usize> = (0..pieces).collect();
    let mut alive = vec![true; pieces];
    loop {
        let donor =
            (0..pieces).filter(|&i| alive[i] && (size[i] as f64) < minimum && !keep.contains_key(&i) && !border[i].is_empty()).min_by_key(|&i| (size[i], i));
        let Some(d) = donor else { break };
        let (receiver, _) =
            border[d].iter().max_by_key(|(j, count)| (**count, std::cmp::Reverse(**j))).map(|(j, c)| (*j, *c)).expect("a donor has a neighbour");
        let moved = std::mem::take(&mut border[d]);
        for (j, count) in moved {
            border[j].remove(&d);
            if j != receiver {
                *border[j].entry(receiver).or_default() += count;
                *border[receiver].entry(j).or_default() += count;
            }
        }
        size[receiver] += size[d];
        alive[d] = false;
        into[d] = receiver;
    }
    let resolve = |mut i: usize| {
        while into[i] != i {
            i = into[i];
        }
        i
    };
    let mut label = vec![usize::MAX; pieces];
    let mut count = 0usize;
    for i in 0..pieces {
        if alive[i] {
            label[i] = count;
            count += 1;
        }
    }
    let relabelled = pixel.iter().map(|&a| if a < 0 { -1 } else { label[resolve(a as usize)] as i32 }).collect();
    let keep = keep.into_iter().map(|(piece, id)| (label[resolve(piece)], id)).collect();
    (relabelled, keep, count)
}

/// The 2x2 blocks with four distinct provinces among `cells` that involve a new province.
fn bad_blocks(ids: &[i32], width: usize, window: PixelBounds, new_id: &impl Fn(i32) -> Option<usize>) -> Vec<usize> {
    let mut out = Vec::new();
    for y in window.min_y as usize..window.max_y as usize {
        for x in window.min_x as usize..window.max_x as usize {
            let p = y * width + x;
            if four_distinct(ids, width, p) && [p, p + 1, p + width, p + width + 1].iter().any(|&q| new_id(ids[q]).is_some()) {
                out.push(p);
            }
        }
    }
    out
}

fn four_distinct(ids: &[i32], width: usize, top_left: usize) -> bool {
    let mut cell = [ids[top_left], ids[top_left + 1], ids[top_left + width], ids[top_left + width + 1]];
    cell.sort_unstable();
    cell[0] >= 0 && cell.windows(2).all(|w| w[0] != w[1])
}

/// Whether `id` stays one four-connected piece without pixel `removed`, within the window.
fn stays_connected(ids: &[i32], width: usize, window: PixelBounds, id: i32, removed: usize) -> bool {
    let mut start = None;
    let mut count = 0usize;
    for y in window.min_y as usize..=window.max_y as usize {
        for x in window.min_x as usize..=window.max_x as usize {
            let p = y * width + x;
            if p != removed && ids[p] == id {
                count += 1;
                start.get_or_insert(p);
            }
        }
    }
    let Some(start) = start else { return false };
    let mut seen = HashSet::from([start]);
    let mut queue = vec![start];
    while let Some(p) = queue.pop() {
        let (x, y) = ((p % width) as u32, (p / width) as u32);
        for (q, ok) in
            [(p.wrapping_sub(1), x > window.min_x), (p + 1, x < window.max_x), (p.wrapping_sub(width), y > window.min_y), (p + width, y < window.max_y)]
        {
            if ok && q != removed && ids[q] == id && seen.insert(q) {
                queue.push(q);
            }
        }
    }
    seen.len() == count
}

/// Repairs every four-province corner at the island's coast by giving one land pixel of the
/// corner to a province beside it in the corner (another new land province, or the sea province
/// it touches), only where the donor stays connected and no other corner breaks. Pixels given to
/// the sea leave the island.
fn repair_coast_corners(
    ids: &mut [i32],
    kind: &mut [u8],
    width: usize,
    window: PixelBounds,
    new_id: impl Fn(i32) -> Option<usize>,
    keeps_land: impl Fn(i32) -> bool,
) -> Result<Vec<usize>, MapError> {
    let mut returned = Vec::new();
    let mut repairs = 0usize;
    loop {
        let blocks = bad_blocks(ids, width, window, &new_id);
        let Some(&block) = blocks.first() else { break };
        repairs += 1;
        if repairs > REPAIR_LIMIT {
            return Err(refuse("MAP_LANDMASS_UNREPRESENTABLE", "The island's coast corners could not be repaired", json!({})));
        }
        let cells = [block, block + 1, block + width, block + width + 1];
        let mut fixed = false;
        // Land pixels first in reading order, each to an orthogonal neighbour in the block.
        'search: for &pixel in &cells {
            let Some(_) = new_id(ids[pixel]) else { continue };
            if kind[pixel] != LAND {
                continue;
            }
            let mut candidates: Vec<i32> =
                cells.iter().filter(|&&q| q != pixel && (q % width == pixel % width || q / width == pixel / width)).map(|&q| ids[q]).collect();
            // Prefer another new land province over the sea, so the island keeps its pixels.
            candidates.sort_by_key(|&id| (!keeps_land(id), id));
            for to in candidates {
                let from = ids[pixel];
                if to == from || !stays_connected(ids, width, window, from, pixel) {
                    continue;
                }
                ids[pixel] = to;
                let around = [pixel.wrapping_sub(width + 1), pixel.wrapping_sub(width), pixel - 1, pixel];
                if around.iter().all(|&tl| !four_distinct(ids, width, tl)) {
                    if !keeps_land(to) {
                        kind[pixel] = SEA;
                        returned.push(pixel);
                    }
                    fixed = true;
                    break 'search;
                }
                ids[pixel] = from;
            }
        }
        if !fixed {
            let (x, y) = (block % width, block / width);
            return Err(refuse(
                "MAP_LANDMASS_UNREPRESENTABLE",
                format!(
                    "Four provinces meet at the island's coast near {x},{y} and no single-pixel repair keeps every province connected; smooth the coast there"
                ),
                json!({ "x": x, "y": y }),
            ));
        }
    }
    returned.sort_unstable();
    Ok(returned)
}

/// The coastal flags after the island, as `hoi4-engine`'s raster derives them (a land province
/// beside a sea province and a sea province beside land, over four-neighbour pixel borders): every
/// new land province's flag, and each affected sea province whose flag changes.
pub struct Coastal {
    pub new_land: BTreeSet<i64>,
    pub sea: BTreeMap<i64, bool>,
}

/// `affected` lists every existing sea province whose pixels changed, with the bounds to scan.
pub fn coastal_flags(index: &MapIndex, partition: &Partition, width: usize, height: usize, affected: &BTreeMap<i64, PixelBounds>) -> Coastal {
    let new_land: HashSet<i64> = partition.provinces.iter().filter(|n| n.kind == LAND).map(|n| n.id).collect();
    let is_land = |id: i64| new_land.contains(&id) || index.definition(id).is_some_and(|d| d.kind == "land");
    // An absorbed sea province is island land after the write, whatever its old row says.
    let is_sea = |id: i64| !partition.absorbed.contains(&id) && index.definition(id).is_some_and(|d| d.kind == "sea");
    let mut coastal = Coastal { new_land: BTreeSet::new(), sea: BTreeMap::new() };
    let neighbours = |p: usize| {
        let (x, y) = (p % width, p / width);
        let right = if x + 1 == width { p + 1 - width } else { p + 1 };
        let left = if x == 0 { p + width - 1 } else { p - 1 };
        [Some(left), Some(right), (y > 0).then(|| p - width), (y + 1 < height).then_some(p + width)]
    };
    // A fast range test before the set: new ids are contiguous, absorbed ones may lie below them.
    let first = partition.provinces.iter().map(|p| p.id).min().unwrap_or(0);
    let last = partition.provinces.iter().map(|p| p.id).max().unwrap_or(-1);
    for (p, &id) in partition.ids.iter().enumerate() {
        let id = i64::from(id);
        if id < first || id > last || !new_land.contains(&id) || coastal.new_land.contains(&id) {
            continue;
        }
        if neighbours(p).into_iter().flatten().any(|q| is_sea(i64::from(partition.ids[q]))) {
            coastal.new_land.insert(id);
        }
    }
    for (&id, scan) in affected {
        // An absorbed sea province is island land now; its flag is set with the new land's.
        if partition.absorbed.contains(&id) {
            continue;
        }
        let Some(definition) = index.definition(id) else { continue };
        let mut derived = false;
        'scan: for y in scan.min_y as usize..=scan.max_y as usize {
            for x in scan.min_x as usize..=scan.max_x as usize {
                let p = y * width + x;
                if i64::from(partition.ids[p]) == id && neighbours(p).into_iter().flatten().any(|q| is_land(i64::from(partition.ids[q]))) {
                    derived = true;
                    break 'scan;
                }
            }
        }
        if derived != definition.coastal {
            coastal.sea.insert(id, derived);
        }
    }
    coastal
}

#[cfg(test)]
mod tests {
    use super::erode_spurs;

    /// The map check's one-pixel corridor: same piece left and right but not above and below, or
    /// the other way round.
    fn corridors(pixel: &[i32], ww: usize, wh: usize) -> usize {
        let mut n = 0;
        for y in 1..wh - 1 {
            for x in 1..ww - 1 {
                let c = pixel[y * ww + x];
                if c < 0 {
                    continue;
                }
                let (l, r) = (pixel[y * ww + x - 1] == c, pixel[y * ww + x + 1] == c);
                let (u, d) = (pixel[(y - 1) * ww + x] == c, pixel[(y + 1) * ww + x] == c);
                if (l && r && !u && !d) || (!l && !r && u && d) {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn a_one_pixel_tail_goes_to_the_piece_around_it() {
        // Piece 0 on the left sends a three-pixel tail into piece 1 on the right (#363 follow-up:
        // the Kircher test island had two such tails).
        let rows = ["0000111111", "0000111111", "0000000111", "0000111111", "0000111111"];
        let (ww, wh) = (10, rows.len());
        let mut pixel: Vec<i32> = rows.iter().flat_map(|r| r.bytes().map(|b| i32::from(b - b'0'))).collect();
        assert!(corridors(&pixel, ww, wh) > 0);
        erode_spurs(&mut pixel, 2, ww, wh);
        assert_eq!(corridors(&pixel, ww, wh), 0, "{pixel:?}");
        assert_eq!(&pixel[2 * ww..3 * ww], &[0, 0, 0, 0, 1, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn a_tail_into_the_sea_stays() {
        // No other land piece beside the tail: eroding it would need the sea, so it stays.
        let mut pixel = vec![0, 0, 0, -1, -1, 0, 0, 0, 0, 0, 0, 0, 0, -1, -1];
        let before = pixel.clone();
        erode_spurs(&mut pixel, 1, 5, 3);
        assert_eq!(pixel, before);
    }
}
