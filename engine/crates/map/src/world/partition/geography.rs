//! Ported from `src/hoi4_agent_tools/map/partition-geography.ts` (packet at5-map-world).
//!
//! Geography inputs of the partition (ADR 0058): the named regions and seas of the model become
//! the `regionId` plane and the region table (with the density each asks for), and every range
//! that declares itself a wall or an impassable barrier becomes a barrier line no province may
//! straddle. Relief, rivers, fertility and terrain classes stay as the caller computed them.

use serde_json::json;

use super::fields::{PARTITION_KIND, PartitionFields, PartitionRegion, PartitionRegionKind, WALL_SIDE};
use super::tuning::js_max;
use crate::model::MapError;
use crate::relief::fields::{BARRIER_CREST, BARRIER_FORT_LINE, BARRIER_WALL, BarrierField};
use crate::relief::geography::{
    RangeBarrier, RangeProfile, RasterGrid, ResolvedArea, ResolvedGeography, ResolvedRange, RowStrip, clear_band_strip, create_band_strip,
    for_each_polyline_pixel, rasterize_band_strip, row_strips, scan_area_strip,
};

/// Pixels written by one range path per side: three pixels wide, so no 4-connected path crosses.
const WALL_HALF_WIDTH: i64 = 1;

/// Rows per rasterisation strip in the TS default.
const DEFAULT_STRIP_ROWS: usize = 256;

/// `GeographyPartitionOptions`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GeographyPartitionOptions {
    /// Rows per rasterisation strip. Default 256.
    pub strip_rows: Option<usize>,
}

/// Return `fields` with `region_id`, `regions` and `barrier` taken from the resolved geography.
/// Land regions are written on land pixels and named seas on sea pixels, so a lake is never part
/// of a region by itself. Overlapping areas resolve in id order, later ids winning; ids are the
/// 1-based position in the sorted list of regions that have an area, followed by the seas. The
/// TS returns a new object that shares the planes it does not change; this takes `fields` and
/// hands the same planes back.
pub fn partition_fields_from_geography(mut fields: PartitionFields, geography: &ResolvedGeography, options: &GeographyPartitionOptions) -> PartitionFields {
    let (width, height) = (fields.width, fields.height);
    let grid = RasterGrid { width, height };
    let strip_rows = options.strip_rows.unwrap_or(DEFAULT_STRIP_ROWS);
    let mut table: Vec<PartitionRegion> = Vec::new();
    let mut areas: Vec<(u32, &ResolvedArea)> = Vec::new();
    let mut sea_areas: Vec<(u32, &ResolvedArea)> = Vec::new();
    let mut next: u32 = 1;
    for region in &geography.regions {
        let Some(area) = &region.area else { continue };
        table.push(PartitionRegion {
            id: next,
            name: region.name.clone(),
            kind: PartitionRegionKind::Land,
            province_area_px: region.province_area_px,
            provinces_per_state: region.provinces_per_state,
        });
        areas.push((next, area));
        next += 1;
    }
    for sea in &geography.seas {
        if next > 65_535 {
            break;
        }
        table.push(PartitionRegion { id: next, name: sea.name.clone(), kind: PartitionRegionKind::Sea, province_area_px: None, provinces_per_state: None });
        sea_areas.push((next, &sea.area));
        next += 1;
    }
    {
        let kind = &fields.kind;
        let region_id = &mut fields.region_id;
        for strip in row_strips(grid, strip_rows) {
            for (id, area) in &areas {
                // `regionId[...] = id` of a `Uint16Array`: ToUint16.
                let id = *id as u16;
                scan_area_strip(area, grid, strip, |y, x0, x1| {
                    let row = y * width;
                    for x in x0..x1 {
                        if kind[row + x] == PARTITION_KIND.land {
                            region_id[row + x] = id;
                        }
                    }
                });
            }
            for (id, area) in &sea_areas {
                let id = *id as u16;
                scan_area_strip(area, grid, strip, |y, x0, x1| {
                    let row = y * width;
                    for x in x0..x1 {
                        if kind[row + x] == PARTITION_KIND.sea {
                            region_id[row + x] = id;
                        }
                    }
                });
            }
        }
    }
    let whole = RowStrip { y0: 0, y1: height };
    let walls: Vec<&ResolvedRange> =
        geography.ranges.iter().filter(|range| range.profile == RangeProfile::Wall || range.barrier == RangeBarrier::Impassable).collect();
    for range in &walls {
        let barrier = &mut fields.barrier;
        for_each_polyline_pixel(&range.path, grid, whole, |x, y, _t| {
            for dy in -WALL_HALF_WIDTH..=WALL_HALF_WIDTH {
                for dx in -WALL_HALF_WIDTH..=WALL_HALF_WIDTH {
                    if dx.abs() + dy.abs() > WALL_HALF_WIDTH {
                        continue;
                    }
                    let yy = y as i64 + dy;
                    if yy < 0 || yy >= height as i64 {
                        continue;
                    }
                    barrier[yy as usize * width + (x as i64 + dx + width as i64) as usize % width] = 255;
                }
            }
        });
    }
    if !walls.is_empty() {
        fields.wall_side = Some(wall_side_field(&walls, grid, strip_rows));
    }
    fields.regions = Some(table);
    fields
}

