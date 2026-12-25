//! Ported from `src/hoi4_agent_tools/map/world-drainage.ts`.
//!
//! Priority-flood drainage for worlds without a geography model: every land pixel gets an acyclic
//! route to sea or lake, and rivers are disjoint, cardinal, one-pixel paths traced along it.
//!
//! Type differences from the TS, all refusals made unrepresentable: `width`, `height` and `count`
//! are `usize`, so a fractional, negative or non-finite value of the TS validation cannot be
//! passed; `seed` stays an `f64` and is still checked for a safe integer. The typed-array
//! instance checks of the TS cannot fail for slices.

use std::collections::{HashMap, HashSet};

use super::edge::{js_max, js_min};
use crate::model::MapError;
use crate::relief::math::to_int32;

/// `WorldDrainagePoint`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldDrainagePoint {
    pub x: f64,
    pub y: f64,
}

/// `WorldDrainageSpec`.
#[derive(Clone, Copy, Debug)]
pub struct WorldDrainageSpec<'a> {
    pub width: usize,
    pub height: usize,
    /// 0 = sea, 1 = land, 2 = lake.
    pub kind: &'a [u8],
    /// Land in [0, 1], water in [-1, 0]. The input is never modified.
    pub elevation: &'a [f32],
    pub seed: f64,
    pub count: usize,
    /// Drainage hints in top-left pixel coordinates, rather than mandatory river routes.
    pub reference_rivers: Option<&'a [Vec<WorldDrainagePoint>]>,
}

/// `WorldDrainageResult`.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldDrainageResult {
    pub river_pixels: Vec<u8>,
    pub elevation: Vec<f32>,
    pub count: usize,
    pub warnings: Vec<String>,
}

fn fail(message: &str) -> MapError {
    MapError::plain("INVALID_WORLD_DRAINAGE", message)
}

/// `Number.isSafeInteger`.
fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

fn validate(spec: &WorldDrainageSpec) -> Result<(), MapError> {
    let (width, height, kind, elevation, count, seed) = (spec.width, spec.height, spec.kind, spec.elevation, spec.count, spec.seed);
    if width < 1 || height < 1 {
        return Err(fail("Drainage dimensions must be positive integers."));
    }
    if (width as u64) * (height as u64) > 13_238_272 {
        return Err(fail("Drainage raster exceeds 13,238,272 pixels."));
    }
    if kind.len() != width * height || elevation.len() != kind.len() {
        return Err(fail("Drainage raster lengths must match the dimensions."));
    }
    if !is_safe_integer(seed) || count > 4096 {
        return Err(fail("Drainage requires an integer seed and a river count between 0 and 4,096."));
    }
    for pixel in 0..kind.len() {
        let value = f64::from(elevation[pixel]);
        if kind[pixel] > 2 {
            return Err(fail("Drainage contains an unknown land or water kind."));
        }
        let outside = if kind[pixel] == 1 { !(0.0..=1.0).contains(&value) } else { !(-1.0..=0.0).contains(&value) };
        if !value.is_finite() || outside {
            return Err(fail("Drainage elevations must be finite, with land in [0, 1] and water in [-1, 0]."));
        }
    }
    let mut points = 0_usize;
    for line in spec.reference_rivers.unwrap_or(&[]) {
        if line.len() < 2 {
            return Err(fail("A reference river requires at least two points."));
        }
        points += line.len();
        if points > 100_000 {
            return Err(fail("Reference rivers exceed 100,000 points."));
        }
        for point in line {
            if !point.x.is_finite() || !point.y.is_finite() || point.x < 0.0 || point.y < 0.0 || point.x >= width as f64 || point.y >= height as f64 {
                return Err(fail("Reference river coordinates must lie inside the raster."));
            }
        }
    }
    Ok(())
}

/// Four cardinal directions, with opposite directions paired. No wrapping across map edges.
fn neighbor(pixel: usize, direction: u8, width: usize, height: usize) -> Option<usize> {
    match direction {
        1 => (!pixel.is_multiple_of(width)).then(|| pixel - 1),
        2 => (pixel % width < width - 1).then(|| pixel + 1),
        3 => (pixel >= width).then(|| pixel - width),
        _ => (pixel < width * (height - 1)).then(|| pixel + width),
    }
}

