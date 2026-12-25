//! Orthogonal connector model "O1". The game draws right-angle connectors: a short stem leaves the
//! bottom centre of the parent's plaque, a horizontal bar runs just under the parent, and a long
//! vertical drops in the child's column from the bar into the top of the child's icon. All-to-all
//! bundles and OR groups share one bar at that height.
//!
//! Plaque width and bar placement were confirmed by the in-game run of 2026-11-02 on game 1.19.4.1
//! at the default UI scale and zoom (1 column = 96 px, 1 row = 130 px). Other UI scales and zoom
//! levels are unverified. Ported from `quality/orthogonal.ts`.

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;

use super::types::{QualityBundle, QualityGraph};
use crate::limits::FOCUS_PAIR_COMPARISON_MAX;

pub const ORTHOGONAL_PLAQUE_WIDTH: f64 = 1.61;
pub const ORTHOGONAL_PLAQUE_HEIGHT: f64 = 0.28;
/// A vertical closer than this many columns to another plaque's centre runs through that plaque.
pub const ORTHOGONAL_STEM_CLEARANCE: f64 = ORTHOGONAL_PLAQUE_WIDTH / 2.0;
/// Distance of the horizontal bar below the parent's row.
pub const ORTHOGONAL_BAR_OFFSET: f64 = 0.28;
/// Distance of the top of a focus's icon above its row, where the child's vertical ends.
pub const ORTHOGONAL_ICON_TOP: f64 = 0.66;
pub const ORTHOGONAL_MINIMUM_SHARED_BAR: f64 = 0.5;
pub const ORTHOGONAL_MINIMUM_SHARED_STEM: f64 = 0.3;

const BUNDLE_CANDIDATE_PARENT_MAX: usize = 800;

#[derive(Clone, Debug, PartialEq)]
pub struct OrthogonalConnector {
    pub parent: String,
    pub child: String,
    /// Column of the short parent stem.
    pub parent_x: i64,
    /// Column of the long vertical that drops into the child.
    pub child_x: i64,
    pub parent_y: i64,
    pub child_y: i64,
    /// Top of the parent stem: the bottom of the parent's plaque.
    pub stem_from: f64,
    pub bar_y: f64,
    pub bar_from: i64,
    pub bar_to: i64,
    /// Bottom of the child's vertical: the top of the child's icon.
    pub drop_to: f64,
}

pub fn orthogonal_connector(parent: (&str, i64, i64), child: (&str, i64, i64)) -> OrthogonalConnector {
    OrthogonalConnector {
        parent: parent.0.to_string(),
        child: child.0.to_string(),
        parent_x: parent.1,
        child_x: child.1,
        parent_y: parent.2,
        child_y: child.2,
        stem_from: parent.2 as f64 + ORTHOGONAL_PLAQUE_HEIGHT / 2.0,
        bar_y: parent.2 as f64 + ORTHOGONAL_BAR_OFFSET,
        bar_from: parent.1.min(child.1),
        bar_to: parent.1.max(child.1),
        drop_to: child.2 as f64 - ORTHOGONAL_ICON_TOP,
    }
}