/// The widest reach of a wall's side field in pixels.
const WALL_REACH_LIMIT_PX: f64 = 128.0;

/// Reach of a wall's side field in pixels: past the barrier band the synthesis draws for it (the
/// range footprint, displaced a little by the crest wander), so every band pixel has a side.
fn wall_reach_px(range: &ResolvedRange, width: usize) -> f64 {
    let mut half_width_px = 0.0;
    for half in &range.path.half_width {
        half_width_px = js_max(half_width_px, half * width as f64);
    }
    f64::min(WALL_REACH_LIMIT_PX, (3.0 * half_width_px).ceil() + 8.0)
}

/// The side of the nearest wall line for every pixel within its reach (`WALL_SIDE`). Beyond the
/// ends of an open line there is no side, so provinces may join around the end of a wall.
fn wall_side_field(walls: &[&ResolvedRange], grid: RasterGrid, strip_rows: usize) -> Vec<u8> {
    let width = grid.width;
    let mut side = vec![0u8; width * grid.height];
    let mut nearest = vec![f32::INFINITY; width * grid.height];
    for strip in row_strips(grid, strip_rows) {
        let mut band = create_band_strip(grid, strip);
        for range in walls {
            clear_band_strip(&mut band);
            rasterize_band_strip(&range.path, grid, strip, wall_reach_px(range, width), &mut band);
            let open = !range.path.closed;
            for cell in 0..band.distance.len() {
                let distance = band.distance[cell];
                if distance == f32::INFINITY {
                    continue;
                }
                let t = band.t[cell];
                if open && (t <= 0.0 || t >= 1.0) {
                    continue;
                }
                let p = strip.y0 * width + cell;
                if distance >= nearest[p] {
                    continue;
                }
                nearest[p] = distance;
                let s = band.side[cell];
                side[p] = if s == 0 {
                    WALL_SIDE.line
                } else if s < 0 {
                    WALL_SIDE.left
                } else {
                    WALL_SIDE.right
                };
            }
        }
    }
    side
}

/// Strength each model-drawn line of the terrain synthesis gives the partition's barrier plane.
const TERRAIN_LINE_STRENGTH: [(u8, u8); 3] = [(BARRIER_WALL, 255), (BARRIER_FORT_LINE, 180), (BARRIER_CREST, 150)];

