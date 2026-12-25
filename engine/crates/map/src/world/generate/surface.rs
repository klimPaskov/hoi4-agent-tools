//! Ported from `src/hoi4_agent_tools/map/world.ts` (lines 273 to 811 and 1013 to 1154): the raster
//! helpers, the generated surface, the province budget, the surface of a geography world, the
//! `areaByRow` and terrain summary notes, the realm pins and impassable land helpers, and
//! `finishImpassableStates`.
//!
//! The code of `generateWorld` itself is [`super`]; the passes it shares with `add_landmass` are in
//! [`crate::relief::classify`].

use std::collections::HashSet;

use serde_json::{Value, json};

use super::numeric::hypot2;
use crate::model::{MapError, OrderedMap};
use crate::parse::text::{js_number, json_number};
use crate::positions::to_fixed;
use crate::relief::classify::{LAKE, LAND, SEA, WorldNote};
use crate::relief::context::WorldContext;
use crate::relief::geography::{RasterGrid, ResolvedGeography, row_strips, scan_area_strip};
use crate::relief::land::{KindRasterOptions, overlay_geography_lakes, rasterize_geography_kind};
use crate::relief::math::js_round;
use crate::relief::noise::fractal;
use crate::relief::provinces::WorldProvinces;
use crate::relief::terrain::SynthesizedTerrain;
use crate::world::partition::tuning::{PARTITION_PROVINCE_ERROR, PARTITION_PROVINCE_WARNING, area_row_factor};
use crate::world::spec::{WorldPoint, WorldRealms, WorldSpec};

use super::external::ReferenceWorldRaster;

// ---------------------------------------------------------------------------------------------
// Raster helpers

/// The four neighbours of a pixel that lie inside the grid, in the order left, right, up, down,
/// with their count (`neighbors4`).
pub fn neighbors4(width: usize, height: usize, pixel: usize) -> ([usize; 4], usize) {
    let x = pixel % width;
    let y = (pixel - x) / width;
    let mut result = [0usize; 4];
    let mut count = 0;
    if x > 0 {
        result[count] = pixel - 1;
        count += 1;
    }
    if x + 1 < width {
        result[count] = pixel + 1;
        count += 1;
    }
    if y > 0 {
        result[count] = pixel - width;
        count += 1;
    }
    if y + 1 < height {
        result[count] = pixel + width;
        count += 1;
    }
    (result, count)
}

/// The result of [`components`].
#[derive(Clone, Debug)]
pub struct Components {
    /// Component of each pixel.
    pub component: Vec<i32>,
    pub sizes: Vec<usize>,
    /// The value every component holds.
    pub values: Vec<u8>,
}

/// Connected components of equal values (`components`); returns the component of each pixel and
/// their sizes.
pub fn components(values: &[u8], width: usize, height: usize) -> Components {
    let mut component = vec![-1i32; values.len()];
    let mut sizes: Vec<usize> = Vec::new();
    let mut kinds: Vec<u8> = Vec::new();
    let mut queue = vec![0i32; values.len()];
    for start in 0..values.len() {
        if component[start] != -1 {
            continue;
        }
        let id = sizes.len() as i32;
        let mut head = 0;
        let mut tail = 0;
        queue[tail] = start as i32;
        tail += 1;
        component[start] = id;
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            let (next_pixels, count) = neighbors4(width, height, pixel);
            for &next in &next_pixels[..count] {
                if component[next] == -1 && values[next] == values[start] {
                    component[next] = id;
                    queue[tail] = next as i32;
                    tail += 1;
                }
            }
        }
        sizes.push(tail);
        kinds.push(values[start]);
    }
    Components { component, sizes, values: kinds }
}

/// `pointInPolygon`: even-odd test of a point against a ring.
pub fn point_in_polygon(x: f64, y: f64, points: &[WorldPoint]) -> bool {
    let mut inside = false;
    let mut previous = points.len().wrapping_sub(1);
    for index in 0..points.len() {
        let a = points[index];
        let b = points[previous];
        if (a.y > y) != (b.y > y) && x < ((b.x - a.x) * (y - a.y)) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        previous = index;
    }
    inside
}

// ---------------------------------------------------------------------------------------------
// Land, water and height

