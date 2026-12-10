//! Ported from `src/hoi4_agent_tools/map/world.ts` (`Random`, `growClusters`).
//!
//! The seeded generator and the region growth that both `create_world` and `add_landmass` use to
//! group provinces into states and strategic regions.

use std::collections::{HashMap, HashSet};

use super::math::to_int32;

/// `Random` of `world.ts`: a mulberry32 stream. Every number a generated world draws comes from
/// one of these, so a seed always produces the same world.
#[derive(Clone, Debug)]
pub struct Random {
    state: u32,
}

impl Random {
    /// `(seed ^ 0x9e3779b9) >>> 0`: the seed is a JS number, so it passes through ToInt32 first.
    pub fn new(seed: f64) -> Self {
        Self { state: (to_int32(seed) ^ 0x9e37_79b9_u32 as i32) as u32 }
    }

    /// The next value in `[0, 1)`.
    #[allow(clippy::should_implement_trait)] // `next` mirrors the TS method; the stream never ends.
    pub fn next(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x6d2b_79f5);
        let value = self.state;
        let mut value = ((value ^ (value >> 15)) as i32).wrapping_mul((value | 1) as i32);
        // `value + Math.imul(...)` is an exact f64 sum of two i32 values that `^=` wraps with
        // ToInt32, which is a wrapping i32 addition.
        value ^= value.wrapping_add((value ^ ((value as u32) >> 7) as i32).wrapping_mul(value | 61));
        f64::from((value ^ ((value as u32) >> 14) as i32) as u32) / 4_294_967_296.0
    }

    /// `Math.floor(this.next() * limit)`, kept as a JS number.
    pub fn int(&mut self, limit: f64) -> f64 {
        (self.next() * limit).floor()
    }
}

/// A Fenwick tree over the first-occurrence positions of the members, so the `k`-th member still
/// pending is found in logarithmic time. This reproduces `[...pending][k]` of the TS `Set`, whose
/// iteration is the insertion order minus the deleted members.
struct PendingOrder {
    tree: Vec<i64>,
}

impl PendingOrder {
    fn new(len: usize) -> Self {
        let mut tree = vec![0; len + 1];
        for i in 1..=len {
            tree[i] += 1;
            let parent = i + (i & i.wrapping_neg());
            if parent <= len {
                tree[parent] += tree[i];
            }
        }
        Self { tree }
    }

    fn remove(&mut self, position: usize) {
        let mut i = position + 1;
        while i < self.tree.len() {
            self.tree[i] -= 1;
            i += i & i.wrapping_neg();
        }
    }

    /// The position of the `k`-th (0-based) remaining entry.
    fn nth(&self, k: usize) -> usize {
        let len = self.tree.len() - 1;
        let mut remaining = k as i64 + 1;
        let mut position = 0;
        let mut step = len.next_power_of_two();
        while step > 0 {
            let next = position + step;
            if next <= len && self.tree[next] < remaining {
                position = next;
                remaining -= self.tree[next];
            }
            step >>= 1;
        }
        position
    }
}

