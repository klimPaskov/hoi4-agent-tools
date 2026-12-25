// Public API: `build_province_graph(&ProvinceGraphInput) -> Result<ProvinceGraph, MapError>`, `province_edge_costs(&ProvinceGraph, &EdgeCostOptions) -> Vec<f32>`, `ProvinceGraph`, `ProvinceGraphInput`, `EdgeCostOptions`, `build_province_graph_from_provinces`.
//! Ported from `src/hoi4_agent_tools/map/partition-graph.ts`.
//!
//! The province graph with edge weights (ADR 0058): who touches whom, how long the shared border
//! is, and how much of it lies on a natural line. States and strategic regions are clustered on it,
//! and the territory assignment service reuses it to grow countries over the same edges. Adjacency
//! wraps east-west like the province builder's does.
//!
//! Rust-only differences, both refusals instead of silent typed-array behaviour: a province id
//! outside `0..count` on a border returns `MAP_PARTITION_GRAPH_INVALID` (the TS wrote it past the
//! end of a typed array, where the write is lost).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::model::MapError;
use crate::relief::provinces::WorldProvinces;

/// The most provinces the graph supports (a province id is packed into 16 bits of an edge key).
const MAX_PROVINCES: usize = 65_535;

/// A multiplicative hasher for the packed edge keys: the keys are already well spread numbers.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(*byte)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (value ^ (value >> 29)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// `ProvinceGraphInput`: the province raster with the per-province sums the graph needs.
#[derive(Clone, Copy, Debug)]
pub struct ProvinceGraphInput<'a> {
    pub width: usize,
    pub height: usize,
    /// Province id per pixel.
    pub pixel: &'a [i32],
    /// 0 = sea, 1 = land, 2 = lake, per province id (`kind.length` is the province count).
    pub kind: &'a [u8],
    /// Pixel sums per province, for centroids.
    pub size: &'a [u32],
    pub sum_x: &'a [f64],
    pub sum_y: &'a [f64],
    /// Natural-line strength 0 to 255 per pixel; without it every edge has barrier 0.
    pub barrier: Option<&'a [u8]>,
}

/// Compressed-row adjacency. The neighbours of province `i` are `to[offsets[i]]` up to (not
/// including) `to[offsets[i + 1]]`, in ascending order. Every undirected edge appears once in each
/// direction with the same `length` and `barrier`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProvinceGraph {
    pub count: usize,
    pub kind: Vec<u8>,
    pub offsets: Vec<i32>,
    pub to: Vec<i32>,
    /// Pixel edges shared by the two provinces.
    pub length: Vec<u32>,
    /// Mean natural-line strength along the shared border, 0 (none) to 1 (a river or wall).
    pub barrier: Vec<f32>,
    /// Centroid of every province in pixels; the x of a province split by the seam is its mean.
    pub center_x: Vec<f32>,
    pub center_y: Vec<f32>,
    pub width: usize,
    pub height: usize,
    pub size: Vec<u32>,
}

fn invalid(message: &str) -> MapError {
    MapError::plain("MAP_PARTITION_GRAPH_INVALID", message)
}