/// `Surface`: the land kind, elevation and moisture of every pixel.
#[derive(Clone, Debug)]
pub struct Surface {
    pub kind: Vec<u8>,
    pub elevation: Vec<f32>,
    pub moisture: Vec<f32>,
}

struct Centre {
    x: f64,
    y: f64,
    radius: f64,
}

/// `generateSurface`: continents as seeded blobs plus noise, at the requested coverage.
pub fn generate_surface(spec: &WorldSpec, land_province_pixels: f64, random: &mut crate::relief::clusters::Random) -> Surface {
    let (width, height) = (spec.width, spec.height);
    let total = width * height;
    let mut elevation = vec![0f32; total];
    let mut moisture = vec![0f32; total];
    let mut kind = vec![0u8; total];
    let (fw, fh) = (width as f64, height as f64);
    let margin = 4f64.max(js_round(fw * 0.02));
    let polar = 4f64.max(js_round(fh * 0.05));
    let scale = fw.max(fh) / 6.0;
    let continents = spec.continents.max(1);
    let mut centers: Vec<Centre> = Vec::with_capacity(continents);
    for _ in 0..continents {
        let x = margin * 3.0 + random.next() * (fw - margin * 6.0);
        let y = polar * 3.0 + random.next() * (fh - polar * 6.0);
        let radius = (0.55 + random.next() * 0.6) * ((fw * fh * spec.land_coverage) / (continents as f64).max(1.0) / std::f64::consts::PI).sqrt();
        centers.push(Centre { x, y, radius });
    }
    for y in 0..height {
        for x in 0..width {
            let pixel = y * width + x;
            let mut blob = 0f64;
            for center in &centers {
                let distance = hypot2(x as f64 - center.x, y as f64 - center.y) / center.radius;
                blob = blob.max((-distance * distance * 1.4).exp());
            }
            let noise = fractal(spec.seed, x as f64, y as f64, scale, 5);
            elevation[pixel] = (if spec.land_polygons.is_none() { blob * 0.65 + noise * 0.55 } else { noise }) as f32;
            moisture[pixel] = fractal(spec.seed + 7919.0, x as f64, y as f64, scale * 0.8, 4) as f32;
        }
    }
    if let Some(polygons) = &spec.land_polygons {
        for y in 0..height {
            for x in 0..width {
                if polygons.iter().any(|polygon| point_in_polygon(x as f64 + 0.5, y as f64 + 0.5, polygon)) {
                    kind[y * width + x] = LAND;
                }
            }
        }
    } else {
        // The land threshold that gives the requested coverage.
        let mut sorted = elevation.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let at = ((total as f64) * (1.0 - spec.land_coverage)).floor().min(total as f64 - 1.0);
        let threshold = if at >= 0.0 { sorted.get(at as usize).copied() } else { None };
        for pixel in 0..total {
            kind[pixel] = if threshold.is_some_and(|t| elevation[pixel] >= t) { LAND } else { SEA };
        }
    }
    // Keep the wrapping east-west seam and the polar rows at sea, so no land touches an edge.
    for y in 0..height {
        for x in 0..width {
            if (x as f64) < margin || x as f64 >= fw - margin || (y as f64) < polar || y as f64 >= fh - polar {
                kind[y * width + x] = SEA;
            }
        }
    }
    // Tiny islands sink; enclosed water becomes land when small and a lake when large.
    let parts = components(&kind, width, height);
    let minimum_island = 40f64.max(js_round(land_province_pixels / 4.0));
    let mut ocean: HashSet<i32> = HashSet::new();
    for x in 0..width {
        ocean.insert(parts.component[x]);
    }
    for pixel in 0..total {
        let part = parts.component[pixel] as usize;
        if kind[pixel] == LAND && (parts.sizes[part] as f64) < minimum_island {
            kind[pixel] = SEA;
        } else if kind[pixel] == SEA && !ocean.contains(&(part as i32)) {
            kind[pixel] = if (parts.sizes[part] as f64) < land_province_pixels * 1.5 { LAND } else { LAKE };
        }
    }
    // Normalised land height above the coast, and sea depth below it.
    let mut coast_distance = vec![-1i32; total];
    let mut queue = vec![0usize; total];
    let mut head = 0;
    let mut tail = 0;
    for pixel in 0..total {
        if kind[pixel] == LAND {
            let (next_pixels, count) = neighbors4(width, height, pixel);
            if next_pixels[..count].iter().any(|&next| kind[next] != LAND) {
                coast_distance[pixel] = 0;
                queue[tail] = pixel;
                tail += 1;
            }
        }
    }
    while head < tail {
        let pixel = queue[head];
        head += 1;
        let (next_pixels, count) = neighbors4(width, height, pixel);
        for &next in &next_pixels[..count] {
            if coast_distance[next] == -1 {
                coast_distance[next] = coast_distance[pixel] + 1;
                queue[tail] = next;
                tail += 1;
            }
        }
    }
    for pixel in 0..total {
        let inland = 1f64.min(f64::from(coast_distance[pixel]) / 80.0);
        let x = pixel % width;
        let y = (pixel - x) / width;
        let ridges = (fractal(spec.seed + 104_729.0, x as f64, y as f64, scale / 2.0, 4) - 0.5).abs() * 2.0;
        elevation[pixel] = if kind[pixel] == LAND {
            1f64.min(inland * (0.12 + (1.0 - ridges).powf(5.0) * 0.65))
        } else {
            -1f64.min(f64::from(coast_distance[pixel]) / 30.0)
        } as f32;
    }
    Surface { kind, elevation, moisture }
}