/// `growClusters`: partitions `members` into connected clusters of roughly `target` weight, then
/// absorbs clusters smaller than a third of the target into a neighbouring one and renumbers the
/// survivors densely from 0.
///
/// The result is the TS `Map<member, cluster>` as its entries in insertion order: a member's
/// position is fixed when it first joins a cluster, and absorption or renumbering changes only its
/// value, as `Map.set` on an existing key does. `weight` is the TS default `() => 1` when callers
/// pass `|_| 1.0`.
pub fn grow_clusters(members: &[i64], neighbors: impl Fn(i64) -> Vec<i64>, target: f64, random: &mut Random, weight: impl Fn(i64) -> f64) -> Vec<(i64, usize)> {
    let member_set: HashSet<i64> = members.iter().copied().collect();
    // `new Set(members)`: the first occurrence of each member fixes its order.
    let mut unique: Vec<i64> = Vec::with_capacity(member_set.len());
    let mut position_of: HashMap<i64, usize> = HashMap::with_capacity(member_set.len());
    for &member in members {
        if let std::collections::hash_map::Entry::Vacant(slot) = position_of.entry(member) {
            slot.insert(unique.len());
            unique.push(member);
        }
    }
    let mut pending: HashSet<i64> = member_set.clone();
    let mut order = PendingOrder::new(unique.len());
    let mut cluster: Vec<(i64, usize)> = Vec::with_capacity(unique.len());
    let mut slot_of: HashMap<i64, usize> = HashMap::with_capacity(unique.len());
    let mut cluster_id = 0usize;
    while !pending.is_empty() {
        // Start each cluster from the remaining member with the fewest remaining neighbours, so
        // clusters fill pockets before open ground.
        let pick = random.int(pending.len() as f64) as usize;
        let start = unique[order.nth(pick)];
        let mut queue: std::collections::VecDeque<i64> = std::collections::VecDeque::from([start]);
        let mut filled = 0.0;
        while filled < target {
            let Some(current) = queue.pop_front() else { break };
            if !pending.remove(&current) {
                continue;
            }
            order.remove(position_of[&current]);
            slot_of.insert(current, cluster.len());
            cluster.push((current, cluster_id));
            filled += weight(current);
            for next in neighbors(current) {
                if member_set.contains(&next) && pending.contains(&next) {
                    queue.push_back(next);
                }
            }
        }
        cluster_id += 1;
    }
    // Absorb tiny leftover clusters into a neighbouring one.
    let mut sizes: HashMap<usize, i64> = HashMap::new();
    for &(_, id) in &cluster {
        *sizes.entry(id).or_insert(0) += 1;
    }
    for &member in members {
        let id = cluster[slot_of[&member]].1;
        if (sizes.get(&id).copied().unwrap_or(0) as f64) * 3.0 >= target || target <= 2.0 {
            continue;
        }
        for next in neighbors(member) {
            let Some(&slot) = slot_of.get(&next) else { continue };
            let other = cluster[slot].1;
            if other != id && member_set.contains(&next) {
                let own = sizes.get(&id).copied().unwrap_or(1);
                sizes.insert(id, own - 1);
                *sizes.entry(other).or_insert(0) += 1;
                cluster[slot_of[&member]].1 = other;
                break;
            }
        }
    }
    // Absorption can empty a cluster. Native region identifiers and reported counts must agree.
    let mut survivors: Vec<usize> = cluster.iter().map(|&(_, id)| id).collect::<HashSet<_>>().into_iter().collect();
    survivors.sort_unstable();
    let dense: HashMap<usize, usize> = survivors.into_iter().enumerate().map(|(index, id)| (id, index)).collect();
    for entry in &mut cluster {
        entry.1 = dense[&entry.1];
    }
    cluster
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First values from Node running the TS class body verbatim.
    #[test]
    fn random_matches_node() {
        let cases: [(f64, [f64; 3], [f64; 2]); 6] = [
            (0.0, [0.3588899802416563, 0.10590326134115458, 0.675290479324758], [9.0, 101.0]),
            (1.0, [0.18967728852294385, 0.31778763560578227, 0.7830808095168322], [5.0, 781.0]),
            (42.0, [0.4813160905614495, 0.9852536325342953, 0.7379171899519861], [6.0, 703.0]),
            (-7.0, [0.7811260817106813, 0.4673962155357003, 0.5044186774175614], [5.0, 813.0]),
            (4_294_967_295.0, [0.9919345872476697, 0.46276153065264225, 0.22555770655162632], [5.0, 920.0]),
            (3.7, [0.8914504204876721, 0.006544230971485376, 0.21408124826848507], [3.0, 524.0]),
        ];
        for (seed, next, ints) in cases {
            let mut random = Random::new(seed);
            for expected in next {
                assert_eq!(random.next(), expected, "seed {seed}");
            }
            assert_eq!(random.int(10.0), ints[0], "seed {seed}");
            assert_eq!(random.int(1000.0), ints[1], "seed {seed}");
        }
    }

    fn grid(width: i64, height: i64) -> impl Fn(i64) -> Vec<i64> {
        move |p| {
            let x = p % width;
            let y = (p - x) / width;
            let mut out = Vec::new();
            if x > 0 {
                out.push(p - 1);
            }
            if x < width - 1 {
                out.push(p + 1);
            }
            if y > 0 {
                out.push(p - width);
            }
            if y < height - 1 {
                out.push(p + width);
            }
            out
        }
    }

    /// Expected entries are Node's `[...growClusters(...)]` on the same 5x4 grid.
    #[test]
    fn grow_clusters_matches_node_on_a_grid() {
        let members: Vec<i64> = (0..20).collect();
        let result = grow_clusters(&members, grid(5, 4), 6.0, &mut Random::new(7.0), |_| 1.0);
        let expected: Vec<(i64, usize)> = vec![
            (19, 0),
            (18, 0),
            (14, 0),
            (17, 0),
            (13, 0),
            (9, 0),
            (4, 1),
            (3, 1),
            (2, 1),
            (8, 1),
            (1, 1),
            (7, 1),
            (12, 2),
            (11, 2),
            (10, 2),
            (6, 2),
            (16, 2),
            (5, 2),
            (0, 1),
            (15, 2),
        ];
        assert_eq!(result, expected);

        let holed: Vec<i64> = (0..20).filter(|&m| m != 7 && m != 12).collect();
        let result = grow_clusters(&holed, grid(5, 4), 4.0, &mut Random::new(3.0), |id| if id % 3 == 0 { 2.0 } else { 1.0 });
        let expected: Vec<(i64, usize)> = vec![
            (18, 0),
            (17, 0),
            (19, 0),
            (0, 1),
            (1, 1),
            (5, 1),
            (4, 2),
            (3, 2),
            (9, 2),
            (8, 3),
            (13, 3),
            (14, 3),
            (11, 4),
            (10, 4),
            (6, 4),
            (16, 5),
            (15, 5),
            (2, 1),
        ];
        assert_eq!(result, expected);
    }

    #[test]
    fn grow_clusters_keeps_first_occurrence_of_duplicate_members() {
        let result = grow_clusters(&[5, 3, 5, 1, 3], grid(5, 4), 2.5, &mut Random::new(11.0), |_| 1.0);
        assert_eq!(result, vec![(5, 0), (1, 1), (3, 2)]);
    }

    #[test]
    fn pending_order_finds_the_kth_remaining_entry() {
        let mut order = PendingOrder::new(6);
        assert_eq!((0..6).map(|k| order.nth(k)).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
        order.remove(0);
        order.remove(3);
        assert_eq!((0..4).map(|k| order.nth(k)).collect::<Vec<_>>(), vec![1, 2, 4, 5]);
    }
}