/// Build the weighted graph in one pass over the province raster.
pub fn build_province_graph(input: &ProvinceGraphInput) -> Result<ProvinceGraph, MapError> {
    let ProvinceGraphInput { width, height, pixel, barrier, .. } = *input;
    let count = input.kind.len();
    if pixel.len() != width * height {
        return Err(invalid("The province raster does not match the map dimensions"));
    }
    if barrier.is_some_and(|plane| plane.len() != pixel.len()) {
        return Err(invalid("The barrier plane does not match the map dimensions"));
    }
    if count > MAX_PROVINCES {
        return Err(invalid("The graph supports 65,535 provinces"));
    }
    let mut index: HashMap<u64, usize, BuildHasherDefault<KeyHasher>> = HashMap::default();
    let mut length_list: Vec<u32> = Vec::new();
    let mut sum_list: Vec<f64> = Vec::new();
    let mut from_list: Vec<i32> = Vec::new();
    let mut to_list: Vec<i32> = Vec::new();
    // `add` of the TS, as a closure over the lists; `Err` for an id the table does not hold.
    let mut add = |a: i32, b: i32, strength: u8| -> Result<(), MapError> {
        let (low, high) = if a < b { (a, b) } else { (b, a) };
        let key = (low as u64).wrapping_mul(65_536).wrapping_add(high as u64);
        let slot = match index.get(&key) {
            Some(&slot) => slot,
            None => {
                if low < 0 || high as usize >= count {
                    return Err(invalid("The province raster names a province the province table does not hold"));
                }
                let slot = from_list.len();
                from_list.push(low);
                to_list.push(high);
                length_list.push(0);
                sum_list.push(0.0);
                index.insert(key, slot);
                slot
            }
        };
        length_list[slot] += 1;
        sum_list[slot] += f64::from(strength);
        Ok(())
    };
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let p = row + x;
            let id = pixel[p];
            let east = if x + 1 < width { p + 1 } else { row };
            let other = pixel[east];
            if other != id {
                add(id, other, barrier.map_or(0, |plane| plane[p].max(plane[east])))?;
            }
            if y + 1 < height {
                let south = p + width;
                let below = pixel[south];
                if below != id {
                    add(id, below, barrier.map_or(0, |plane| plane[p].max(plane[south])))?;
                }
            }
        }
    }
    let edges = from_list.len();
    let mut degree = vec![0i32; count + 1];
    for e in 0..edges {
        degree[from_list[e] as usize + 1] += 1;
        degree[to_list[e] as usize + 1] += 1;
    }
    for i in 0..count {
        degree[i + 1] += degree[i];
    }
    let offsets = degree;
    let mut cursor: Vec<i32> = offsets[..count].to_vec();
    let total_edges = offsets[count] as usize;
    let mut to = vec![0i32; total_edges];
    let mut length = vec![0u32; total_edges];
    let mut mean = vec![0f32; total_edges];
    // Edges sorted by (low, high) keep every row ascending without a second sort.
    let mut order: Vec<usize> = (0..edges).collect();
    order.sort_by(|&a, &b| from_list[a].cmp(&from_list[b]).then(to_list[a].cmp(&to_list[b])));
    for &e in &order {
        let a = from_list[e] as usize;
        let b = to_list[e];
        let strength = sum_list[e] / f64::from(length_list[e]) / 255.0;
        let slot = cursor[a] as usize;
        to[slot] = b;
        length[slot] = length_list[e];
        mean[slot] = strength as f32;
        cursor[a] += 1;
    }
    for &e in &order {
        let a = from_list[e];
        let b = to_list[e] as usize;
        let strength = sum_list[e] / f64::from(length_list[e]) / 255.0;
        let slot = cursor[b] as usize;
        to[slot] = a;
        length[slot] = length_list[e];
        mean[slot] = strength as f32;
        cursor[b] += 1;
    }
    // Rows now hold the high-numbered neighbours of each province, then the low-numbered ones.
    sort_rows(&offsets, &mut to, &mut length, &mut mean);
    let kind = input.kind.to_vec();
    let size: Vec<u32> = (0..count).map(|i| input.size.get(i).copied().unwrap_or(0)).collect();
    let mut center_x = vec![0f32; count];
    let mut center_y = vec![0f32; count];
    for i in 0..count {
        let n = f64::from(size[i].max(1));
        center_x[i] = (input.sum_x.get(i).copied().unwrap_or(f64::NAN) / n) as f32;
        center_y[i] = (input.sum_y.get(i).copied().unwrap_or(f64::NAN) / n) as f32;
    }
    Ok(ProvinceGraph { count, kind, offsets, to, length, barrier: mean, center_x, center_y, width, height, size })
}

/// The graph of a finished partition: the sums of `provinces` as the inputs `buildProvinceGraph`
/// reads them (`partition.ts` passes exactly these arrays).
pub fn build_province_graph_from_provinces(width: usize, height: usize, provinces: &WorldProvinces, barrier: Option<&[u8]>) -> Result<ProvinceGraph, MapError> {
    let size: Vec<u32> = provinces.size.iter().map(|&n| n as u32).collect();
    let sum_x: Vec<f64> = provinces.sum_x.iter().map(|&n| n as f64).collect();
    let sum_y: Vec<f64> = provinces.sum_y.iter().map(|&n| n as f64).collect();
    build_province_graph(&ProvinceGraphInput {
        width,
        height,
        pixel: &provinces.pixel,
        kind: &provinces.kind,
        size: &size,
        sum_x: &sum_x,
        sum_y: &sum_y,
        barrier,
    })
}

/// `sortRows`: an insertion sort of every row by neighbour id (rows hold a handful of neighbours).
fn sort_rows(offsets: &[i32], to: &mut [i32], length: &mut [u32], barrier: &mut [f32]) {
    for row in 0..offsets.len().saturating_sub(1) {
        let start = offsets[row] as usize;
        let end = offsets[row + 1] as usize;
        for i in start + 1..end {
            let t = to[i];
            let l = length[i];
            let b = barrier[i];
            let mut j = i;
            while j > start && to[j - 1] > t {
                to[j] = to[j - 1];
                length[j] = length[j - 1];
                barrier[j] = barrier[j - 1];
                j -= 1;
            }
            to[j] = t;
            length[j] = l;
            barrier[j] = b;
        }
    }
}

/// `EdgeCostOptions`: the two multipliers of the edge costs.
#[derive(Clone, Copy, Debug, Default)]
pub struct EdgeCostOptions {
    /// How much a fully natural border (a river or wall) multiplies the cost. Default 6.
    pub barrier: Option<f64>,
    /// Extra cost per unit when the kinds of the two provinces differ (land to water). Default 3.
    pub water: Option<f64>,
}

