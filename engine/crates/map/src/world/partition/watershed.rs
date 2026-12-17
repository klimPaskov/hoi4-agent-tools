//! Ported from `src/hoi4_agent_tools/map/partition-watershed.ts` (packet at5-map-world).
//!
//! The two engines of the feature-aware province partition (ADR 0058): variable-radius dart
//! throwing for seeds and a marker-controlled watershed (multi-source Dijkstra with integer costs
//! in a bucket queue) for borders. Both are deterministic: hashed priorities, no random state, no
//! floating-point function beyond `+ - * /` and `sqrt`. The TS `signal` is dropped: the engine has
//! its own cancellation.

use serde_json::json;

use crate::model::MapError;

/// `hash32(seed, a, b)`: the 32-bit integer hash of the partition. The arguments are JS numbers
/// that always hold integers, and `Math.imul` and `^` read them through ToInt32, which is the low
/// 32 bits of the integer (`b` is `0` where the TS leaves it out).
pub fn hash32(seed: i64, a: i64, b: i64) -> u32 {
    let imul = i32::wrapping_mul;
    let mut n = imul((seed as i32) ^ 0x9e37_79b9_u32 as i32, 0x85eb_ca6b_u32 as i32) ^ imul(a.wrapping_add(0x7f4a_7c15) as i32, 0xc2b2_ae35_u32 as i32);
    n = imul(n ^ ((n as u32) >> 15) as i32, 0x2c1b_3c6d) ^ imul(b.wrapping_add(0x1656_67b1) as i32, 0x297a_2d39);
    n = imul(n ^ ((n as u32) >> 12) as i32, 0x85eb_ca6b_u32 as i32);
    n = imul(n ^ ((n as u32) >> 15) as i32, 0xc2b2_ae35_u32 as i32);
    (n ^ ((n as u32) >> 16) as i32) as u32
}

/// `unit32(value)`: a 32-bit hash as a number in `[0, 1)`.
pub fn unit32(value: u32) -> f64 {
    f64::from(value) / 4_294_967_296.0
}

/// The request of `placeSeeds` (`SeedRequest`).
pub struct SeedRequest<'a> {
    pub width: usize,
    pub height: usize,
    pub kind: &'a [u8],
    /// The kind value to seed: 0 sea, 1 land, 2 lake.
    pub wanted: u8,
    /// Planned province area in pixels at a pixel of the wanted kind.
    pub area_at: &'a dyn Fn(usize) -> f64,
    /// The smallest value `area_at` can return; sets the candidate lattice.
    pub min_area: f64,
    /// Pixels at or above this barrier value are not chosen as seeds.
    pub barrier: Option<&'a [u8]>,
    /// TS default `64` when absent.
    pub avoid_barrier_above: Option<u8>,
    pub seed: i64,
    pub salt: i64,
}

/// Candidates per final seed. Random sequential adsorption reaches about 94% of the jamming
/// density after ten attempts per disc, which fills the map without visible gaps.
const OVERSAMPLE: f64 = 40.0;
/// Dart-throwing spacing over the square root of the planned area (jamming gives 0.834).
pub const SEED_SPACING: f64 = 0.8;