/// Province count the vanilla map holds; defaulted sizes grow towards it.
pub const PROVINCE_COUNT_GOAL: f64 = 13_000.0;

/// The sizes [`province_budget`] settles on.
#[derive(Clone, Debug)]
pub struct ProvinceSizes {
    pub land_province_pixels: f64,
    pub sea_province_pixels: f64,
    pub note: Option<WorldNote>,
}

/// `provinceBudget`: check the province count the sizes give before partitioning. Defaulted sizes
/// above the warning grow until the world holds about the base game's count; sizes the caller
/// chose that give more than the text tables allow are refused before any work.
pub fn province_budget(
    land_province_pixels: f64,
    sea_province_pixels: f64,
    province_sizes_defaulted: bool,
    kind: &[u8],
) -> Result<ProvinceSizes, MapError> {
    let mut land = 0f64;
    let mut water = 0f64;
    for &value in kind {
        if value == LAND {
            land += 1.0;
        } else {
            water += 1.0;
        }
    }
    let expected = land / land_province_pixels + water / sea_province_pixels;
    let sizes = ProvinceSizes { land_province_pixels, sea_province_pixels, note: None };
    if expected <= PARTITION_PROVINCE_WARNING as f64 {
        return Ok(sizes);
    }
    if province_sizes_defaulted {
        let factor = expected / PROVINCE_COUNT_GOAL;
        let land_px = (land_province_pixels * factor).ceil();
        let sea_px = (sea_province_pixels * factor).ceil();
        return Ok(ProvinceSizes {
            land_province_pixels: land_px,
            sea_province_pixels: sea_px,
            note: Some(WorldNote {
                code: "MAP_WORLD_PROVINCE_SIZE_RAISED".to_string(),
                severity: "info",
                message: format!(
                    "The default province sizes would give about {} provinces on this much land; they were raised to {} land and {} sea pixels for about {}. Set landProvincePixels and seaProvincePixels to choose them",
                    js_number(js_round(expected)),
                    js_number(land_px),
                    js_number(sea_px),
                    js_number(PROVINCE_COUNT_GOAL)
                ),
                details: Some(json!({
                    "expectedProvinces": json_number(js_round(expected)),
                    "landProvincePixels": json_number(land_px),
                    "seaProvincePixels": json_number(sea_px),
                })),
            }),
        });
    }
    if expected > PARTITION_PROVINCE_ERROR as f64 {
        return Err(MapError::new(
            "MAP_PARTITION_PROVINCE_COUNT_HIGH",
            format!(
                "landProvincePixels {} and seaProvincePixels {} give about {} provinces on this map, above the {} the text tables allow; raise them",
                js_number(land_province_pixels),
                js_number(sea_province_pixels),
                js_number(js_round(expected)),
                PARTITION_PROVINCE_ERROR
            ),
            json!({ "expectedProvinces": json_number(js_round(expected)), "maximum": PARTITION_PROVINCE_ERROR }),
        ));
    }
    Ok(sizes)
}

