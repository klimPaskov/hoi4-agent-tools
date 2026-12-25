// Public API: `cluster_provinces(members: &[usize], graph: &ProvinceGraph, options: &ClusterOptions, hooks: &ClusterHooks) -> OrderedMap<usize, usize>`, `ClusterOptions { min, target, max: f64, lambda, hard_barrier, unlike_ground: Option<f64> }`, `ClusterHooks { group, label: Option<&dyn Fn(usize) -> i64> }` (both with `Default`).
//! Ported from `src/hoi4_agent_tools/map/partition-groups.ts`.
//!
//! States and strategic regions as agglomerative clusters of provinces (ADR 0058). The pair of
//! clusters with the best affinity merges first, where affinity is the border they share, damped on
//! natural lines (a state seldom straddles a river or a range) and between unlike ground, divided by
//! the square root of the two perimeters so clusters stay compact, and tapered towards zero as the
//! merged size nears its maximum. Pairs that a hard line separates merge last. Everything is
//! deterministic: ties go to the lower ids.

use std::collections::HashMap;

use super::graph::ProvinceGraph;
use crate::model::OrderedMap;

/// `ClusterOptions`: the size band and the damping of a clustering run.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClusterOptions {
    /// Fewest members a cluster should have; smaller clusters merge with priority.
    pub min: f64,
    /// The size merges are happy to reach.
    pub target: f64,
    /// The size no merge may exceed.
    pub max: f64,
    /// How strongly shared border on a natural line is discounted. Default 12.
    pub lambda: Option<f64>,
    /// A shared border whose mean strength is above this is a hard line. Default 0.6.
    pub hard_barrier: Option<f64>,
    /// Affinity left when the two provinces are unlike ground. Default 0.55.
    pub unlike_ground: Option<f64>,
}

/// `ClusterHooks`: per-province values the clustering compares (a JS number, here an integer).
#[derive(Clone, Copy, Default)]
pub struct ClusterHooks<'a> {
    /// Provinces with different group values never share a cluster (a region, a sea, a country).
    pub group: Option<&'a dyn Fn(usize) -> i64>,
    /// Ground class of a province; unlike neighbours attract less.
    pub label: Option<&'a dyn Fn(usize) -> i64>,
}

/// An insertion-ordered `Map<number, number>` with deletion, as the JS `Map` the TS keeps per
/// cluster: setting an existing key keeps its place, deleting and setting again appends.
#[derive(Default)]
struct LinkMap {
    entries: Vec<Option<(usize, f64)>>,
    slots: HashMap<usize, usize>,
}

impl LinkMap {
    fn get(&self, key: usize) -> Option<f64> {
        self.slots.get(&key).and_then(|&slot| self.entries[slot]).map(|(_, value)| value)
    }

    fn set(&mut self, key: usize, value: f64) {
        match self.slots.get(&key) {
            Some(&slot) => self.entries[slot] = Some((key, value)),
            None => {
                self.slots.insert(key, self.entries.len());
                self.entries.push(Some((key, value)));
            }
        }
    }