/// Variable-radius Poisson-disc seeds: candidates are drawn per lattice cell with a probability
/// that follows the planned area, ordered by a hashed priority, and accepted when no accepted seed
/// lies closer than the smaller of the two spacings. Returns pixel indices in acceptance order.
pub fn place_seeds(request: &SeedRequest<'_>) -> Result<Vec<i32>, MapError> {
    let (width, height, kind, wanted) = (request.width, request.height, request.kind, request.wanted);
    let salted = request.seed + request.salt;
    let stride_f = f64::max(1.0, (0.35 * SEED_SPACING * request.min_area.sqrt()).floor());
    // `stride` is at least 1; a huge or NaN `minArea` cannot occur (the plan floors it).
    let stride = stride_f as usize;
    let mut cx: Vec<usize> = Vec::new();
    let mut spacing: Vec<f64> = Vec::new();
    let mut keys: Vec<u32> = Vec::new();
    let limit = request.avoid_barrier_above.unwrap_or(64);
    let mut y0 = 0;
    while y0 < height {
        let mut x0 = 0;
        while x0 < width {
            let h = hash32(salted, (x0 as i64) * 0x10001 + 1, y0 as i64);
            let x = (width - 1).min(x0 + (h as usize % stride));
            let y = (height - 1).min(y0 + (((h >> 8) as usize) % stride));
            let pixel = y * width + x;
            x0 += stride;
            if kind[pixel] != wanted {
                continue;
            }
            if let Some(barrier) = request.barrier
                && barrier[pixel] > limit
            {
                continue;
            }
            let area = (request.area_at)(pixel);
            let chance = (OVERSAMPLE * stride_f * stride_f) / area;
            if chance < 1.0 && unit32(hash32(salted, pixel as i64, 7)) >= chance {
                continue;
            }
            cx.push(pixel);
            spacing.push(SEED_SPACING * area.sqrt());
            keys.push(hash32(salted, pixel as i64, 13) >> 4);
        }
        y0 += stride;
    }
    let count = cx.len();
    if count == 0 {
        return Ok(Vec::new());
    }
    if count >= 1 << 24 {
        return Err(MapError::new(
            "MAP_PARTITION_TOO_MANY_CANDIDATES",
            "The planned province areas are too small for this map",
            json!({ "candidates": count }),
        ));
    }
    // `keys[i] * 16_777_216 + i` of a `Float64Array`, sorted ascending: exact below 2^52.
    let mut order: Vec<u64> = (0..count).map(|i| (u64::from(keys[i]) << 24) | i as u64).collect();
    order.sort_unstable();
    let mut smallest = f64::INFINITY;
    for value in &spacing {
        if *value < smallest {
            smallest = *value;
        }
    }
    let cell = smallest / std::f64::consts::SQRT_2;
    let columns = (width as f64 / cell).ceil() as usize + 1;
    let rows = (height as f64 / cell).ceil() as usize + 1;
    let wrapped = (width as f64 / cell).ceil() as i64;
    let mut grid = vec![-1i32; columns * rows];
    let mut seed_pixels: Vec<usize> = Vec::new();
    let mut seed_spacing: Vec<f64> = Vec::new();
    let half = width as f64 / 2.0;
    for entry in order {
        let index = (entry & 0xff_ffff) as usize;
        let pixel = cx[index];
        let d = spacing[index];
        let x = pixel % width;
        let y = (pixel - x) / width;
        let gx = (x as f64 / cell).floor() as i64;
        let gy = (y as f64 / cell).floor() as i64;
        let reach = (d / cell).ceil() as i64;
        let mut free = true;
        let mut dy = -reach;
        while dy <= reach && free {
            let row = gy + dy;
            dy += 1;
            if row < 0 || row >= rows as i64 {
                continue;
            }
            for dx in -reach..=reach {
                let mut column = gx + dx;
                // The map wraps east-west.
                if column < 0 {
                    column += wrapped;
                } else if column >= wrapped {
                    column -= wrapped;
                }
                // A flat index, as the typed array reads it: out of range gives `undefined`, which
                // is no seed.
                let flat = row * columns as i64 + column;
                if flat < 0 || flat as usize >= grid.len() {
                    continue;
                }
                let other = grid[flat as usize];
                if other < 0 {
                    continue;
                }
                let other = other as usize;
                let ox = seed_pixels[other] % width;
                let oy = (seed_pixels[other] - ox) / width;
                let mut ddx = ox as f64 - x as f64;
                if ddx > half {
                    ddx -= width as f64;
                } else if ddx < -half {
                    ddx += width as f64;
                }
                let ddy = oy as f64 - y as f64;
                let near = f64::min(d, seed_spacing[other]);
                if ddx * ddx + ddy * ddy < near * near {
                    free = false;
                    break;
                }
            }
        }
        if !free {
            continue;
        }
        grid[(gy as usize) * columns + gx as usize] = seed_pixels.len() as i32;
        seed_pixels.push(pixel);
        seed_spacing.push(d);
    }
    Ok(seed_pixels.into_iter().map(|pixel| pixel as i32).collect())
}

/// The input of `weightedWatershed` (`WatershedInput`).
pub struct WatershedInput<'a> {
    pub width: usize,
    pub height: usize,
    /// Pixels only exchange labels with pixels of the same kind.
    pub kind: &'a [u8],
    /// Cost multiplier of entering a pixel, 256 for a plain step (see [`STEP_UNIT`]).
    pub step: &'a [u16],
    /// Optional planes whose change between two pixels adds a fixed penalty.
    pub region_id: Option<&'a [u16]>,
    /// TS default `0` when absent.
    pub region_penalty: Option<i32>,
    pub terrain_class: Option<&'a [u8]>,
    /// TS default `0` when absent.
    pub terrain_penalty: Option<i32>,
    /// Seed pixels; the label of seed `i` is `i`.
    pub seeds: &'a [i32],
}

/// A plain step has this multiplier, and costs 10 for a cardinal move and 14 for a diagonal one.
pub const STEP_UNIT: u32 = 256;

/// The bucket queue of the watershed: one stack per cost modulo the bucket count, nodes recycled
/// through a free list.
struct BucketQueue {
    mask: i32,
    heads: Vec<i32>,
    node_pixel: Vec<i32>,
    node_next: Vec<i32>,
    used: usize,
    free: i32,
    live: usize,
}

