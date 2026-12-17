//! The island's surface and the checks against the existing map (packet T4, new).
//!
//! Every refusal names its reason and stops the operation before anything is generated: a mask
//! over or touching land or a lake, at the map edge, not one piece, a lake on the coast, a sea
//! province that would vanish or split into more pieces than it has, or a pixel whose colour has no definition.

use std::collections::{BTreeMap, HashMap};

use serde_json::json;

use super::request::{AddLandmass, MaskImage};
use crate::model::{MapError, MapIndex};
use crate::parse::bmp::BmpImage;
use crate::relief::grid::{LAKE, LAND, SEA};
use crate::relief::land::{KindRasterOptions, overlay_geography_lakes, rasterize_geography_kind};
use crate::relief::water::LAKE_MINIMUM_PIXELS;

/// Pixels the island keeps from every map edge: the coast ramp, the relief kernel and the
/// east-west seam the province partition cannot cross.
pub const EDGE_MARGIN: u32 = 16;
/// Largest number of province ids a refusal lists.
const LISTED: usize = 20;
/// Largest piece of a sea province the island may cut off and absorb as its own land
/// (`SPECK_PIXELS` of the relief's outline).
pub const SLIVER_PIXELS: usize = crate::relief::land::SPECK_PIXELS;
/// Rounds of sliver absorption before the coast is refused.
const SLIVER_ROUNDS: usize = 8;

pub fn refuse(code: &str, message: impl Into<String>, details: serde_json::Value) -> MapError {
    MapError::new(code, message, details)
}

/// Inclusive pixel bounds of the island.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelBounds {
    pub min_x: u32,
    pub min_y: u32,
    pub max_x: u32,
    pub max_y: u32,
}

impl PixelBounds {
    pub fn grown(self, by: u32, width: u32, height: u32) -> PixelBounds {
        PixelBounds {
            min_x: self.min_x.saturating_sub(by),
            min_y: self.min_y.saturating_sub(by),
            max_x: (self.max_x + by).min(width - 1),
            max_y: (self.max_y + by).min(height - 1),
        }
    }
}

/// What the checks found: the island's bounds and the sea provinces it takes pixels from.
#[derive(Debug)]
pub struct MaskFacts {
    pub bounds: PixelBounds,
    pub land_pixels: usize,
    pub lake_pixels: usize,
    /// Sea province id -> pixels the island takes from it, ascending by id.
    pub taken: BTreeMap<i64, usize>,
    /// Coast slivers the island would cut off from a sea province (absorbed by the caller).
    pub slivers: Vec<usize>,
    /// Cut-off sea pieces of this round and the sea province each pixel moves to.
    pub moves: Vec<(usize, i64)>,
    /// Sliver pixels absorbed into the island's land.
    pub absorbed: usize,
    /// Every sea pixel moved to another sea province: pixel, old province, new province.
    pub moved: Vec<(usize, i64, i64)>,
    /// Sea provinces the island covers whole and absorbs as land (`absorbCoveredSeaProvinces`),
    /// ascending.
    pub absorbed_sea: Vec<i64>,
}

/// The island's surface over the whole map: 0 sea (everything that is not the island), 1 land,
/// 2 lake.
pub fn island_kind(request: &AddLandmass, mask_bytes: &[u8], width: usize, height: usize) -> Result<Vec<u8>, MapError> {
    let geography = &request.geography;
    if geography.frame.width != width || geography.frame.height != height {
        return Err(refuse(
            "MAP_LANDMASS_UNREPRESENTABLE",
            format!(
                "The geography frame is {}x{} but provinces.bmp is {width}x{height}; the island's geography must use the map's own frame",
                geography.frame.width, geography.frame.height
            ),
            json!({ "frame": [geography.frame.width, geography.frame.height], "map": [width, height] }),
        ));
    }
    let options = KindRasterOptions { width, height, seed: request.seed as f64 };
    match &request.mask_image {
        None => {
            if geography.lands.len() != 1 {
                return Err(refuse(
                    "MAP_LANDMASS_UNREPRESENTABLE",
                    format!(
                        "The geography declares {} lands; add_landmass adds exactly one island, so it needs exactly one land (or a mask image and none)",
                        geography.lands.len()
                    ),
                    json!({ "lands": geography.lands.len() }),
                ));
            }
            let mut kind = rasterize_geography_kind(geography, &options);
            close_enclosed_sea(&mut kind, width, height);
            Ok(kind)
        }
        Some(image) => {
            if !geography.lands.is_empty() {
                return Err(refuse(
                    "MAP_LANDMASS_UNREPRESENTABLE",
                    "A mask image and a land polygon both describe the island; give one of them",
                    json!({ "lands": geography.lands.len() }),
                ));
            }
            let mut kind = image_kind(image, mask_bytes, width, height)?;
            overlay_geography_lakes(&mut kind, geography, &options);
            close_enclosed_sea(&mut kind, width, height);
            Ok(kind)
        }
    }
}