/// `geographySurface`: the surface of a world described by a geography model: land and lakes from
/// the model (or lakes laid over a reference picture's coast); elevation is filled in by the
/// terrain synthesis later.
pub fn geography_surface(spec: &WorldSpec, geography: &ResolvedGeography, reference: Option<&ReferenceWorldRaster>) -> Surface {
    let (width, height) = (spec.width, spec.height);
    let total = width * height;
    let options = KindRasterOptions { width, height, seed: spec.seed };
    let kind;
    let moisture;
    match reference {
        None => {
            kind = rasterize_geography_kind(geography, &options);
            let mut values = vec![0f32; total];
            let scale = (width.max(height) as f64) / 6.0;
            for y in 0..height {
                for x in 0..width {
                    values[y * width + x] = fractal(spec.seed + 7919.0, x as f64, y as f64, scale * 0.8, 4) as f32;
                }
            }
            moisture = values;
        }
        Some(reference) => {
            let mut copy = reference.kind.clone();
            overlay_geography_lakes(&mut copy, geography, &options);
            kind = copy;
            moisture = reference.moisture.clone();
        }
    }
    Surface { kind, elevation: vec![0f32; total], moisture }
}

// ---------------------------------------------------------------------------------------------
// Notes

/// `Number(value.toFixed(digits))`.
fn rounded(value: f64, digits: usize) -> f64 {
    to_fixed(value, digits).parse::<f64>().unwrap_or(f64::NAN)
}

/// The province arrays `areaByRowNote` reads.
#[derive(Clone, Copy, Debug)]
pub struct AreaProvinces<'a> {
    pub kind: &'a [u8],
    pub size: &'a [usize],
    pub sum_y: &'a [u64],
}

struct Band {
    from: f64,
    to: f64,
    factor: [f64; 2],
    provinces: usize,
    pixels: f64,
}