/// `hash`: `Math.imul` mixing of a pixel and a seed to an unsigned 32-bit value. `seed` is the
/// ToInt32 of the TS number.
fn hash(pixel: usize, seed: i32) -> u32 {
    let mixed = (pixel as i32 ^ seed.wrapping_mul(0x9e37_79b1_u32 as i32)).wrapping_mul(0x045d_9f3b);
    let value = (mixed ^ ((mixed as u32) >> 16) as i32).wrapping_mul(0x045d_9f3b);
    (value ^ ((value as u32) >> 16) as i32) as u32
}

/// A packed binary heap of pixels ordered by flood level, then a seeded hash, then index. The
/// levels are passed to every call because the flood raises them while pixels wait.
struct FloodHeap {
    pixels: Vec<u32>,
    seed: i32,
}

impl FloodHeap {
    fn new(capacity: usize, seed: i32) -> Self {
        Self { pixels: Vec::with_capacity(capacity), seed }
    }

    fn len(&self) -> usize {
        self.pixels.len()
    }

    fn before(&self, levels: &[f32], left: u32, right: u32) -> bool {
        let level = f64::from(levels[left as usize]) - f64::from(levels[right as usize]);
        if level != 0.0 {
            return level < 0.0;
        }
        let order = f64::from(hash(left as usize, self.seed)) - f64::from(hash(right as usize, self.seed));
        order < 0.0 || (order == 0.0 && left < right)
    }

    fn push(&mut self, levels: &[f32], pixel: u32) {
        let mut index = self.pixels.len();
        self.pixels.push(pixel);
        while index > 0 {
            let parent = (index - 1) >> 1;
            if !self.before(levels, pixel, self.pixels[parent]) {
                break;
            }
            self.pixels[index] = self.pixels[parent];
            index = parent;
        }
        self.pixels[index] = pixel;
    }

    fn pop(&mut self, levels: &[f32]) -> u32 {
        let first = self.pixels[0];
        let last = self.pixels.pop().expect("a non-empty heap");
        let length = self.pixels.len();
        if length == 0 {
            return first;
        }
        let mut index = 0;
        while index * 2 + 1 < length {
            let mut child = index * 2 + 1;
            if child + 1 < length && self.before(levels, self.pixels[child + 1], self.pixels[child]) {
                child += 1;
            }
            if !self.before(levels, self.pixels[child], last) {
                break;
            }
            self.pixels[index] = self.pixels[child];
            index = child;
        }
        self.pixels[index] = last;
        first
    }
}