/// Sea the island's coast encloses (a pocket the outline's noise or a drawn mask leaves inside
/// the land) would stay part of the surrounding sea province, cut off from the rest of it. As
/// in a new world, a pocket of at least `LAKE_MINIMUM_PIXELS` becomes a lake and a smaller one
/// land. Only pockets inside the island's bounding box are affected.
pub fn close_enclosed_sea(kind: &mut [u8], width: usize, height: usize) {
    let mut bounds: Option<PixelBounds> = None;
    for (pixel, &k) in kind.iter().enumerate() {
        if k != SEA {
            let (x, y) = ((pixel % width) as u32, (pixel / width) as u32);
            bounds = Some(match bounds {
                None => PixelBounds { min_x: x, min_y: y, max_x: x, max_y: y },
                Some(b) => PixelBounds { min_x: b.min_x.min(x), min_y: b.min_y.min(y), max_x: b.max_x.max(x), max_y: b.max_y.max(y) },
            });
        }
    }
    let Some(bounds) = bounds else { return };
    // The sea components of the box grown by one pixel; the one touching the box edge is open sea.
    let frame = bounds.grown(1, width as u32, height as u32);
    let (_, parts) = component_count(kind, width, height, frame, |k| k == SEA);
    for part in parts {
        let open = part.iter().any(|&p| {
            let (x, y) = ((p % width) as u32, (p / width) as u32);
            x <= frame.min_x || x >= frame.max_x || y <= frame.min_y || y >= frame.max_y
        });
        if open {
            continue;
        }
        let fill = if part.len() >= LAKE_MINIMUM_PIXELS { LAKE } else { LAND };
        for p in part {
            kind[p] = fill;
        }
    }
}

/// Whether a mask pixel is land.
type LandTest = Box<dyn Fn(u32, u32) -> bool>;

fn image_kind(image: &MaskImage, bytes: &[u8], width: usize, height: usize) -> Result<Vec<u8>, MapError> {
    if bytes.len() as u64 != image.size || hoi4_core::canonical::sha256_hex(bytes) != image.sha256 {
        return Err(refuse("MAP_SOURCE_STALE", format!("{} changed since it was scanned", image.display_path), json!({})));
    }
    let lower = image.display_path.to_ascii_lowercase();
    let (w, h, land): (u32, u32, LandTest) = if lower.ends_with(".bmp") {
        let bmp = BmpImage::decode(bytes)?;
        let (w, h) = (bmp.width, bmp.height);
        (w, h, Box::new(move |x, y| bmp.rgb_at(x, y).is_ok_and(|c| c.packed() != 0)))
    } else {
        let extension = lower.rsplit('.').next().unwrap_or_default().to_string();
        let decoded = hoi4_texture::decode(bytes, &extension, (width * height) as u64)
            .map_err(|e| refuse("MAP_LANDMASS_UNREPRESENTABLE", format!("{} is not a readable mask image: {e}", image.display_path), json!({})))?;
        let img = decoded.image;
        let (w, h) = (img.width, img.height);
        (
            w,
            h,
            Box::new(move |x, y| {
                let at = ((y * img.width + x) * 4) as usize;
                let p = &img.rgba[at..at + 4];
                p[3] != 0 && (p[0] | p[1] | p[2]) != 0
            }),
        )
    };
    if u64::from(image.x) + u64::from(w) > width as u64 || u64::from(image.y) + u64::from(h) > height as u64 {
        return Err(refuse(
            "MAP_LANDMASS_AT_EDGE",
            format!("The mask image ({w}x{h} at {},{}) reaches past the map ({width}x{height})", image.x, image.y),
            json!({ "x": image.x, "y": image.y, "width": w, "height": h }),
        ));
    }
    let mut kind = vec![SEA; width * height];
    for y in 0..h {
        for x in 0..w {
            if land(x, y) {
                kind[(image.y + y) as usize * width + (image.x + x) as usize] = LAND;
            }
        }
    }
    Ok(kind)
}