    fn delete(&mut self, key: usize) {
        if let Some(slot) = self.slots.remove(&key) {
            self.entries[slot] = None;
            if self.entries.len() > 32 && self.entries.len() > 2 * self.slots.len() {
                // Compact in order, so iteration is unchanged.
                self.entries.retain(Option::is_some);
                for (slot, entry) in self.entries.iter().enumerate() {
                    if let Some((key, _)) = entry {
                        self.slots.insert(*key, slot);
                    }
                }
            }
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.slots.clear();
    }

    /// The entries in insertion order (a snapshot, so the caller may change other maps meanwhile).
    fn items(&self) -> Vec<(usize, f64)> {
        self.entries.iter().flatten().copied().collect()
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    score: f64,
    a: usize,
    b: usize,
    version_a: i32,
    version_b: i32,
}

/// A binary max-heap keyed by score, then by the lower ids.
#[derive(Default)]
struct CandidateHeap {
    items: Vec<Candidate>,
}

impl CandidateHeap {
    fn before(x: &Candidate, y: &Candidate) -> bool {
        if x.score != y.score {
            return x.score > y.score;
        }
        if x.a != y.a {
            return x.a < y.a;
        }
        x.b < y.b
    }

    fn push(&mut self, item: Candidate) {
        let items = &mut self.items;
        let mut i = items.len();
        items.push(item);
        while i > 0 {
            let parent = (i - 1) >> 1;
            if !Self::before(&items[i], &items[parent]) {
                break;
            }
            items.swap(i, parent);
            i = parent;
        }
    }

    fn pop(&mut self) -> Option<Candidate> {
        let items = &mut self.items;
        if items.is_empty() {
            return None;
        }
        let top = items[0];
        let last = items.pop().expect("a non-empty heap");
        if !items.is_empty() {
            items[0] = last;
            let mut i = 0;
            loop {
                let l = i * 2 + 1;
                let r = l + 1;
                let mut best = i;
                if l < items.len() && Self::before(&items[l], &items[best]) {
                    best = l;
                }
                if r < items.len() && Self::before(&items[r], &items[best]) {
                    best = r;
                }
                if best == i {
                    break;
                }
                items.swap(i, best);
                i = best;
            }
        }
        Some(top)
    }
}

/// Cluster `members` (province ids) over the graph. Returns the cluster of every member, numbered
/// from 0 by the smallest member id of each cluster, in the order of the sorted members.
pub fn cluster_provinces(members: &[usize], graph: &ProvinceGraph, options: &ClusterOptions, hooks: &ClusterHooks) -> OrderedMap<usize, usize> {
    let lambda = options.lambda.unwrap_or(12.0);
    let hard = options.hard_barrier.unwrap_or(0.6);
    let unlike = options.unlike_ground.unwrap_or(0.55);
    let mut sorted: Vec<usize> = members.to_vec();
    sorted.sort();
    let mut local: HashMap<usize, usize> = HashMap::new();
    for (index, &id) in sorted.iter().enumerate() {
        local.insert(id, index);
    }
    let n = sorted.len();
    let mut size_of = vec![1i32; n];
    let mut perimeter = vec![0f64; n];
    let mut version = vec![0i32; n];
    let mut alive = vec![1u8; n];
    let mut affinity: Vec<LinkMap> = (0..n).map(|_| LinkMap::default()).collect();
    let mut shared: Vec<LinkMap> = (0..n).map(|_| LinkMap::default()).collect();
    for i in 0..n {
        let id = sorted[i];
        // `graph.offsets[id]` past the table reads `undefined` in TS, which makes the loop empty.
        let (start, end) = match (graph.offsets.get(id), graph.offsets.get(id + 1)) {
            (Some(&start), Some(&end)) => (start as usize, end as usize),
            _ => (0, 0),
        };
        for e in start..end {
            perimeter[i] += f64::from(graph.length[e]);
            let target = graph.to[e] as usize;
            let Some(&other) = local.get(&target) else { continue };
            if other == i {
                continue;
            }
            if let Some(group) = hooks.group
                && group(id) != group(target)
            {
                continue;
            }
            let strength = f64::from(graph.barrier[e]);
            let damp = 1.0 / ((1.0 + lambda * strength) * (1.0 + lambda * strength));
            let mut weight = f64::from(graph.length[e]) * damp;
            if strength > hard {
                weight *= 0.05;
            }
            if let Some(label) = hooks.label
                && label(id) != label(target)
            {
                weight *= unlike;
            }
            affinity[i].set(other, weight);
            shared[i].set(other, f64::from(graph.length[e]));
        }
    }
    let mut heap = CandidateHeap::default();
    let score_of = |affinity: &[LinkMap], size_of: &[i32], perimeter: &[f64], a: usize, b: usize| -> f64 {
        let total = f64::from(size_of[a]) + f64::from(size_of[b]);
        if total > options.max {
            return 0.0;
        }
        let mut factor = if total <= options.target { 1.0 } else { (options.max - total) / (options.max - options.target + 1.0) };
        let small = f64::from(size_of[a].min(size_of[b])) < options.min;
        if small {
            factor = factor.max(0.05) * 2.0;
        }
        if factor <= 0.0 {
            return 0.0;
        }
        let base = affinity[a].get(b).unwrap_or(f64::NAN);
        (base / (perimeter[a].max(1.0) * perimeter[b].max(1.0)).sqrt()) * factor
    };
    let offer = |heap: &mut CandidateHeap, affinity: &[LinkMap], size_of: &[i32], perimeter: &[f64], version: &[i32], a: usize, b: usize| {
        let low = a.min(b);
        let high = a.max(b);
        let score = score_of(affinity, size_of, perimeter, low, high);
        if score > 0.0 {
            heap.push(Candidate { score, a: low, b: high, version_a: version[low], version_b: version[high] });
        }
    };
    for i in 0..n {
        for (other, _) in affinity[i].items() {
            if other > i {
                offer(&mut heap, &affinity, &size_of, &perimeter, &version, i, other);
            }
        }
    }
    let mut parent: Vec<usize> = (0..n).collect();
    while let Some(top) = heap.pop() {
        let (a, b) = (top.a, top.b);
        if alive[a] == 0 || alive[b] == 0 || version[a] != top.version_a || version[b] != top.version_b {
            continue;
        }
        // Merge b into a. Only pairs that involve a change, so only a's version moves on.
        let between = shared[a].get(b).unwrap_or(0.0);
        perimeter[a] = perimeter[a] + perimeter[b] - 2.0 * between;
        size_of[a] += size_of[b];
        alive[b] = 0;
        parent[b] = a;
        affinity[a].delete(b);
        shared[a].delete(b);
        for (c, weight) in affinity[b].items() {
            if c == a {
                continue;
            }
            let combined = affinity[a].get(c).unwrap_or(0.0) + weight;
            let length = shared[a].get(c).unwrap_or(0.0) + shared[b].get(c).unwrap_or(0.0);
            affinity[a].set(c, combined);
            shared[a].set(c, length);
            affinity[c].delete(b);
            shared[c].delete(b);
            affinity[c].set(a, combined);
            shared[c].set(a, length);
        }
        affinity[b].clear();
        shared[b].clear();
        version[a] = version[a].wrapping_add(1);
        for (c, _) in affinity[a].items() {
            offer(&mut heap, &affinity, &size_of, &perimeter, &version, a, c);
        }
    }
    // Number clusters by their smallest member (members are sorted, so the first one seen).
    let root = |i: usize| -> usize {
        let mut r = i;
        while parent[r] != r {
            r = parent[r];
        }
        r
    };
    let mut dense: HashMap<usize, usize> = HashMap::new();
    let mut result: OrderedMap<usize, usize> = OrderedMap::default();
    for (i, &member) in sorted[..n].iter().enumerate() {
        let r = root(i);
        let id = match dense.get(&r) {
            Some(&id) => id,
            None => {
                let id = dense.len();
                dense.insert(r, id);
                id
            }
        };
        result.set(member, id);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::partition::graph::{ProvinceGraphInput, build_province_graph};

    /// A grid of `cols x rows` square provinces of 4x4 pixels on a `4 * cols` wide raster, all land;
    /// `river_after_column` puts a full-strength line along the east edge of that column and a second
    /// one along the seam, where the graph joins the last column to the first.
    fn grid(cols: usize, rows: usize, river_after_column: Option<usize>) -> ProvinceGraph {
        let (width, height) = (cols * 4, rows * 4);
        let mut pixel = vec![0i32; width * height];
        let mut barrier = vec![0u8; width * height];
        for y in 0..height {
            for x in 0..width {
                pixel[y * width + x] = ((y / 4) * cols + x / 4) as i32;
                if let Some(c) = river_after_column
                    && (x == c * 4 + 3 || x == c * 4 + 4 || x == 0 || x == width - 1)
                {
                    barrier[y * width + x] = 255;
                }
            }
        }
        let count = cols * rows;
        let kind = vec![1u8; count];
        let size = vec![16u32; count];
        let zero = vec![0.0f64; count];
        build_province_graph(&ProvinceGraphInput {
            width,
            height,
            pixel: &pixel,
            kind: &kind,
            size: &size,
            sum_x: &zero,
            sum_y: &zero,
            barrier: Some(&barrier),
        })
        .unwrap()
    }

    fn clusters_of(map: &OrderedMap<usize, usize>) -> Vec<(usize, usize)> {
        map.iter().map(|(&a, &b)| (a, b)).collect()
    }

    /// `handles empty, single and tiny groups`.
    #[test]
    fn handles_empty_single_and_tiny_groups() {
        let graph = grid(4, 4, None);
        let options = ClusterOptions { min: 2.0, target: 4.0, max: 6.0, ..Default::default() };
        assert_eq!(cluster_provinces(&[], &graph, &options, &ClusterHooks::default()).len(), 0);
        let one = cluster_provinces(&[5], &graph, &options, &ClusterHooks::default());
        assert_eq!(clusters_of(&one), vec![(5, 0)]);
    }

    /// `keeps clusters inside the size limits and numbers them by smallest member`, plus determinism.
    #[test]
    fn keeps_clusters_inside_the_size_limits_and_numbers_them_by_smallest_member() {
        let graph = grid(8, 6, None);
        let members: Vec<usize> = (0..48).collect();
        let options = ClusterOptions { min: 2.0, target: 6.0, max: 9.0, ..Default::default() };
        let clusters = cluster_provinces(&members, &graph, &options, &ClusterHooks::default());
        assert_eq!(clusters.len(), 48);
        let mut sizes: HashMap<usize, Vec<usize>> = HashMap::new();
        for (&id, &cluster) in clusters.iter() {
            sizes.entry(cluster).or_default().push(id);
        }
        let mut previous: i64 = -1;
        let mut ordered: Vec<_> = sizes.iter().collect();
        ordered.sort_by_key(|(cluster, _)| **cluster);
        for (_, group) in ordered {
            assert!(group.len() <= 9);
            let first = *group.iter().min().unwrap() as i64;
            assert!(first > previous);
            previous = first;
        }
        let again = cluster_provinces(&members, &graph, &options, &ClusterHooks::default());
        assert_eq!(clusters_of(&again), clusters_of(&clusters));
    }

    /// `clusters regions of land and sea, never mixing the groups the caller names`.
    #[test]
    fn never_mixes_the_groups_the_caller_names() {
        let graph = grid(8, 6, None);
        let members: Vec<usize> = (0..48).collect();
        let options = ClusterOptions { min: 2.0, target: 40.0, max: 80.0, ..Default::default() };
        let group = |id: usize| (id % 2) as i64;
        let grouped = cluster_provinces(&members, &graph, &options, &ClusterHooks { group: Some(&group), label: None });
        for (&id, &cluster) in grouped.iter() {
            for (&other, &other_cluster) in grouped.iter() {
                if cluster == other_cluster {
                    assert_eq!(other % 2, id % 2);
                }
            }
        }
    }

    /// `avoids joining across a river or a wall when it can`: a river down the middle of the grid
    /// keeps the two halves apart when each half fits one cluster.
    #[test]
    fn avoids_joining_across_a_river_when_it_can() {
        let graph = grid(4, 3, Some(1));
        let members: Vec<usize> = (0..12).collect();
        let options = ClusterOptions { min: 2.0, target: 6.0, max: 6.0, ..Default::default() };
        let clusters = cluster_provinces(&members, &graph, &options, &ClusterHooks::default());
        for row in 0..3 {
            assert_eq!(clusters.get(&(row * 4)), clusters.get(&(row * 4 + 1)));
            assert_ne!(clusters.get(&(row * 4 + 1)), clusters.get(&(row * 4 + 2)));
        }
    }
}