/// Bundles are sets of at least two parents and two children with every parent a prerequisite of
/// every child. The game draws such a set as one bar, so the connectors inside one bundle are never
/// counted against each other.
pub fn detect_bundles(graph: &QualityGraph) -> Vec<QualityBundle> {
    let empty: Vec<String> = Vec::new();
    let candidates: Vec<&String> =
        graph.nodes.iter().map(|n| &n.id).filter(|id| graph.children.get(*id).map_or(0, Vec::len) >= 2).take(BUNDLE_CANDIDATE_PARENT_MAX).collect();
    let child_sets: HashMap<&String, HashSet<&String>> =
        candidates.iter().map(|id| (*id, graph.children.get(*id).unwrap_or(&empty).iter().collect())).collect();
    let mut found: Vec<(String, QualityBundle)> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    for (index, first) in candidates.iter().enumerate() {
        let first_children = graph.children.get(*first).unwrap_or(&empty);
        for second in &candidates[index + 1..] {
            let second_set = &child_sets[*second];
            let common: Vec<&String> = first_children.iter().filter(|child| second_set.contains(child)).collect();
            if common.len() < 2 {
                continue;
            }
            let bundle_parents: Vec<&String> = candidates
                .iter()
                .copied()
                .filter(|candidate| {
                    let set = &child_sets[*candidate];
                    common.iter().all(|child| set.contains(*child))
                })
                .collect();
            let mut bundle_children: Vec<&String> = common;
            for parent in &bundle_parents {
                let set = &child_sets[*parent];
                bundle_children.retain(|child| set.contains(*child));
            }
            if bundle_parents.len() < 2 || bundle_children.len() < 2 {
                continue;
            }
            let key = format!(
                "{}|{}",
                bundle_parents.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\0"),
                bundle_children.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\0")
            );
            if known.insert(key.clone()) {
                let mut parents: Vec<String> = bundle_parents.iter().map(|s| (*s).clone()).collect();
                let mut children: Vec<String> = bundle_children.iter().map(|s| (*s).clone()).collect();
                parents.sort_by(|a, b| compare_code_units(a, b));
                children.sort_by(|a, b| compare_code_units(a, b));
                found.push((key, QualityBundle { parents, children }));
            }
        }
    }
    let mut bundles: Vec<QualityBundle> = found.into_iter().map(|(_, bundle)| bundle).collect();
    bundles.sort_by(|left, right| {
        compare_code_units(&left.parents.join("\0"), &right.parents.join("\0"))
            .then_with(|| compare_code_units(&left.children.join("\0"), &right.children.join("\0")))
    });
    bundles
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OrthogonalMeasurement {
    pub bundles: Vec<QualityBundle>,
    /// Number of prerequisite links that belong to at least one bundle.
    pub bundle_edge_count: usize,
    pub crossings: Vec<(usize, usize)>,
    pub stems_through_plaques: Vec<(usize, String)>,
    pub merged_bars: Vec<(usize, usize)>,
    pub connectors: Vec<OrthogonalConnector>,
    pub not_evaluated: Option<String>,
}

struct Ordered<K: std::hash::Hash + Eq + Copy, V> {
    order: Vec<K>,
    map: HashMap<K, Vec<V>>,
}

impl<K: std::hash::Hash + Eq + Copy, V> Ordered<K, V> {
    fn new() -> Self {
        Self { order: Vec::new(), map: HashMap::new() }
    }
    fn push(&mut self, key: K, value: V) {
        let entry = self.map.entry(key).or_default();
        if entry.is_empty() {
            self.order.push(key);
        }
        entry.push(value);
    }
    fn get(&self, key: &K) -> &[V] {
        self.map.get(key).map(Vec::as_slice).unwrap_or(&[])
    }
    fn groups(&self) -> impl Iterator<Item = &Vec<V>> {
        self.order.iter().map(|key| &self.map[key])
    }
}

struct Spend {
    work: u64,
    not_evaluated: Option<String>,
}

impl Spend {
    fn once(&mut self) -> bool {
        self.work += 1;
        if self.work <= FOCUS_PAIR_COMPARISON_MAX {
            return true;
        }
        if self.not_evaluated.is_none() {
            self.not_evaluated = Some("The tree is too large for an exact connector comparison; crossing and merged-bar counts are partial".into());
        }
        false
    }
}

/// Counts the defects of the orthogonal model; connectors inside one bundle are exempt.
pub fn measure_orthogonal_connectors(graph: &QualityGraph) -> OrthogonalMeasurement {
    let bundles = detect_bundles(graph);
    let connectors: Vec<OrthogonalConnector> = graph
        .edges
        .iter()
        .map(|edge| {
            let parent = graph.position[&edge.parent];
            let child = graph.position[&edge.child];
            orthogonal_connector((&edge.parent, parent.0, parent.1), (&edge.child, child.0, child.1))
        })
        .collect();
    let bundle_parent_sets: Vec<HashSet<&String>> = bundles.iter().map(|b| b.parents.iter().collect()).collect();
    let bundle_child_sets: Vec<HashSet<&String>> = bundles.iter().map(|b| b.children.iter().collect()).collect();
    let bundle_ids_of_edge: Vec<Vec<usize>> = connectors
        .iter()
        .map(|connector| {
            (0..bundles.len()).filter(|&i| bundle_parent_sets[i].contains(&connector.parent) && bundle_child_sets[i].contains(&connector.child)).collect()
        })
        .collect();
    let bundle_members: Vec<HashSet<&String>> = bundles.iter().map(|b| b.parents.iter().chain(b.children.iter()).collect()).collect();
    let exempt = |first: usize, second: usize| -> bool {
        let a = &connectors[first];
        let b = &connectors[second];
        if a.parent == b.parent || a.child == b.child {
            return true;
        }
        bundle_ids_of_edge[first].iter().any(|id| bundle_ids_of_edge[second].contains(id))
    };
    let mut spend = Spend { work: 0, not_evaluated: None };

    // Every bar runs just under its parent's row, so bars are grouped by the parent's row.
    let mut bars_by_row: Ordered<i64, usize> = Ordered::new();
    for (index, connector) in connectors.iter().enumerate() {
        bars_by_row.push(connector.parent_y, index);
    }
    let mut nodes_by_row: Ordered<i64, (&String, i64)> = Ordered::new();
    for node in &graph.nodes {
        nodes_by_row.push(node.y, (&node.id, node.x));
    }

    let mut crossings = Vec::new();
    let mut stems: Vec<(usize, String)> = Vec::new();
    for (index, connector) in connectors.iter().enumerate() {
        // The child's vertical passes every row strictly between the two and the bars just under them.
        let mut row = connector.parent_y + 1;
        while row <= connector.child_y - 1 {
            for &other_index in bars_by_row.get(&row) {
                if !spend.once() {
                    break;
                }
                if other_index == index {
                    continue;
                }
                let other = &connectors[other_index];
                if other.bar_from < connector.child_x && connector.child_x < other.bar_to && !exempt(index, other_index) {
                    crossings.push((index, other_index));
                }
            }
            for &(id, x) in nodes_by_row.get(&row) {
                if !spend.once() {
                    break;
                }
                if *id == connector.parent || *id == connector.child {
                    continue;
                }
                if ((x - connector.child_x).abs() as f64) >= ORTHOGONAL_STEM_CLEARANCE {
                    continue;
                }
                let in_own_bundle = bundle_ids_of_edge[index].iter().any(|&b| bundle_members[b].contains(id));
                if !in_own_bundle {
                    stems.push((index, id.clone()));
                }
            }
            row += 1;
        }
    }

    let mut merged_order: Vec<(usize, usize)> = Vec::new();
    let mut merged_index: HashMap<(usize, usize), usize> = HashMap::new();
    let mut set_merged = |key: (usize, usize), pair: (usize, usize)| match merged_index.get(&key) {
        Some(&position) => merged_order[position] = pair,
        None => {
            merged_index.insert(key, merged_order.len());
            merged_order.push(pair);
        }
    };
    let pair_key = |first: usize, second: usize| if first < second { (first, second) } else { (second, first) };
    for indexes in bars_by_row.groups() {
        for (position, &first) in indexes.iter().enumerate() {
            for &second in &indexes[position + 1..] {
                if !spend.once() {
                    break;
                }
                let a = &connectors[first];
                let b = &connectors[second];
                if exempt(first, second) {
                    continue;
                }
                let overlap = a.bar_to.min(b.bar_to) - a.bar_from.max(b.bar_from);
                if overlap as f64 >= ORTHOGONAL_MINIMUM_SHARED_BAR {
                    set_merged(pair_key(first, second), (first, second));
                }
            }
        }
    }
    struct Vertical {
        index: usize,
        from: f64,
        to: f64,
    }
    let mut verticals: Ordered<i64, Vertical> = Ordered::new();
    let mut add_vertical = |x: i64, index: usize, from: f64, to: f64| {
        if to <= from {
            return;
        }
        verticals.push(x, Vertical { index, from, to });
    };
    for (index, connector) in connectors.iter().enumerate() {
        add_vertical(connector.parent_x, index, connector.stem_from, connector.bar_y);
        add_vertical(connector.child_x, index, connector.bar_y, connector.drop_to);
    }
    for group in verticals.groups() {
        for (position, first) in group.iter().enumerate() {
            for second in &group[position + 1..] {
                if !spend.once() {
                    break;
                }
                if first.index == second.index || exempt(first.index, second.index) {
                    continue;
                }
                let overlap = first.to.min(second.to) - first.from.max(second.from);
                if overlap > ORTHOGONAL_MINIMUM_SHARED_STEM {
                    set_merged(pair_key(first.index, second.index), (first.index.min(second.index), first.index.max(second.index)));
                }
            }
        }
    }
    let bundle_edge_count = bundle_ids_of_edge.iter().filter(|ids| !ids.is_empty()).count();
    OrthogonalMeasurement {
        bundles,
        bundle_edge_count,
        crossings,
        stems_through_plaques: stems,
        merged_bars: merged_order,
        connectors,
        not_evaluated: spend.not_evaluated,
    }
}