fn component_count(kind: &[u8], width: usize, height: usize, bounds: PixelBounds, member: impl Fn(u8) -> bool) -> (usize, Vec<Vec<usize>>) {
    let mut seen = vec![false; width * height];
    let mut parts = Vec::new();
    for y in bounds.min_y as usize..=bounds.max_y as usize {
        for x in bounds.min_x as usize..=bounds.max_x as usize {
            let start = y * width + x;
            if seen[start] || !member(kind[start]) {
                continue;
            }
            let mut part = vec![start];
            seen[start] = true;
            let mut at = 0;
            while at < part.len() {
                let p = part[at];
                at += 1;
                let (px, py) = (p % width, p / width);
                let mut visit = |q: usize| {
                    if !seen[q] && member(kind[q]) {
                        seen[q] = true;
                        part.push(q);
                    }
                };
                // Only inside `bounds`: every caller's members lie in it.
                if px > bounds.min_x as usize {
                    visit(p - 1);
                }
                if px < bounds.max_x as usize {
                    visit(p + 1);
                }
                if py > bounds.min_y as usize {
                    visit(p - width);
                }
                if py < bounds.max_y as usize {
                    visit(p + width);
                }
            }
            parts.push(part);
        }
    }
    (parts.len(), parts)
}

/// Checks the island against the existing map and reports its bounds and the sea it takes.
/// `ids` is the province of every pixel as the earlier rounds left it (the raster's at first);
/// `grown` holds the bounds of the pixels earlier rounds moved to another sea province.
/// With `absorb`, a sea province the island covers whole is absorbed instead of refused.
fn check_against_map(kind: &[u8], ids: &[i32], grown: &BTreeMap<i64, PixelBounds>, index: &MapIndex, absorb: bool) -> Result<MaskFacts, MapError> {
    let raster = index
        .raster
        .as_ref()
        .ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", "The map has no readable provinces.bmp, so an island cannot be placed on it", json!({})))?;
    let (width, height) = (raster.width() as usize, raster.height() as usize);
    let mut bounds: Option<PixelBounds> = None;
    let (mut land_pixels, mut lake_pixels) = (0usize, 0usize);
    for (pixel, &k) in kind.iter().enumerate() {
        if k == SEA {
            continue;
        }
        if k == LAND {
            land_pixels += 1;
        } else {
            lake_pixels += 1;
        }
        let (x, y) = ((pixel % width) as u32, (pixel / width) as u32);
        bounds = Some(match bounds {
            None => PixelBounds { min_x: x, min_y: y, max_x: x, max_y: y },
            Some(b) => PixelBounds { min_x: b.min_x.min(x), min_y: b.min_y.min(y), max_x: b.max_x.max(x), max_y: b.max_y.max(y) },
        });
    }
    let Some(bounds) = bounds.filter(|_| land_pixels > 0) else {
        return Err(refuse("MAP_LANDMASS_TOO_SMALL", "The island has no land pixels after rasterising its outline", json!({})));
    };
    let (w, h) = (width as u32, height as u32);
    if bounds.min_x < EDGE_MARGIN || bounds.min_y < EDGE_MARGIN || bounds.max_x + EDGE_MARGIN >= w || bounds.max_y + EDGE_MARGIN >= h {
        return Err(refuse(
            "MAP_LANDMASS_AT_EDGE",
            format!("The island reaches within {EDGE_MARGIN} pixels of the map edge; keep it inside the map"),
            json!({ "bounds": [bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y], "margin": EDGE_MARGIN }),
        ));
    }
    // Over or touching existing land or lakes, or on pixels without a definition.
    let is_sea_province = |id: i32| -> Option<bool> { index.definition(i64::from(id)).map(|d| d.kind == "sea") };
    let mut over: Vec<i64> = Vec::new();
    let mut touching: Vec<i64> = Vec::new();
    let mut undefined = 0usize;
    let mut taken: BTreeMap<i64, usize> = BTreeMap::new();
    for y in bounds.min_y as usize..=bounds.max_y as usize {
        for x in bounds.min_x as usize..=bounds.max_x as usize {
            let pixel = y * width + x;
            if kind[pixel] == SEA {
                continue;
            }
            let id = ids[pixel];
            match is_sea_province(id) {
                None => undefined += 1,
                Some(false) => over.push(i64::from(id)),
                Some(true) => *taken.entry(i64::from(id)).or_default() += 1,
            }
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    let other = ids[ny as usize * width + nx as usize];
                    if is_sea_province(other) == Some(false) {
                        touching.push(i64::from(other));
                    }
                }
            }
        }
    }
    if undefined > 0 {
        return Err(refuse(
            "MAP_LANDMASS_SOURCE_UNSAFE",
            format!("{undefined} island pixel(s) lie on provinces.bmp colours with no definition; repair the map before adding land"),
            json!({ "pixels": undefined }),
        ));
    }
    for list in [&mut over, &mut touching] {
        list.sort_unstable();
        list.dedup();
    }
    if !over.is_empty() || !touching.is_empty() {
        let listed: Vec<i64> = over.iter().chain(touching.iter()).copied().collect::<std::collections::BTreeSet<_>>().into_iter().take(LISTED).collect();
        return Err(refuse(
            "MAP_LANDMASS_OVER_LAND",
            format!(
                "The island {} existing land or lake provinces ({}); it must lie in open sea with at least one sea pixel between it and any existing land",
                if over.is_empty() { "touches" } else { "covers" },
                listed.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
            ),
            json!({ "covered": over.iter().take(LISTED).collect::<Vec<_>>(), "touched": touching.iter().take(LISTED).collect::<Vec<_>>() }),
        ));
    }
    // One piece of land; lakes inside it.
    let (land_parts, _) = component_count(kind, width, height, bounds, |k| k == LAND);
    if land_parts != 1 {
        return Err(refuse(
            "MAP_LANDMASS_NOT_ONE_PIECE",
            format!("The island's land is {land_parts} separate pieces; add_landmass adds one connected island (one call per island)"),
            json!({ "pieces": land_parts }),
        ));
    }
    let (_, lakes) = component_count(kind, width, height, bounds, |k| k == LAKE);
    for lake in &lakes {
        let coastal = lake.iter().any(|&p| {
            let (x, y) = (p % width, p / width);
            [p - 1, p + 1, p - width, p + width].into_iter().zip([x > 0, x + 1 < width, y > 0, y + 1 < height]).any(|(q, ok)| ok && kind[q] == SEA)
        });
        if coastal {
            let p = lake[0];
            return Err(refuse(
                "MAP_LANDMASS_UNREPRESENTABLE",
                format!("A lake of the island touches the sea at pixel {},{}; a lake must lie inside the island's land", p % width, p / width),
                json!({ "x": p % width, "y": p / width }),
            ));
        }
    }
    // Every sea province the island takes pixels from keeps at least one piece. A piece the island
    // cuts off from the province's main body is either a sliver at the new coast, which becomes
    // the island's land as specks do in a new world's outline, or goes to the neighbouring sea
    // province it borders most; no province changes its strategic region either way.
    let region_of: HashMap<i64, i64> = index.regions.iter().flat_map(|r| r.provinces.iter().map(move |&p| (p, r.id))).collect();
    let mut slivers: Vec<usize> = Vec::new();
    let mut moves: Vec<(usize, i64)> = Vec::new();
    let mut absorbed_sea: Vec<i64> = Vec::new();
    for &id in taken.keys() {
        let Some(geometry) = raster.geometry(id) else { continue };
        let mut scan = PixelBounds { min_x: geometry.min_x, min_y: geometry.min_y, max_x: geometry.max_x, max_y: geometry.max_y };
        if let Some(extra) = grown.get(&id) {
            scan = PixelBounds {
                min_x: scan.min_x.min(extra.min_x),
                min_y: scan.min_y.min(extra.min_y),
                max_x: scan.max_x.max(extra.max_x),
                max_y: scan.max_y.max(extra.max_y),
            };
        }
        // 1 where the province is now, 2 where it stays after the island.
        let mut membership = vec![0u8; width * height];
        let mut remaining = 0usize;
        let mut under_lake = 0usize;
        for y in scan.min_y as usize..=scan.max_y as usize {
            for x in scan.min_x as usize..=scan.max_x as usize {
                let p = y * width + x;
                if i64::from(ids[p]) == id {
                    membership[p] = if kind[p] == SEA { 2 } else { 1 };
                    remaining += usize::from(kind[p] == SEA);
                    under_lake += usize::from(kind[p] == LAKE);
                }
            }
        }
        if remaining == 0 {
            if !absorb {
                return Err(refuse(
                    "MAP_LANDMASS_SEA_SPLIT",
                    format!(
                        "The island covers all of sea province {id}; the island would remove it, which changes its strategic region. Move or reshape the island, or set absorbCoveredSeaProvinces to make the province island land"
                    ),
                    json!({ "province": id }),
                ));
            }
            if under_lake > 0 {
                return Err(refuse(
                    "MAP_LANDMASS_UNREPRESENTABLE",
                    format!(
                        "Sea province {id}, which the island covers whole, lies partly under one of the island's lakes; an absorbed province must lie under land"
                    ),
                    json!({ "province": id, "lakePixels": under_lake }),
                ));
            }
            absorbed_sea.push(id);
            continue;
        }
        let (before, _) = component_count(&membership, width, height, scan, |k| k != 0);
        let (after, pieces) = component_count(&membership, width, height, scan, |k| k == 2);
        if after <= before {
            continue;
        }
        let mut by_size: Vec<&Vec<usize>> = pieces.iter().collect();
        by_size.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
        for part in by_size.into_iter().skip(before) {
            if part.len() <= SLIVER_PIXELS {
                slivers.extend(part.iter().copied());
                continue;
            }
            // The sea province the piece borders along most pixel edges; in the same strategic
            // region first, then the lower id.
            let mut border: BTreeMap<i64, usize> = BTreeMap::new();
            for &p in part {
                let (x, y) = (p % width, p / width);
                for (q, ok) in [(p.wrapping_sub(1), x > 0), (p + 1, x + 1 < width), (p.wrapping_sub(width), y > 0), (p + width, y + 1 < height)] {
                    if !ok || kind[q] != SEA {
                        continue;
                    }
                    let other = i64::from(ids[q]);
                    if other != id && is_sea_province(ids[q]) == Some(true) {
                        *border.entry(other).or_default() += 1;
                    }
                }
            }
            let home = region_of.get(&id);
            let same = |k: &i64| region_of.get(k) == home;
            let Some((&to, _)) = border.iter().max_by(|a, b| (a.1, same(a.0), std::cmp::Reverse(*a.0)).cmp(&(b.1, same(b.0), std::cmp::Reverse(*b.0)))) else {
                let p = part[0];
                return Err(refuse(
                    "MAP_LANDMASS_SEA_SPLIT",
                    format!(
                        "The island would cut {} pixels at {},{} off sea province {id}, and no other sea province borders them; move or reshape the island",
                        part.len(),
                        p % width,
                        p / width
                    ),
                    json!({ "province": id, "pixels": part.len(), "x": p % width, "y": p / width }),
                ));
            };
            moves.extend(part.iter().map(|&p| (p, to)));
        }
    }
    Ok(MaskFacts { bounds, land_pixels, lake_pixels, taken, slivers, moves, absorbed: 0, moved: Vec::new(), absorbed_sea })
}