/// `areaByRowNote`: the realised land province areas of `partitionTuning.areaByRow`: for each band
/// between two of its rows (and the rows beyond its ends), the land provinces whose centre lies
/// there, their mean area and its ratio to the mean of the band with the smallest factor.
pub fn area_by_row_note(provinces: &AreaProvinces, points: &[[f64; 2]], height: f64) -> WorldNote {
    let mut edges: Vec<f64> = Vec::new();
    for value in std::iter::once(0.0).chain(points.iter().map(|point| point[0])).chain(std::iter::once(1.0)) {
        if !edges.iter().any(|&seen| seen == value || (seen.is_nan() && value.is_nan())) {
            edges.push(value);
        }
    }
    edges.sort_by(|a, b| {
        let difference = a - b;
        if difference < 0.0 {
            std::cmp::Ordering::Less
        } else if difference > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    let mut bands: Vec<Band> = Vec::new();
    for index in 0..edges.len().saturating_sub(1) {
        let from = edges[index];
        let to = edges[index + 1];
        bands.push(Band {
            from,
            to,
            factor: [
                rounded(area_row_factor(Some(points), from * height - 0.5, height), 3),
                rounded(area_row_factor(Some(points), to * height - 0.5, height), 3),
            ],
            provinces: 0,
            pixels: 0.0,
        });
    }
    let band_count = bands.len();
    for id in 0..provinces.kind.len() {
        let size = provinces.size.get(id).copied().unwrap_or(0);
        if provinces.kind[id] != LAND || size == 0 {
            continue;
        }
        let row = provinces.sum_y[id] as f64 / size as f64 / height;
        let found = (0..band_count).find(|&index| row >= bands[index].from && (row < bands[index].to || index == band_count - 1)).unwrap_or(band_count - 1);
        bands[found].provinces += 1;
        bands[found].pixels += size as f64;
    }
    let mut smallest: Option<usize> = None;
    for (index, band) in bands.iter().enumerate() {
        if band.provinces == 0 {
            continue;
        }
        let beats = match smallest {
            None => true,
            Some(best) => band.factor[0].max(band.factor[1]) < bands[best].factor[0].max(bands[best].factor[1]),
        };
        if beats {
            smallest = Some(index);
        }
    }
    let reference = smallest.map_or(0.0, |index| bands[index].pixels / bands[index].provinces as f64);
    let mut report: Vec<Value> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for band in &bands {
        let mean = if band.provinces == 0 { 0.0 } else { band.pixels / band.provinces as f64 };
        let mut entry = json!({
            "rows": [json_number(band.from), json_number(band.to)],
            "factor": [json_number(band.factor[0]), json_number(band.factor[1])],
            "landProvinces": band.provinces,
            "meanAreaPx": json_number(js_round(mean)),
        });
        if reference > 0.0 && band.provinces > 0 {
            entry["ratio"] = json_number(rounded(mean / reference, 2));
        }
        report.push(entry);
        texts.push(format!(
            "rows {}-{}: {} provinces of {} px on average",
            js_number(band.from),
            js_number(band.to),
            band.provinces,
            js_number(js_round(mean))
        ));
    }
    WorldNote {
        code: "MAP_PARTITION_AREA_BY_ROW".to_string(),
        severity: "info",
        message: format!("Land province area by row: {}", texts.join("; ")),
        details: Some(json!({
            "areaByRow": points.iter().map(|point| json!([json_number(point[0]), json_number(point[1])])).collect::<Vec<_>>(),
            "bands": report,
        })),
    }
}

/// `VANILLA_RELIEF`: land relief of the base game 1.19.4.1 (`reliefStatistics` over its land
/// provinces).
pub fn vanilla_relief() -> Value {
    json!({ "median": 107, "p99": 213, "maximum": 239, "meanStep": 2.69 })
}

/// `terrainSummaryNote`.
pub fn terrain_summary_note(terrain: &SynthesizedTerrain, geography: &ResolvedGeography) -> WorldNote {
    use crate::relief::fields::RiverJunction;
    let relief = &terrain.relief;
    let statistics = &terrain.river_statistics;
    let named: Vec<Value> = terrain
        .rivers
        .iter()
        .filter(|river| river.named && river.junction != RiverJunction::Distributary)
        .take(24)
        .map(|river| json!({ "id": river.id, "pixels": json_number(river.pixels), "mouth": serde_json::to_value(river.mouth).unwrap_or(Value::Null), "complete": river.complete }))
        .collect();
    let incomplete: Vec<Value> = terrain.rivers.iter().filter(|river| river.named && !river.complete).take(24).map(|river| json!(river.id)).collect();
    WorldNote {
        code: "MAP_RELIEF_SYNTHESIZED".to_string(),
        severity: "info",
        message: format!(
            "Synthesised relief and rivers from the geography model: land height median {}, 99th percentile {}, maximum {}, mean step {} per half-resolution pixel; {} rivers ({} named) on {}% of the land",
            js_number(relief.median),
            js_number(relief.p99),
            js_number(relief.maximum),
            to_fixed(relief.mean_step, 2),
            js_number(statistics.count),
            js_number(statistics.named),
            to_fixed(statistics.land_share * 100.0, 2)
        ),
        details: Some(json!({
            "modelHash": geography.hash,
            "relief": serde_json::to_value(relief).unwrap_or(Value::Null),
            // The base game 1.19.4.1 over its land provinces, for comparison.
            "vanilla": vanilla_relief(),
            "rivers": serde_json::to_value(statistics).unwrap_or(Value::Null),
            // The first of the named rivers only: the response budget is shared with everything else
            // the world reports, and a river that did not complete is always listed.
            "namedRivers": named,
            "incompleteRivers": incomplete,
        })),
    }
}

// ---------------------------------------------------------------------------------------------
// States

/// `StateDraft`: a state as `generateWorld` builds it before it is written.
#[derive(Clone, Debug)]
pub struct StateDraft {
    pub id: usize,
    pub provinces: Vec<usize>,
    /// Absent for land no workspace country owns.
    pub owner: Option<String>,
    pub region: usize,
    pub capital: usize,
    pub manpower: f64,
    pub category: String,
    pub infrastructure: f64,
    pub civilian: f64,
    pub military: f64,
    pub dockyard: f64,
    pub air_base: f64,
    pub resources: OrderedMap<String, f64>,
    pub victory_points: OrderedMap<usize, f64>,
    pub naval_bases: OrderedMap<usize, f64>,
    /// Land fort levels by province, from the passes of the model.
    pub forts: OrderedMap<usize, f64>,
    /// A state of the `wall` edge or impassable land: `impassable = yes`, linked to `link`.
    pub impassable: bool,
    pub link: Option<usize>,
}

/// `realmPins`: the land pixels that each get a province of their own: every capital and seed. A
/// point of the same realm within a few pixels of an earlier pin shares its province.
pub fn realm_pins(realms: Option<&WorldRealms>, width: usize, height: usize, kind: &[u8]) -> Option<Vec<usize>> {
    let realms = realms?;
    struct Pin {
        pixel: usize,
        x: f64,
        y: f64,
        realm: usize,
    }
    let mut pins: Vec<Pin> = Vec::new();
    for (index, realm) in realms.list.iter().enumerate() {
        let points = std::iter::once(&realm.capital).chain(realm.seeds.iter().flatten());
        for point in points {
            let x = point.x.floor();
            let y = point.y.floor();
            if x < 0.0 || y < 0.0 || x >= width as f64 || y >= height as f64 || kind[y as usize * width + x as usize] != LAND {
                continue;
            }
            if pins.iter().any(|pin| pin.realm == index && hypot2(pin.x - x, pin.y - y) < 6.0) {
                continue;
            }
            pins.push(Pin { pixel: y as usize * width + x as usize, x, y, realm: index });
        }
    }
    Some(pins.into_iter().map(|pin| pin.pixel).collect())
}

/// `impassableLand`: the union of painted impassable land and the model's impassable regions, or
/// nothing.
pub fn impassable_land(painted: Option<&[u8]>, geography: Option<&ResolvedGeography>, width: usize, height: usize) -> Option<Vec<u8>> {
    let regions: Vec<_> = geography.map(|model| model.regions.iter().filter(|region| region.impassable == Some(true) && region.area.is_some()).collect()).unwrap_or_default();
    if regions.is_empty() {
        return painted.map(<[u8]>::to_vec);
    }
    let mut mask = match painted {
        None => vec![0u8; width * height],
        Some(painted) => painted.to_vec(),
    };
    let grid = RasterGrid { width, height };
    for strip in row_strips(grid, 64) {
        for region in &regions {
            if let Some(area) = &region.area {
                scan_area_strip(area, grid, strip, |y, x0, x1| {
                    let start = y * width + x0;
                    let end = (y * width + x1).min(mask.len());
                    if start < end {
                        mask[start..end].fill(1);
                    }
                });
            }
        }
    }
    Some(mask)
}

/// `finishImpassableStates`: make the states of a `wall` edge and of impassable land (ZR-28) what
/// the base game's impassable states are: `impassable = yes`, linked by `force_link_ownership_to`
/// to the nearest passable state and owned as it is, `enclave` where the category exists, and
/// without infrastructure, buildings, resources, victory points, ports or forts. Nearest counts
/// province steps over land and water, since a wall often stands in what was sea; ties go to the
/// passable state met through most borders, then the lowest id.
pub fn finish_impassable_states(states: &mut [StateDraft], neighbors: &[Vec<usize>], context: &WorldContext) {
    let mut state_of_province: Vec<Option<usize>> = vec![None; neighbors.len()];
    for (index, state) in states.iter().enumerate() {
        for &id in &state.provinces {
            if id >= state_of_province.len() {
                state_of_province.resize(id + 1, None);
            }
            state_of_province[id] = Some(index);
        }
    }
    let enclave = context.state_categories.as_ref().is_none_or(|categories| categories.iter().any(|category| category == "enclave"));
    let nearest_passable = |start: &[usize], states: &[StateDraft]| -> Option<usize> {
        let mut seen: HashSet<usize> = start.iter().copied().collect();
        let mut frontier: Vec<usize> = start.to_vec();
        frontier.sort_unstable();
        while !frontier.is_empty() {
            let mut found: OrderedMap<usize, usize> = OrderedMap::default();
            let mut next: Vec<usize> = Vec::new();
            for &id in &frontier {
                let mut others: Vec<usize> = neighbors[id].clone();
                others.sort_unstable();
                for other in others {
                    if let Some(state_index) = state_of_province.get(other).copied().flatten() {
                        let state = &states[state_index];
                        if !state.impassable {
                            *found.entry(state.id, || 0) += 1;
                        }
                    }
                    if seen.contains(&other) {
                        continue;
                    }
                    seen.insert(other);
                    next.push(other);
                }
            }
            if !found.is_empty() {
                let mut entries: Vec<(usize, usize)> = found.iter().map(|(&id, &count)| (id, count)).collect();
                entries.sort_by(|(a, left), (b, right)| right.cmp(left).then(a.cmp(b)));
                return Some(entries[0].0);
            }
            frontier = next;
        }
        None
    };
    for index in 0..states.len() {
        if !states[index].impassable {
            continue;
        }
        let link = nearest_passable(&states[index].provinces, states);
        match link {
            None => {
                states[index].link = None;
                states[index].owner = None;
            }
            Some(link) => {
                let owner = states.get(link - 1).and_then(|state| state.owner.clone());
                states[index].link = Some(link);
                states[index].owner = owner;
            }
        }
        let state = &mut states[index];
        if enclave {
            state.category = "enclave".to_string();
        }
        state.infrastructure = 0.0;
        state.civilian = 0.0;
        state.military = 0.0;
        state.dockyard = 0.0;
        state.air_base = 0.0;
        state.resources = OrderedMap::default();
        state.victory_points = OrderedMap::default();
        state.naval_bases = OrderedMap::default();
        state.forts = OrderedMap::default();
    }
}

/// The provinces of a world seen as arrays for [`area_by_row_note`].
pub fn area_provinces(provinces: &WorldProvinces) -> AreaProvinces<'_> {
    AreaProvinces { kind: &provinces.kind, size: &provinces.size, sum_y: &provinces.sum_y }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_label_equal_neighbours() {
        let values = [0, 0, 1, 0, 1, 1, 0, 0, 0];
        let result = components(&values, 3, 3);
        assert_eq!(result.sizes, vec![2, 1, 3, 3]);
        assert_eq!(result.values, vec![0, 1, 0, 1]);
        assert_eq!(result.component[0], result.component[1]);
        assert_ne!(result.component[1], result.component[2]);
    }

    #[test]
    fn neighbours_stay_inside_the_grid() {
        assert_eq!(neighbors4(3, 3, 0), ([1, 3, 0, 0], 2));
        assert_eq!(neighbors4(3, 3, 4), ([3, 5, 1, 7], 4));
        assert_eq!(neighbors4(3, 3, 8), ([7, 5, 0, 0], 2));
    }

    #[test]
    fn polygon_test_is_even_odd() {
        let square = [WorldPoint { x: 0.0, y: 0.0 }, WorldPoint { x: 4.0, y: 0.0 }, WorldPoint { x: 4.0, y: 4.0 }, WorldPoint { x: 0.0, y: 4.0 }];
        assert!(point_in_polygon(2.0, 2.0, &square));
        assert!(!point_in_polygon(5.0, 2.0, &square));
    }

    #[test]
    fn the_province_budget_keeps_or_raises_or_refuses() {
        let land = vec![LAND; 1_000_000];
        // 1,000,000 land pixels at 10 pixels each is 100,000 provinces.
        let refused = province_budget(10.0, 10.0, false, &land).unwrap_err();
        assert_eq!(refused.code, "MAP_PARTITION_PROVINCE_COUNT_HIGH");
        let raised = province_budget(10.0, 10.0, true, &land).unwrap();
        assert_eq!(raised.land_province_pixels, 77.0);
        assert_eq!(raised.note.as_ref().map(|note| note.code.as_str()), Some("MAP_WORLD_PROVINCE_SIZE_RAISED"));
        let kept = province_budget(400.0, 400.0, false, &land).unwrap();
        assert!(kept.note.is_none());
        assert_eq!(kept.land_province_pixels, 400.0);
    }

    #[test]
    fn the_area_by_row_note_bands_the_rows() {
        let kind = [LAND, LAND, SEA];
        let size = [100usize, 300, 50];
        let sum_y = [100 * 10, 300 * 70, 50 * 70];
        let provinces = AreaProvinces { kind: &kind, size: &size, sum_y: &sum_y };
        let note = area_by_row_note(&provinces, &[[0.5, 2.0]], 100.0);
        assert_eq!(note.code, "MAP_PARTITION_AREA_BY_ROW");
        assert!(note.message.starts_with("Land province area by row: rows 0-0.5: 1 provinces of 100 px on average; rows 0.5-1: 1 provinces of 300 px"));
        let bands = &note.details.as_ref().unwrap()["bands"];
        assert_eq!(bands[1]["ratio"], json!(3));
        assert_eq!(bands[0]["factor"], json!([2, 2]));
    }
}