/// `generateWorldDrainage`: priority-flood assigns each land pixel an acyclic route to sea or
/// lake. Flood levels are temporary routing costs: only accepted channels alter the returned
/// elevation, by lowering downstream pixels. This preserves downhill flow after any monotone
/// heightmap quantization. Rivers are disjoint, cardinal, one-pixel paths; width is encoded by
/// palette index, not dilation. Work is O(N log N), with a bounded O(N) tracing budget and packed
/// raster storage.
pub fn generate_world_drainage(spec: &WorldDrainageSpec) -> Result<WorldDrainageResult, MapError> {
    validate(spec)?;
    let (width, height, kind) = (spec.width, spec.height, spec.kind);
    let seed = to_int32(spec.seed);
    let total = kind.len();
    let mut elevation: Vec<f32> = spec.elevation.to_vec();
    let mut river_pixels: Vec<u8> = kind.iter().map(|&value| if value == 1 { 255 } else { 254 }).collect();
    let mut warnings: Vec<String> = Vec::new();
    if spec.count == 0 {
        return Ok(WorldDrainageResult { river_pixels, elevation, count: 0, warnings });
    }

    let mut reference_sources: Vec<usize> = Vec::new();
    let mut reference_budget = total as i64 * 4;
    for (index, line) in spec.reference_rivers.unwrap_or(&[]).iter().enumerate() {
        let mut source: Option<usize> = None;
        // Lower routing costs along hints without committing an uphill or disconnected channel.
        for vertex in 1..line.len() {
            let (a, b) = (line[vertex - 1], line[vertex]);
            let mut x = a.x.floor() as i64;
            let mut y = a.y.floor() as i64;
            let end_x = b.x.floor() as i64;
            let end_y = b.y.floor() as i64;
            let dx = (end_x - x).abs();
            let dy = (end_y - y).abs();
            let mut error = dx - dy;
            loop {
                let allowed = reference_budget > 0;
                reference_budget -= 1;
                if !allowed {
                    break;
                }
                let pixel = (y * width as i64 + x) as usize;
                if kind[pixel] == 1 {
                    elevation[pixel] = (f64::from(spec.elevation[pixel]) * 0.85) as f32;
                    if source.is_none_or(|current| spec.elevation[pixel] > spec.elevation[current]) {
                        source = Some(pixel);
                    }
                }
                if x == end_x && y == end_y {
                    break;
                }
                let twice = error * 2;
                if twice > -dy {
                    error -= dy;
                    x += if x < end_x { 1 } else { -1 };
                }
                if twice < dx {
                    error += dx;
                    y += if y < end_y { 1 } else { -1 };
                }
            }
        }
        if let Some(source) = source {
            reference_sources.push(source);
        }
        warnings.push(if source.is_some() {
            format!("Reference river {} is a drainage hint; its route may divert to a safe outlet.", index + 1)
        } else {
            format!("Reference river {} contains no land; generated drainage will be used.", index + 1)
        });
    }
    if reference_budget <= 0 {
        warnings.push("Reference river rasterization exceeded its bounded budget; remaining hints were omitted.".to_owned());
    }

    // Direction zero means undiscovered; every assigned direction points to an earlier visit.
    let mut downstream = vec![0_u8; total];
    let mut heap = FloodHeap::new(total, seed);
    for pixel in 0..total {
        if kind[pixel] != 1 {
            continue;
        }
        for direction in 1..=4_u8 {
            let Some(next) = neighbor(pixel, direction, width, height) else { continue };
            if kind[next] == 1 {
                continue;
            }
            downstream[pixel] = direction;
            heap.push(&elevation, pixel as u32);
            break;
        }
    }
    if heap.len() == 0 {
        elevation.copy_from_slice(spec.elevation);
        warnings.push("No river can be generated because the land has no sea or lake outlet.".to_owned());
        return Ok(WorldDrainageResult { river_pixels, elevation, count: 0, warnings });
    }
    while heap.len() > 0 {
        let pixel = heap.pop(&elevation) as usize;
        for direction in 1..=4_u8 {
            let Some(next) = neighbor(pixel, direction, width, height) else { continue };
            if kind[next] != 1 || downstream[next] != 0 {
                continue;
            }
            downstream[next] = if direction % 2 == 1 { direction + 1 } else { direction - 1 };
            elevation[next] = js_max(f64::from(elevation[next]), f64::from(elevation[pixel])) as f32;
            heap.push(&elevation, next as u32);
        }
    }
    elevation.copy_from_slice(spec.elevation);

    // Sample across the whole raster, then prefer higher headwaters. Never sort all N pixels.
    let mut candidates: Vec<usize> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();
    for &pixel in &reference_sources {
        if seen.insert(pixel) {
            candidates.push(pixel);
        }
    }
    let sample_count = total.min(256_usize.max(65_536_usize.min(spec.count * 128)));
    let sample_seed = seed ^ (0x9e37_79b9_u32 as i32);
    for sample in 0..sample_count {
        let pixel = ((f64::from(hash(sample, sample_seed)) / 4_294_967_296.0) * total as f64).floor() as usize;
        if kind[pixel] == 1 && downstream[pixel] != 0 && seen.insert(pixel) {
            candidates.push(pixel);
        }
    }
    let hinted: HashSet<usize> = reference_sources.iter().copied().collect();
    let mut sources = candidates;
    sources.sort_by(|&a, &b| {
        let hint = i32::from(hinted.contains(&b)) - i32::from(hinted.contains(&a));
        if hint != 0 {
            return hint.cmp(&0);
        }
        let level = f64::from(elevation[b]) - f64::from(elevation[a]);
        if level != 0.0 {
            return level.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal);
        }
        let order = i64::from(hash(a, seed)) - i64::from(hash(b, seed));
        if order != 0 {
            return order.cmp(&0);
        }
        a.cmp(&b)
    });
    let mut blocked = vec![0_u8; total];
    let min_length = 3_usize.max(12_usize.min(width.min(height) / 4));
    let max_path_steps = total.min(65_536).min(8 * (width + height));
    let mut budget = total as i64 * 4;
    let mut count = 0_usize;
    for &source in &sources {
        if count >= spec.count || budget <= 0 {
            break;
        }
        if blocked[source] != 0 || downstream[source] == 0 {
            continue;
        }
        let mut path: Vec<usize> = Vec::new();
        let mut positions: HashMap<usize, usize> = HashMap::new();
        let mut current = Some(source);
        let mut reached_water = false;
        let mut collided = false;
        let mut step = 0;
        while step < max_path_steps {
            let allowed = budget > 0;
            budget -= 1;
            if !allowed {
                break;
            }
            let Some(here) = current else {
                // An index outside the raster reads as `undefined`, which is not land.
                reached_water = true;
                break;
            };
            if kind[here] != 1 {
                reached_water = true;
                break;
            }
            if blocked[here] != 0 || downstream[here] == 0 {
                collided = blocked[here] != 0;
                break;
            }
            // Remove chords as a node arrives: the final path never touches itself or forms a 2x2.
            let mut predecessor = path.len() as i64 - 1;
            for direction in 1..=4_u8 {
                if let Some(around) = neighbor(here, direction, width, height)
                    && let Some(&position) = positions.get(&around)
                {
                    predecessor = predecessor.min(position as i64);
                }
            }
            while path.len() as i64 > predecessor + 1 {
                if let Some(removed) = path.pop() {
                    positions.remove(&removed);
                }
            }
            positions.insert(here, path.len());
            path.push(here);
            current = neighbor(here, downstream[here], width, height);
            step += 1;
        }
        if collided {
            for &pixel in &path {
                blocked[pixel] = 1;
            }
        }
        if !reached_water || path.len() < min_length {
            continue;
        }
        let mut level = elevation[source];
        for (position, &pixel) in path.iter().enumerate() {
            level = js_min(f64::from(level), f64::from(elevation[pixel])) as f32;
            elevation[pixel] = level;
            river_pixels[pixel] = if position == 0 { 0 } else { (3 + 8_usize.min(position * 9 / path.len())) as u8 };
            blocked[pixel] = 1;
            for direction in 1..=4_u8 {
                if let Some(around) = neighbor(pixel, direction, width, height) {
                    blocked[around] = 1;
                }
            }
        }
        count += 1;
    }
    if count < spec.count {
        warnings.push(format!("Generated {count} of {} rivers; remaining routes lack a clear disjoint outlet.", spec.count));
    }
    Ok(WorldDrainageResult { river_pixels, elevation, count, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relief::math::js_round;

    struct Island {
        width: usize,
        height: usize,
        kind: Vec<u8>,
        elevation: Vec<f32>,
        seed: f64,
        count: usize,
    }

    impl Island {
        fn spec(&self) -> WorldDrainageSpec<'_> {
            WorldDrainageSpec {
                width: self.width,
                height: self.height,
                kind: &self.kind,
                elevation: &self.elevation,
                seed: self.seed,
                count: self.count,
                reference_rivers: None,
            }
        }

        fn run(&self) -> WorldDrainageResult {
            generate_world_drainage(&self.spec()).unwrap()
        }
    }

    fn island(width: usize, height: usize) -> Island {
        let mut kind = vec![0_u8; width * height];
        let mut elevation = vec![-0.2_f32; kind.len()];
        for y in 2..height - 2 {
            for x in 2..width - 2 {
                let pixel = y * width + x;
                kind[pixel] = 1;
                let inland = (x - 1).min(y - 1).min(width - 2 - x).min(height - 2 - y);
                elevation[pixel] = (inland as f64 / 20.0).min(1.0) as f32;
            }
        }
        Island { width, height, kind, elevation, seed: 1821.0, count: 4 }
    }

    fn standard() -> Island {
        island(48, 40)
    }

    fn neighbors(width: usize, height: usize, pixel: usize) -> Vec<usize> {
        let x = pixel % width;
        let mut result = Vec::new();
        if x > 0 {
            result.push(pixel - 1);
        }
        if x < width - 1 {
            result.push(pixel + 1);
        }
        if pixel >= width {
            result.push(pixel - width);
        }
        if pixel < width * (height - 1) {
            result.push(pixel + width);
        }
        result
    }

    fn verify_channels(spec: &Island, result: &WorldDrainageResult) {
        let mut visited: HashSet<usize> = HashSet::new();
        let sources: Vec<usize> = (0..result.river_pixels.len()).filter(|&pixel| result.river_pixels[pixel] == 0).collect();
        assert_eq!(sources.len(), result.count);
        for source in sources {
            let mut current = source;
            let mut previous: Option<usize> = None;
            loop {
                assert!(visited.insert(current), "channels touch at {current}");
                assert_eq!(spec.kind[current], 1);
                let adjacent = neighbors(spec.width, spec.height, current);
                let river_neighbors: Vec<usize> = adjacent.iter().copied().filter(|&pixel| result.river_pixels[pixel] < 254).collect();
                if previous.is_none() {
                    assert_eq!(river_neighbors.len(), 1);
                }
                assert!(river_neighbors.len() <= 2);
                let next: Vec<usize> = river_neighbors.iter().copied().filter(|&pixel| Some(pixel) != previous).collect();
                if next.is_empty() {
                    assert!(adjacent.iter().any(|&pixel| spec.kind[pixel] != 1));
                    break;
                }
                assert_eq!(next.len(), 1);
                let destination = next[0];
                assert!(result.elevation[destination] <= result.elevation[current]);
                assert!(js_round(96.0 + f64::from(result.elevation[destination]) * 110.0) <= js_round(96.0 + f64::from(result.elevation[current]) * 110.0));
                assert!(result.river_pixels[destination] >= 3);
                assert!(result.river_pixels[destination] <= 11);
                previous = Some(current);
                current = destination;
            }
        }
        let channel_pixels = result.river_pixels.iter().filter(|&&value| value < 254).count();
        assert_eq!(visited.len(), channel_pixels);
        for pixel in 0..spec.kind.len() {
            assert!(result.elevation[pixel] <= spec.elevation[pixel]);
            if !visited.contains(&pixel) {
                assert_eq!(result.elevation[pixel], spec.elevation[pixel]);
                assert_eq!(result.river_pixels[pixel], if spec.kind[pixel] == 1 { 255 } else { 254 });
            }
        }
    }

    #[test]
    fn generates_deterministic_separate_one_pixel_downhill_channels_without_mutating_input() {
        let spec = standard();
        let original_kind = spec.kind.clone();
        let original_elevation = spec.elevation.clone();
        let result = spec.run();
        assert_eq!(result.count, 4);
        verify_channels(&spec, &result);
        assert_eq!(spec.run(), result);
        assert_eq!(spec.kind, original_kind);
        assert_eq!(spec.elevation, original_elevation);
        let other = Island { seed: 1936.0, ..standard() };
        assert_ne!(other.run().river_pixels, result.river_pixels);
    }

    #[test]
    fn carves_an_enclosed_depression_through_its_spillway_instead_of_climbing_its_walls() {
        let mut spec = standard();
        let center = 20 * spec.width + 24;
        spec.elevation[center] = 0.12;
        spec.elevation[center + spec.width] = 0.1;
        spec.count = 1;
        let hints = vec![vec![WorldDrainagePoint { x: 24.0, y: 20.0 }, WorldDrainagePoint { x: 24.0, y: 21.0 }]];
        let result = generate_world_drainage(&WorldDrainageSpec { reference_rivers: Some(&hints), ..spec.spec() }).unwrap();
        assert_eq!(result.count, 1);
        verify_channels(&spec, &result);
        assert!(result.elevation.iter().zip(&spec.elevation).any(|(value, original)| value < original));
        assert!(result.warnings.join(" ").contains("drainage hint"));
    }

    #[test]
    fn finds_lake_outlets_even_when_there_is_no_sea() {
        let (width, height) = (36, 32);
        let mut kind = vec![1_u8; width * height];
        let mut elevation = vec![0.6_f32; kind.len()];
        for y in 12..18 {
            for x in 14..20 {
                kind[y * width + x] = 2;
                elevation[y * width + x] = -0.05;
            }
        }
        let spec = Island { width, height, kind, elevation, seed: 3.0, count: 2 };
        let result = spec.run();
        assert_eq!(result.count, 2);
        verify_channels(&spec, &result);
    }

    #[test]
    fn handles_flat_terrain_without_loops_self_touching_channels_or_edge_wrapping() {
        let mut base = island(30, 28);
        for pixel in 0..base.kind.len() {
            if base.kind[pixel] == 1 {
                base.elevation[pixel] = 0.45;
            }
        }
        for seed in [0.0, 1.0, 2.0, 1001.0, -77.0] {
            let spec = Island { seed, count: 2, ..island(30, 28) };
            let spec = Island { elevation: base.elevation.clone(), ..spec };
            let result = spec.run();
            assert_eq!(result.count, 2);
            verify_channels(&spec, &result);
        }
    }

    #[test]
    fn ignores_water_only_reference_hints_and_returns_a_generated_fallback() {
        let mut spec = standard();
        spec.count = 1;
        let hints = vec![vec![WorldDrainagePoint { x: 0.0, y: 0.0 }, WorldDrainagePoint { x: 0.0, y: 39.0 }]];
        let result = generate_world_drainage(&WorldDrainageSpec { reference_rivers: Some(&hints), ..spec.spec() }).unwrap();
        assert_eq!(result.count, 1);
        assert!(result.warnings.join(" ").contains("contains no land"));
        verify_channels(&spec, &result);
    }

    #[test]
    fn reports_unavailable_outlets_and_leaves_sealed_land_unchanged() {
        let mut spec = standard();
        spec.kind.fill(1);
        spec.elevation.fill(0.5);
        let result = spec.run();
        assert_eq!(result.count, 0);
        assert_eq!(result.elevation, spec.elevation);
        assert!(result.river_pixels.iter().all(|&value| value == 255));
        assert!(result.warnings.join(" ").contains("no sea or lake outlet"));
    }

    #[test]
    fn returns_the_original_surface_when_no_rivers_are_requested() {
        let mut spec = standard();
        spec.count = 0;
        let result = spec.run();
        assert_eq!(result.count, 0);
        assert_eq!(result.elevation, spec.elevation);
        assert!(result.warnings.is_empty());
        verify_channels(&spec, &result);
    }

    #[test]
    fn reports_shortfalls_without_disconnected_or_ambiguous_partial_rivers() {
        let mut spec = island(8, 8);
        spec.count = 100;
        let result = spec.run();
        assert!(result.count < 100);
        assert!(result.warnings.join(" ").contains("Generated"));
        verify_channels(&spec, &result);
    }

    fn refuses(spec: &WorldDrainageSpec, fragment: &str) {
        let error = generate_world_drainage(spec).unwrap_err();
        assert_eq!(error.code, "INVALID_WORLD_DRAINAGE");
        assert!(error.message.contains(fragment), "{}", error.message);
    }

    #[test]
    fn rejects_malformed_dimensions_limits_buffers_or_reference_coordinates() {
        let base = standard();
        refuses(&WorldDrainageSpec { width: 0, ..base.spec() }, "positive integers");
        refuses(&WorldDrainageSpec { width: 13_238_273, height: 1, ..base.spec() }, "13,238,272");
        refuses(&WorldDrainageSpec { count: 4097, ..base.spec() }, "between 0 and 4,096");
        refuses(&WorldDrainageSpec { seed: f64::NAN, ..base.spec() }, "integer seed");
        refuses(&WorldDrainageSpec { seed: 1.5, ..base.spec() }, "integer seed");
        refuses(&WorldDrainageSpec { seed: 9_007_199_254_740_992.0, ..base.spec() }, "integer seed");
        refuses(&WorldDrainageSpec { kind: &[0, 0], ..base.spec() }, "lengths");
        refuses(&WorldDrainageSpec { elevation: &[0.0, 0.0], ..base.spec() }, "lengths");
        let point = |x: f64, y: f64| WorldDrainagePoint { x, y };
        let one = vec![vec![point(0.0, 0.0)]];
        refuses(&WorldDrainageSpec { reference_rivers: Some(&one), ..base.spec() }, "at least two points");
        for line in [vec![point(-1.0, 0.0), point(1.0, 0.0)], vec![point(0.0, 0.0), point(48.0, 0.0)], vec![point(0.0, 0.0), point(1.0, f64::NAN)]] {
            let hints = vec![line];
            refuses(&WorldDrainageSpec { reference_rivers: Some(&hints), ..base.spec() }, "inside the raster");
        }
    }

    #[test]
    fn rejects_invalid_land_height() {
        for value in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
            let mut spec = standard();
            let pixel = 20 * spec.width + 24;
            spec.elevation[pixel] = value;
            refuses(&spec.spec(), "elevations");
        }
    }

    #[test]
    fn rejects_unknown_kinds_and_positive_water_elevations() {
        let mut spec = standard();
        spec.kind[0] = 3;
        refuses(&spec.spec(), "unknown");
        spec.kind[0] = 0;
        spec.elevation[0] = 0.1;
        refuses(&spec.spec(), "elevations");
    }

    #[test]
    fn hash_of_zero_is_zero_and_the_seed_wraps_like_to_int32() {
        assert_eq!(hash(0, 0), 0);
        // `Math.imul(seed, ...)` reads a seed above 2^32 modulo 2^32.
        assert_eq!(hash(5, to_int32(4_294_967_296.0 + 7.0)), hash(5, 7));
    }
}