/// Return `fields` with the lines the terrain synthesis drew from the model (ADR 0056) raised in
/// its `barrier` plane: a wall outside its pass gaps at 255 (a hard line no province straddles), a
/// fort line at 180 and a range crest at 150. Rivers and steep ground are left to the
/// `river_distance`, `slope` and `ridge` planes, which already carry them, so they do not count
/// twice. A stronger value already in the plane is kept.
pub fn partition_fields_with_terrain_lines(mut fields: PartitionFields, lines: &BarrierField) -> Result<PartitionFields, MapError> {
    let (width, height) = (fields.width, fields.height);
    if lines.width != width || lines.height != height {
        return Err(MapError::new(
            "MAP_PARTITION_FIELDS_INVALID",
            "The terrain barrier field does not match the partition dimensions",
            json!({ "width": width, "height": height, "barrier": { "width": lines.width, "height": lines.height } }),
        ));
    }
    for p in 0..fields.barrier.len() {
        let sources = lines.sources[p];
        if sources == 0 {
            continue;
        }
        for (flag, strength) in TERRAIN_LINE_STRENGTH {
            if (sources & flag) != 0 && strength > fields.barrier[p] {
                fields.barrier[p] = strength;
            }
        }
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::super::fields::{PartitionBitmapInput, assert_partition_fields, partition_fields_from_bitmaps};
    use super::*;
    use crate::relief::fields::{BARRIER_RIVER, BARRIER_STEEP};
    use crate::relief::geography::{GeographyFrame, RangeTag, RegionTag, ResolvedPolyline, ResolvedRegion, ResolvedRing, ResolvedSea, SeaKind, SeaTag};

    const W: usize = 64;
    const H: usize = 48;

    fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> ResolvedArea {
        let ring = ResolvedRing::oriented(vec![x0, x1, x1, x0], vec![y0, y0, y1, y1], true);
        ResolvedArea::from_rings(vec![ring], Vec::new()).unwrap()
    }

    fn region(id: &str, name: &str, area: Option<ResolvedArea>) -> ResolvedRegion {
        ResolvedRegion {
            id: id.into(),
            kind: RegionTag,
            name: Some(name.into()),
            tags: Vec::new(),
            note: None,
            area,
            land_ids: Vec::new(),
            terrain: None,
            provinces_per_state: None,
            province_area_px: None,
            impassable: None,
        }
    }

    fn range(id: &str, x: f64, profile: RangeProfile, barrier: RangeBarrier, frame: GeographyFrame) -> ResolvedRange {
        ResolvedRange {
            id: id.into(),
            kind: RangeTag,
            name: None,
            tags: Vec::new(),
            note: None,
            path: ResolvedPolyline::new(vec![x, x], vec![0.1, 0.9], vec![0.01, 0.01], vec![0.5, 0.5], false, frame),
            profile,
            asymmetry: 0.0,
            snowline: None,
            spurs: 0.0,
            barrier,
            pass_ids: Vec::new(),
        }
    }

    fn resolved() -> ResolvedGeography {
        let frame = GeographyFrame { width: 512, height: 256 };
        let mut geography = ResolvedGeography::empty(frame);
        geography.seas.push(ResolvedSea {
            id: "outer_sea".into(),
            kind: SeaTag,
            name: Some("Outer Sea".into()),
            tags: Vec::new(),
            note: None,
            area: rectangle(0.0, 0.0, 1.0, 1.0),
            depth_class: "deep".into(),
            ice: 0.0,
            sea_kind: SeaKind::Sea,
        });
        // `resolveGeography` lists the regions sorted by id.
        geography.regions.push(region("east", "East", Some(rectangle(0.5, 0.0, 1.0, 1.0))));
        geography.regions.push(region("unplaced", "Unplaced", None));
        let mut west = region("west", "West", Some(rectangle(0.0, 0.0, 0.5, 1.0)));
        west.province_area_px = Some(90.0);
        west.provinces_per_state = Some([3.0, 5.0, 8.0]);
        geography.regions.push(west);
        geography.ranges.push(range("soft", 0.7, RangeProfile::Ridge, RangeBarrier::None, frame));
        geography.ranges.push(range("wall", 0.3, RangeProfile::Wall, RangeBarrier::Impassable, frame));
        geography
    }

    #[test]
    fn writes_the_regions_the_named_sea_and_the_wall_onto_the_planes() {
        let mut kind = vec![0u8; 512 * 256];
        for y in 51..205 {
            for x in 52..460 {
                kind[y * 512 + x] = 1;
            }
        }
        let fields = partition_fields_from_bitmaps(&PartitionBitmapInput { width: 512, height: 256, kind: &kind, ..Default::default() });
        let next = partition_fields_from_geography(fields.clone(), &resolved(), &GeographyPartitionOptions::default());
        assert!(assert_partition_fields(&next).is_ok());
        let regions = next.regions.clone().unwrap();
        let named = |name: &str| regions.iter().find(|region| region.name.as_deref() == Some(name)).unwrap().clone();
        let (west, east, sea) = (named("West"), named("East"), named("Outer Sea"));
        assert_eq!(west.kind, PartitionRegionKind::Land);
        assert_eq!(west.province_area_px, Some(90.0));
        assert_eq!(west.provinces_per_state, Some([3.0, 5.0, 8.0]));
        assert_eq!(sea.kind, PartitionRegionKind::Sea);
        // A region without an area is not in the table: ids run East, West, then the sea.
        assert_eq!((east.id, west.id, sea.id), (1, 2, 3));
        // Land pixels get the land regions, sea pixels the sea, nothing is mixed.
        assert_eq!(u32::from(next.region_id[100 * 512 + 100]), west.id);
        assert_eq!(u32::from(next.region_id[100 * 512 + 400]), east.id);
        assert_eq!(u32::from(next.region_id[10 * 512 + 10]), sea.id);
        // The wall is a barrier line three pixels thick; the soft range is not drawn.
        let wall_x = (0.3f64 * 512.0).round() as usize;
        assert_eq!(next.barrier[100 * 512 + wall_x], 255);
        assert_eq!(next.barrier[100 * 512 + wall_x - 1], 255);
        assert_eq!(next.barrier[100 * 512 + (0.7f64 * 512.0).round() as usize], 0);
        // The wall carries a side plane: the right of its direction of travel (north to south) is west.
        let side = next.wall_side.as_ref().unwrap();
        assert_eq!(side[100 * 512 + 140], WALL_SIDE.right);
        assert_eq!(side[100 * 512 + 165], WALL_SIDE.left);
        // The input planes are untouched copies: the original fields have no regions or walls.
        assert!(fields.region_id.iter().all(|value| *value == 0));
        assert!(fields.barrier.iter().all(|value| *value == 0));
    }

    fn lines(width: usize, height: usize, entries: &[(usize, u8, u8)]) -> BarrierField {
        let mut strength = vec![0u8; width * height];
        let mut sources = vec![0u8; width * height];
        for (pixel, flags, value) in entries {
            sources[*pixel] = *flags;
            strength[*pixel] = *value;
        }
        BarrierField { width, height, strength, sources }
    }

    fn land_fields() -> PartitionFields {
        let kind = vec![1u8; W * H];
        partition_fields_from_bitmaps(&PartitionBitmapInput { width: W, height: H, kind: &kind, ..Default::default() })
    }

    #[test]
    fn raises_walls_fort_lines_and_crests_and_leaves_rivers_and_steep_ground_to_their_planes() {
        let mut fields = land_fields();
        fields.barrier[5] = 200;
        let next = partition_fields_with_terrain_lines(
            fields.clone(),
            &lines(
                W,
                H,
                &[
                    (1, BARRIER_WALL, 255),
                    (2, BARRIER_FORT_LINE, 180),
                    (3, BARRIER_CREST | BARRIER_RIVER, 212),
                    (4, BARRIER_RIVER, 212),
                    (5, BARRIER_CREST, 150),
                    (6, BARRIER_STEEP, 200),
                ],
            ),
        )
        .unwrap();
        assert_eq!(&next.barrier[0..7], &[0, 255, 180, 150, 0, 200, 0]);
        // The input plane is not modified and every other plane is the same.
        assert_eq!(fields.barrier[1], 0);
        assert_eq!(next.river_distance, fields.river_distance);
        assert!(assert_partition_fields(&next).is_ok());
    }

    #[test]
    fn refuses_a_barrier_field_of_another_size() {
        let error = partition_fields_with_terrain_lines(land_fields(), &lines(W / 2, H / 2, &[])).unwrap_err();
        assert_eq!(error.code, "MAP_PARTITION_FIELDS_INVALID");
        assert_eq!(error.message, "The terrain barrier field does not match the partition dimensions");
    }
}