/// Checks the island against the map, absorbing the coast slivers it would cut off from sea
/// provinces into its land and moving larger cut-off pieces to a neighbouring sea province, until
/// a round changes nothing. Returns the facts and the province of every pixel afterwards.
pub fn settle_against_map(kind: &mut [u8], index: &MapIndex, absorb: bool) -> Result<(MaskFacts, Vec<i32>), MapError> {
    let raster = index.raster.as_ref().ok_or_else(|| refuse("MAP_LANDMASS_SOURCE_UNSAFE", "The map has no readable provinces.bmp", json!({})))?;
    let width = raster.width() as usize;
    let mut ids = raster.inner.province_ids.clone();
    let mut grown: BTreeMap<i64, PixelBounds> = BTreeMap::new();
    let mut moved: BTreeMap<usize, (i64, i64)> = BTreeMap::new();
    let mut absorbed = 0usize;
    for _ in 0..SLIVER_ROUNDS {
        let mut facts = check_against_map(kind, &ids, &grown, index, absorb)?;
        if facts.slivers.is_empty() && facts.moves.is_empty() {
            facts.absorbed = absorbed;
            facts.moved = moved.into_iter().filter(|(_, (from, to))| from != to).map(|(p, (from, to))| (p, from, to)).collect();
            return Ok((facts, ids));
        }
        absorbed += facts.slivers.len();
        for &p in &facts.slivers {
            kind[p] = LAND;
            moved.remove(&p);
        }
        for &(p, to) in &facts.moves {
            let from = i64::from(raster.id_at(p));
            moved.entry(p).or_insert((from, to)).1 = to;
            ids[p] = to as i32;
            let (x, y) = ((p % width) as u32, (p / width) as u32);
            let entry = grown.entry(to).or_insert(PixelBounds { min_x: x, min_y: y, max_x: x, max_y: y });
            *entry = PixelBounds { min_x: entry.min_x.min(x), min_y: entry.min_y.min(y), max_x: entry.max_x.max(x), max_y: entry.max_y.max(y) };
        }
    }
    Err(refuse(
        "MAP_LANDMASS_SEA_SPLIT",
        format!("The island's coast keeps cutting pieces off sea provinces after {SLIVER_ROUNDS} repairs; smooth or move the island"),
        json!({ "absorbed": absorbed }),
    ))
}