impl BucketQueue {
    fn push(&mut self, cost: i64, pixel: i32) {
        let node = if self.free >= 0 {
            let node = self.free as usize;
            self.free = self.node_next[node];
            node
        } else {
            if self.used == self.node_pixel.len() {
                let capacity = self.node_pixel.len() * 2;
                self.node_pixel.resize(capacity, 0);
                self.node_next.resize(capacity, 0);
            }
            self.used += 1;
            self.used - 1
        };
        // `cost & mask`: ToInt32 of the cost first.
        let bucket = ((cost as i32) & self.mask) as usize;
        self.node_pixel[node] = pixel;
        self.node_next[node] = self.heads[bucket];
        self.heads[bucket] = node as i32;
        self.live += 1;
    }
}

/// Label every pixel with the seed that reaches it at the least cost. The cost of a move onto pixel
/// `q` is `base * step[q] / 256` plus a penalty when the region or terrain class changes, so
/// wavefronts slow down on natural lines and meet on them. Ties go to the first arrival. The
/// result labels exactly the pixels connected to a seed through pixels of one kind (eight
/// neighbours, wrapping east-west).
pub fn weighted_watershed(input: &WatershedInput<'_>) -> Vec<i32> {
    let (width, height, kind, step, seeds) = (input.width, input.height, input.kind, input.step, input.seeds);
    let total = width * height;
    let region_penalty = i64::from(input.region_penalty.unwrap_or(0));
    let terrain_penalty = i64::from(input.terrain_penalty.unwrap_or(0));
    let region = input.region_id;
    let terrain = input.terrain_class;
    let max_step = step[..total].iter().copied().max().unwrap_or(0);
    let max_cost = ((14 * i64::from(max_step)) >> 8) + 1 + region_penalty + terrain_penalty;
    let mut buckets: i64 = 1;
    while buckets <= max_cost {
        buckets <<= 1;
    }
    let capacity = usize::max(1 << 16, seeds.len() * 4);
    let mut queue = BucketQueue {
        mask: (buckets - 1) as i32,
        heads: vec![-1; buckets as usize],
        node_pixel: vec![0; capacity],
        node_next: vec![0; capacity],
        used: 0,
        free: -1,
        live: 0,
    };
    let mut distance = vec![0x7fff_ffff_i32; total];
    let mut labels = vec![-1i32; total];
    for (i, seed) in seeds.iter().enumerate() {
        let p = *seed as usize;
        if labels[p] != -1 {
            continue;
        }
        labels[p] = i as i32;
        distance[p] = 0;
        queue.push(0, p as i32);
    }
    let relax = |queue: &mut BucketQueue, distance: &mut [i32], labels: &mut [i32], q: usize, from: usize, current: i64, base: i64, label: i32| {
        let mut cost = current + ((base * i64::from(step[q])) >> 8);
        if let Some(region) = region
            && region[q] != region[from]
        {
            cost += region_penalty;
        }
        if let Some(terrain) = terrain
            && terrain[q] != terrain[from]
        {
            cost += terrain_penalty;
        }
        if cost < i64::from(distance[q]) {
            distance[q] = cost as i32;
            labels[q] = label;
            queue.push(cost, q as i32);
        }
    };
    let last = width - 1;
    let mut current: i64 = 0;
    while queue.live > 0 {
        let bucket = ((current as i32) & queue.mask) as usize;
        while queue.heads[bucket] != -1 {
            let node = queue.heads[bucket] as usize;
            queue.heads[bucket] = queue.node_next[node];
            let p = queue.node_pixel[node] as usize;
            queue.node_next[node] = queue.free;
            queue.free = node as i32;
            queue.live -= 1;
            if i64::from(distance[p]) != current {
                continue;
            }
            let y = p / width;
            let x = p - y * width;
            let label = labels[p];
            let here = kind[p];
            let west = if x > 0 { p - 1 } else { p + last };
            let east = if x < last { p + 1 } else { p - last };
            if kind[west] == here {
                relax(&mut queue, &mut distance, &mut labels, west, p, current, 10, label);
            }
            if kind[east] == here {
                relax(&mut queue, &mut distance, &mut labels, east, p, current, 10, label);
            }
            if y > 0 {
                let north = p - width;
                let north_west = if x > 0 { north - 1 } else { north + last };
                let north_east = if x < last { north + 1 } else { north - last };
                if kind[north] == here {
                    relax(&mut queue, &mut distance, &mut labels, north, p, current, 10, label);
                }
                if kind[north_west] == here {
                    relax(&mut queue, &mut distance, &mut labels, north_west, p, current, 14, label);
                }
                if kind[north_east] == here {
                    relax(&mut queue, &mut distance, &mut labels, north_east, p, current, 14, label);
                }
            }
            if y < height - 1 {
                let south = p + width;
                let south_west = if x > 0 { south - 1 } else { south + last };
                let south_east = if x < last { south + 1 } else { south - last };
                if kind[south] == here {
                    relax(&mut queue, &mut distance, &mut labels, south, p, current, 10, label);
                }
                if kind[south_west] == here {
                    relax(&mut queue, &mut distance, &mut labels, south_west, p, current, 14, label);
                }
                if kind[south_east] == here {
                    relax(&mut queue, &mut distance, &mut labels, south_east, p, current, 14, label);
                }
            }
        }
        current += 1;
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash32_matches_node() {
        // Values printed by Node for `hash32` of `partition-watershed.ts`.
        assert_eq!(hash32(0, 0, 0), HASH_0_0_0);
        assert_eq!(hash32(7, 1, 2), HASH_7_1_2);
        assert_eq!(hash32(-5, 123_456_789_012, 99), HASH_NEG5_BIG_99);
        assert_eq!(hash32(4_294_967_303, 1, 0), 1_192_506_748);
        assert_eq!(hash32(7, 1, 0), 1_192_506_748);
    }

    const HASH_0_0_0: u32 = 1_706_481_028;
    const HASH_7_1_2: u32 = 4_027_316_348;
    const HASH_NEG5_BIG_99: u32 = 912_770_198;

    #[test]
    fn floods_from_seeds_stops_at_a_costly_line_and_labels_only_what_a_seed_reaches() {
        let (width, height) = (64usize, 32usize);
        let mut kind = vec![0u8; width * height];
        for y in 0..height {
            for x in 8..56 {
                kind[y * width + x] = 1;
            }
        }
        let mut step = vec![STEP_UNIT as u16; width * height];
        // A costly column at x = 36 shifts the meeting point of two seeds towards it.
        for y in 0..height {
            step[y * width + 36] = (STEP_UNIT * 40) as u16;
        }
        let seeds = [(16 * width + 14) as i32, (16 * width + 50) as i32];
        let labels = weighted_watershed(&WatershedInput {
            width,
            height,
            kind: &kind,
            step: &step,
            region_id: None,
            region_penalty: None,
            terrain_class: None,
            terrain_penalty: None,
            seeds: &seeds,
        });
        // Without the costly column the border would be at x = 32; with it, the west seed's front
        // gets no further than the column.
        assert_eq!(labels[16 * width + 35], 0);
        assert_eq!(labels[16 * width + 37], 1);
        assert_eq!(labels[16 * width + 2], -1);
        assert_eq!(labels[16 * width + 14], 0);
    }

    #[test]
    fn places_seeds_no_closer_than_their_spacing_in_every_component_deterministically() {
        let (width, height) = (256usize, 128usize);
        let kind = vec![1u8; width * height];
        let area = |_pixel: usize| 400.0;
        let request =
            SeedRequest { width, height, kind: &kind, wanted: 1, area_at: &area, min_area: 400.0, barrier: None, avoid_barrier_above: None, seed: 3, salt: 1 };
        let seeds = place_seeds(&request).unwrap();
        assert_eq!(place_seeds(&request).unwrap(), seeds);
        assert!(seeds.len() > 60);
        let mut nearest = f64::INFINITY;
        for i in 0..seeds.len() {
            for j in (i + 1)..seeds.len() {
                let (ax, bx) = (seeds[i] as usize % width, seeds[j] as usize % width);
                let mut dx = ax.abs_diff(bx) as f64;
                dx = dx.min(width as f64 - dx);
                let dy = (seeds[i] as usize / width) as f64 - (seeds[j] as usize / width) as f64;
                nearest = nearest.min((dx * dx + dy * dy).sqrt());
            }
        }
        assert!(nearest >= 0.8 * 400f64.sqrt() - 1.0);
    }

    #[test]
    fn a_watershed_of_a_large_map_labels_every_pixel_of_one_kind() {
        let (width, height) = (512usize, 256usize);
        let kind = vec![1u8; width * height];
        let step = vec![STEP_UNIT as u16; width * height];
        let seeds = [(128 * width + 100) as i32, (128 * width + 400) as i32];
        let labels = weighted_watershed(&WatershedInput {
            width,
            height,
            kind: &kind,
            step: &step,
            region_id: None,
            region_penalty: None,
            terrain_class: None,
            terrain_penalty: None,
            seeds: &seeds,
        });
        assert!(labels.iter().all(|label| *label == 0 || *label == 1));
    }
}