/// Directed edge costs for growing territory over the graph: centroid distance (across the seam
/// when shorter) times `1 + barrier * strength`, aligned with `graph.to`. Territory assignment
/// runs its Dijkstra on these and may add its own terms.
pub fn province_edge_costs(graph: &ProvinceGraph, options: &EdgeCostOptions) -> Vec<f32> {
    let beta = options.barrier.unwrap_or(6.0);
    let water = options.water.unwrap_or(3.0);
    let width = graph.width as f64;
    let mut cost = vec![0f32; graph.to.len()];
    for a in 0..graph.count {
        for (e, slot) in cost.iter_mut().enumerate().take(graph.offsets[a + 1] as usize).skip(graph.offsets[a] as usize) {
            let b = graph.to[e] as usize;
            let mut dx = f64::from(graph.center_x[a]) - f64::from(graph.center_x[b]);
            if dx > width / 2.0 {
                dx -= width;
            } else if dx < -width / 2.0 {
                dx += width;
            }
            let dy = f64::from(graph.center_y[a]) - f64::from(graph.center_y[b]);
            let distance = (dx * dx + dy * dy).sqrt();
            *slot = (distance * (1.0 + beta * f64::from(graph.barrier[e])) * if graph.kind[a] == graph.kind[b] { 1.0 } else { water }) as f32;
        }
    }
    cost
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_province_input<'a>(pixel: &'a [i32], barrier: Option<&'a [u8]>, sums: &'a (Vec<u32>, Vec<f64>, Vec<f64>)) -> ProvinceGraphInput<'a> {
        ProvinceGraphInput { width: 128, height: 64, pixel, kind: &[1, 1], size: &sums.0, sum_x: &sums.1, sum_y: &sums.2, barrier }
    }

    /// `joins provinces across the east-west seam and measures how natural each border is`.
    #[test]
    fn joins_provinces_across_the_seam_and_measures_how_natural_each_border_is() {
        let (width, height) = (128usize, 64usize);
        let mut pixel = vec![0i32; width * height];
        let mut barrier = vec![0u8; width * height];
        for y in 0..height {
            for x in 0..width {
                pixel[y * width + x] = if x < 64 { 0 } else { 1 };
                // The border between 0 and 1 at x = 63|64 is on a river; the seam at 127|0 is not.
                if x == 63 || x == 64 {
                    barrier[y * width + x] = 255;
                }
            }
        }
        let area = (64 * height) as u32;
        let sums = (vec![area, area], vec![f64::from(32 * area), f64::from(96 * area)], vec![f64::from(32 * area); 2]);
        let graph = build_province_graph(&two_province_input(&pixel, Some(&barrier), &sums)).unwrap();
        assert_eq!(graph.length[0], 2 * height as u32);
        assert!((f64::from(graph.barrier[0]) - 0.5).abs() < 1e-5);
        let cost = province_edge_costs(&graph, &EdgeCostOptions { barrier: Some(6.0), water: None });
        assert!((f64::from(cost[0]) - 64.0 * (1.0 + 6.0 * 0.5)).abs() < 1e-3);
        assert_eq!(cost.len(), graph.to.len());
    }

    /// `refuses a raster or barrier plane of the wrong size`.
    #[test]
    fn refuses_a_raster_or_barrier_plane_of_the_wrong_size() {
        let pixel = vec![0i32; 16];
        let input = ProvinceGraphInput { width: 4, height: 4, pixel: &pixel, kind: &[1], size: &[16], sum_x: &[0.0], sum_y: &[0.0], barrier: None };
        let short = vec![0i32; 5];
        let error = build_province_graph(&ProvinceGraphInput { pixel: &short, ..input }).unwrap_err();
        assert_eq!(error.code, "MAP_PARTITION_GRAPH_INVALID");
        assert!(error.message.contains("does not match"));
        let plane = vec![0u8; 5];
        let error = build_province_graph(&ProvinceGraphInput { barrier: Some(&plane), ..input }).unwrap_err();
        assert!(error.message.contains("does not match"));
    }

    /// `lists every neighbour once in each direction with the shared border length`, on a small raster.
    #[test]
    fn lists_every_neighbour_once_in_each_direction_ascending() {
        let (width, height) = (16usize, 8usize);
        let mut pixel = vec![0i32; width * height];
        for y in 0..height {
            for x in 0..width {
                pixel[y * width + x] = (if x < 8 { 0 } else { 1 }) + (if y < 4 { 0 } else { 2 });
            }
        }
        let kind = [1u8, 1, 0, 2];
        let size = [32u32; 4];
        let sum = [0.0f64; 4];
        let graph =
            build_province_graph(&ProvinceGraphInput { width, height, pixel: &pixel, kind: &kind, size: &size, sum_x: &sum, sum_y: &sum, barrier: None })
                .unwrap();
        // Province 0 touches 1 (east, 4 rows), 2 (south, 8 columns); and 1 across the seam (4 rows).
        let row0: Vec<(i32, u32)> = (graph.offsets[0] as usize..graph.offsets[1] as usize).map(|e| (graph.to[e], graph.length[e])).collect();
        assert_eq!(row0, vec![(1, 8), (2, 8)]);
        let mut directed = 0;
        for a in 0..graph.count {
            let mut previous = -1;
            for e in graph.offsets[a] as usize..graph.offsets[a + 1] as usize {
                assert!(graph.to[e] > previous);
                previous = graph.to[e];
                directed += 1;
            }
        }
        assert_eq!(directed, 8);
    }
}
