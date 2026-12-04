//! Supply nodes and railways, ported from `src/hoi4_agent_tools/map/derived.ts` (`planSupplyRebuild`).
//!
//! Also `railNeighbors`, `stateHubProvince`, `CostHeap`, `shortestRailPath`, `RailCostModel`,
//! `SupplyRequest` and `SUPPLY_GAP_PROVINCES`. The helpers shared with the position planners live
//! in [`crate::positions`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use serde::Deserialize;

use crate::model::{MapError, MapIndex, as_id};
use crate::parse::records::{StateRecord, derived_state_capital};
use crate::parse::text::js_number;
use crate::positions::{DerivedFile, by_difference, document_file, js_max, map_root, owner_of_state, pixel_count, require_raster, rewrite_lines};

/// `RailCostModel`: a terrain-aware cost for the railway planner (ADR 0063): the cost of laying a
/// line from one province to a neighbour, and the provinces trunk lines must reach. Without one,
/// every step costs the same.
pub trait RailCostModel {
    fn cost(&self, from: i64, to: i64) -> f64;
    /// The trunk provinces, in the TS set's iteration order.
    fn trunk(&self) -> &[i64];
}

/// `SupplyRequest.mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupplyMode {
    Connect,
    Replace,
}

/// `SupplyRequest`.
#[derive(Clone, Copy, Default)]
pub struct SupplyRequest<'a> {
    pub state_ids: Option<&'a [i64]>,
    pub mode: Option<SupplyMode>,
    pub railway_level: Option<f64>,
    pub capital_railway_level: Option<f64>,
    pub rail_cost: Option<&'a dyn RailCostModel>,
    /// Level of the lines that reach a trunk province; default 2.
    pub trunk_railway_level: Option<f64>,
}

/// `railNeighbors`: land provinces that belong to a state, the only ones a railway may cross,
/// ascending. Computed once per province.
pub(crate) struct RailNeighbors<'a> {
    index: &'a MapIndex,
    blocked: HashSet<(i64, i64)>,
    cache: RefCell<HashMap<i64, Vec<i64>>>,
}

impl<'a> RailNeighbors<'a> {
    pub(crate) fn new(index: &'a MapIndex) -> Result<Self, MapError> {
        require_raster(index)?;
        // TS keys pairs by their printed numbers; a non-integral id never matches a province.
        let mut blocked = HashSet::new();
        for adjacency in index.adjacencies.iter().filter(|a| a.kind == "impassable") {
            if let (Some(from), Some(to)) = (as_id(adjacency.from), as_id(adjacency.to)) {
                blocked.insert((from, to));
                blocked.insert((to, from));
            }
        }
        Ok(RailNeighbors { index, blocked, cache: RefCell::new(HashMap::new()) })
    }

    fn usable(&self, id: i64) -> bool {
        self.index.definition(id).is_some_and(|d| d.kind == "land") && !self.index.states_of(id).is_empty()
    }

    pub(crate) fn of(&self, id: i64) -> Vec<i64> {
        if let Some(found) = self.cache.borrow().get(&id) {
            return found.clone();
        }
        let raster = self.index.raster.as_ref();
        let mut found: Vec<i64> = raster
            .map(|r| r.ordered_neighbours(id).iter().copied().filter(|&other| self.usable(other) && !self.blocked.contains(&(id, other))).collect())
            .unwrap_or_default();
        found.sort_unstable();
        self.cache.borrow_mut().insert(id, found.clone());
        found
    }
}

/// `stateHubProvince`: the province a state's supply node belongs in: its capital, else its
/// largest land province.
pub(crate) fn state_hub_province(index: &MapIndex, state: &StateRecord) -> Option<i64> {
    let mut land: Vec<i64> = state.provinces.iter().copied().filter(|&id| index.definition(id).is_some_and(|d| d.kind == "land")).collect();
    let capital = state.capital.or_else(|| derived_state_capital(&state.victory_points));
    if let Some(capital) = capital
        && land.contains(&capital)
    {
        return Some(capital);
    }
    let raster = index.raster.as_ref();
    let count = |id: i64| raster.map_or(0.0, |r| pixel_count(r, id));
    land.sort_by(|&left, &right| by_difference(count(right) - count(left)).then(left.cmp(&right)));
    land.first().copied()
}

/// A state with a supply node within this many land provinces has no supply gap.
pub const SUPPLY_GAP_PROVINCES: usize = 3;

/// `CostHeap`: a binary min-heap of `(cost, province)` pairs.
#[derive(Default)]
pub(crate) struct CostHeap {
    items: Vec<(f64, i64)>,
}

impl CostHeap {
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    fn before(left: (f64, i64), right: (f64, i64)) -> bool {
        left.0 < right.0 || (left.0 == right.0 && left.1 < right.1)
    }

    pub(crate) fn push(&mut self, item: (f64, i64)) {
        let items = &mut self.items;
        items.push(item);
        let mut index = items.len() - 1;
        while index > 0 {
            let parent = (index - 1) >> 1;
            if Self::before(items[parent], items[index]) {
                break;
            }
            items.swap(parent, index);
            index = parent;
        }
    }

    pub(crate) fn pop(&mut self) -> Option<(f64, i64)> {
        let items = &mut self.items;
        let top = *items.first()?;
        let last = items.pop()?;
        if !items.is_empty() {
            items[0] = last;
            let mut index = 0;
            loop {
                let left = index * 2 + 1;
                let right = left + 1;
                let mut smallest = index;
                if left < items.len() && Self::before(items[left], items[smallest]) {
                    smallest = left;
                }
                if right < items.len() && Self::before(items[right], items[smallest]) {
                    smallest = right;
                }
                if smallest == index {
                    break;
                }
                items.swap(smallest, index);
                index = smallest;
            }
        }
        Some(top)
    }
}

/// `shortestRailPath`: cheapest path through land provinces, preferring the owner's own
/// territory. The path runs from the target back to a source.
pub(crate) fn shortest_rail_path(
    neighbors: &dyn Fn(i64) -> Vec<i64>,
    sources: &[i64],
    is_target: &dyn Fn(i64) -> bool,
    cost: &dyn Fn(i64, i64) -> f64,
) -> Option<Vec<i64>> {
    let source_set: HashSet<i64> = sources.iter().copied().collect();
    let mut distance: HashMap<i64, f64> = HashMap::new();
    let mut previous: HashMap<i64, i64> = HashMap::new();
    let mut frontier = CostHeap::default();
    for &source in sources {
        distance.insert(source, 0.0);
        frontier.push((0.0, source));
    }
    while frontier.len() > 0 {
        let (current, province) = frontier.pop()?;
        if current > distance.get(&province).copied().unwrap_or(f64::INFINITY) {
            continue;
        }
        if !source_set.contains(&province) && is_target(province) {
            let mut path = vec![province];
            let mut cursor = province;
            while let Some(&before) = previous.get(&cursor) {
                cursor = before;
                path.push(cursor);
            }
            return Some(path);
        }
        for next in neighbors(province) {
            let candidate = current + cost(province, next);
            if candidate < distance.get(&next).copied().unwrap_or(f64::INFINITY) {
                distance.insert(next, candidate);
                previous.insert(next, province);
                frontier.push((candidate, next));
            }
        }
    }
    None
}

/// An insertion-ordered set of province ids (a JS `Set<number>`).
#[derive(Default, Clone)]
struct OrderedSet {
    order: Vec<i64>,
    members: HashSet<i64>,
}

impl OrderedSet {
    fn add(&mut self, id: i64) {
        if self.members.insert(id) {
            self.order.push(id);
        }
    }

    fn has(&self, id: i64) -> bool {
        self.members.contains(&id)
    }

    fn delete(&mut self, id: i64) {
        if self.members.remove(&id) {
            self.order.retain(|&other| other != id);
        }
    }

    fn len(&self) -> usize {
        self.order.len()
    }
}

/// `planSupplyRebuild`: supply nodes and railways. Every owned state gets a node in its capital
/// province, and each country's nodes are joined to its main hub (the state with the most victory
/// points) by the shortest railway through its own land where possible. Returns the supply-node
/// file, then the railway file.
pub fn plan_supply_rebuild(index: &MapIndex, request: &SupplyRequest) -> Result<Vec<DerivedFile>, MapError> {
    require_raster(index)?;
    let replace = request.mode == Some(SupplyMode::Replace);
    let railway_level = request.railway_level.unwrap_or(1.0);
    let capital_level = request.capital_railway_level.unwrap_or(3.0);
    let rail = RailNeighbors::new(index)?;
    let neighbors = |id: i64| rail.of(id);
    let owned: Vec<usize> = (0..index.states.len()).filter(|&s| owner_of_state(index, index.states[s].id).is_some()).collect();
    let scope: Vec<usize> = match request.state_ids {
        None => owned.clone(),
        Some(ids) => owned.iter().copied().filter(|&s| ids.contains(&index.states[s].id)).collect(),
    };
    let mut nodes = OrderedSet::default();
    if !replace {
        for node in &index.supply_nodes {
            nodes.add(node.province_id);
        }
    }
    let mut railways: Vec<Vec<i64>> = if replace { Vec::new() } else { index.railways.iter().map(|r| r.provinces.clone()).collect() };
    let mut new_nodes: Vec<i64> = Vec::new();
    let mut new_railways: Vec<(f64, Vec<i64>)> = Vec::new();
    let mut by_owner: Vec<(&str, Vec<usize>)> = Vec::new();
    for &state in &owned {
        let owner = owner_of_state(index, index.states[state].id).unwrap_or_default();
        match by_owner.iter_mut().find(|(name, _)| *name == owner) {
            Some((_, list)) => list.push(state),
            None => by_owner.push((owner, vec![state])),
        }
    }
    let owner_of = |province: i64| -> Option<&str> { index.states_of(province).first().and_then(|&state| owner_of_state(index, index.states[state].id)) };
    // Without named states, connect only states with a supply gap: no node in the state or on
    // its border. Named states always get their own node.
    // Supply reaches a few provinces past a node; a state within that reach has no gap.
    let mut reach: HashMap<i64, usize> = HashMap::new();
    let mut queue: Vec<i64> = nodes.order.clone();
    for &id in &queue {
        reach.insert(id, 0);
    }
    // Iterating the queue while appending to it visits the appended provinces too.
    let mut at = 0;
    while at < queue.len() {
        let current = queue[at];
        at += 1;
        let distance = reach[&current];
        if distance >= SUPPLY_GAP_PROVINCES {
            continue;
        }
        for next in neighbors(current) {
            if let std::collections::hash_map::Entry::Vacant(slot) = reach.entry(next) {
                slot.insert(distance + 1);
                queue.push(next);
            }
        }
    }
    for &state_index in &scope {
        let state = &index.states[state_index];
        if state.provinces.iter().any(|&id| nodes.has(id)) {
            continue;
        }
        let near_node = state.provinces.iter().any(|id| reach.contains_key(id));
        if !replace && request.state_ids.is_none() && near_node {
            continue;
        }
        let Some(hub) = state_hub_province(index, state) else { continue };
        nodes.add(hub);
        new_nodes.push(hub);
    }
    by_owner.sort_by(|(left, _), (right, _)| compare_code_units(left, right));
    for (owner, states) in &by_owner {
        let owner_scope: Vec<usize> = states.iter().copied().filter(|state| scope.contains(state)).collect();
        if owner_scope.is_empty() {
            continue;
        }
        let points = |s: usize| -> f64 { index.states[s].victory_points.iter().fold(0.0, |sum, point| sum + point.value) };
        let mut ranked = states.clone();
        ranked.sort_by(|&left, &right| {
            by_difference(points(right) - points(left))
                .then(index.states[right].provinces.len().cmp(&index.states[left].provinces.len()))
                .then(index.states[left].id.cmp(&index.states[right].id))
        });
        let hub_state = &index.states[ranked[0]];
        let Some(hub) = hub_state.provinces.iter().copied().find(|&id| nodes.has(id)).or_else(|| state_hub_province(index, hub_state)) else { continue };
        // The hub's railway component.
        let mut adjacency: HashMap<i64, OrderedSet> = HashMap::new();
        for path in &railways {
            for step in 1..path.len() {
                let (left, right) = (path[step - 1], path[step]);
                adjacency.entry(left).or_default().add(right);
                adjacency.entry(right).or_default().add(left);
            }
        }
        let mut connected = OrderedSet::default();
        connected.add(hub);
        let mut component = std::collections::VecDeque::from([hub]);
        while let Some(province) = component.pop_front() {
            if let Some(next) = adjacency.get(&province) {
                for &next in &next.order {
                    if !connected.has(next) {
                        connected.add(next);
                        component.push_back(next);
                    }
                }
            }
        }
        let mut pending = OrderedSet::default();
        for &state in &owner_scope {
            if let Some(id) = index.states[state].provinces.iter().copied().find(|&id| nodes.has(id))
                && !connected.has(id)
            {
                pending.add(id);
            }
        }
        // Trunk lines reach the major cities of the country even where no supply node stands.
        let mut trunk: HashSet<i64> = HashSet::new();
        for &id in request.rail_cost.map_or(&[][..], |model| model.trunk()) {
            if owner_of(id) == Some(*owner) && !connected.has(id) && !neighbors(id).is_empty() {
                trunk.insert(id);
                pending.add(id);
            }
        }
        let owner_factor = |id: i64| -> f64 { if owner_of(id) == Some(*owner) { 1.0 } else { 4.0 } };
        let step_cost = |from: i64, to: i64| -> f64 { request.rail_cost.map_or(1.0, |model| model.cost(from, to)) * owner_factor(to) };
        while pending.len() > 0 {
            let sources = connected.order.clone();
            let targets = pending.clone();
            let Some(path) = shortest_rail_path(&neighbors, &sources, &|id| targets.has(id), &step_cost) else { break };
            // A path that leaves the connected set once: from its target back to the network.
            let level = if path.contains(&hub) {
                capital_level
            } else if trunk.contains(&path[0]) {
                js_max(railway_level, request.trunk_railway_level.unwrap_or(2.0))
            } else {
                railway_level
            };
            let mut forward = path.clone();
            forward.reverse();
            new_railways.push((level, forward));
            for &id in &path {
                connected.add(id);
                pending.delete(id);
            }
            railways.push(path);
        }
    }
    let node_document = index.supply_nodes.first().map(|record| record.document);
    let rail_document = index.railways.first().map(|record| record.document);
    let node_drop: HashSet<usize> = if replace { index.supply_nodes.iter().map(|r| r.line).collect() } else { HashSet::new() };
    let rail_drop: HashSet<usize> = if replace { index.railways.iter().map(|r| r.line).collect() } else { HashSet::new() };
    let path_of = |file: Option<usize>, document: Option<usize>, name: &str| -> String {
        file.map(|f| index.file(f).relative_path.clone())
            .or_else(|| document.and_then(|d| document_file(index, d)).map(|f| f.relative_path.clone()))
            .unwrap_or_else(|| format!("{}/{name}", map_root(index)))
    };
    let node_rows: Vec<String> = new_nodes.iter().map(|id| format!("1 {id}")).collect();
    let rail_rows: Vec<String> = new_railways
        .iter()
        .map(|(level, provinces)| {
            let list: Vec<String> = provinces.iter().map(i64::to_string).collect();
            format!("{} {} {}", js_number(*level), provinces.len(), list.join(" "))
        })
        .collect();
    let node_content = rewrite_lines(node_document.and_then(|d| index.documents.get(d)), &node_drop, &node_rows);
    let rail_content = rewrite_lines(rail_document.and_then(|d| index.documents.get(d)), &rail_drop, &rail_rows);
    Ok(vec![
        DerivedFile::new(index, path_of(index.supply_node_file, node_document, "supply_nodes.txt"), node_content),
        DerivedFile::new(index, path_of(index.railway_file, rail_document, "railways.txt"), rail_content),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::positions::tests::fixture;

    #[test]
    fn heap_pops_by_cost_then_province() {
        let mut heap = CostHeap::default();
        for item in [(3.0, 1), (1.0, 9), (1.0, 2), (0.5, 7), (2.0, 4)] {
            heap.push(item);
        }
        let order: Vec<(f64, i64)> = std::iter::from_fn(|| heap.pop()).collect();
        assert_eq!(order, [(0.5, 7), (1.0, 2), (1.0, 9), (2.0, 4), (3.0, 1)]);
    }

    #[test]
    fn shortest_path_runs_from_target_to_source() {
        // A line 1-2-3-4 with an expensive shortcut 1-4.
        let neighbors = |id: i64| -> Vec<i64> {
            match id {
                1 => vec![2, 4],
                2 => vec![1, 3],
                3 => vec![2, 4],
                _ => vec![1, 3],
            }
        };
        let cost = |from: i64, to: i64| if (from, to) == (1, 4) || (from, to) == (4, 1) { 10.0 } else { 1.0 };
        assert_eq!(shortest_rail_path(&neighbors, &[1], &|id| id == 4, &cost), Some(vec![4, 3, 2, 1]));
        assert_eq!(shortest_rail_path(&neighbors, &[1], &|id| id == 9, &cost), None);
    }

    #[test]
    fn plans_a_node_for_the_owned_state() {
        let index = fixture(vec![]);
        let files = plan_supply_rebuild(&index, &SupplyRequest::default()).unwrap();
        assert_eq!(files[0].relative_path, "map/supply_nodes.txt");
        // The state's capital is its victory-point province 2.
        assert_eq!(String::from_utf8(files[0].content.clone()).unwrap(), "1 2\n");
        // Its only node is the hub, so no railway.
        assert_eq!(files[1].relative_path, "map/railways.txt");
        assert_eq!(files[1].content, b"\n");
    }

    struct Trunk(Vec<i64>);
    impl RailCostModel for Trunk {
        fn cost(&self, _: i64, _: i64) -> f64 {
            2.0
        }
        fn trunk(&self) -> &[i64] {
            &self.0
        }
    }

    #[test]
    fn trunk_provinces_get_a_line() {
        let index = fixture(vec![]);
        let model = Trunk(vec![1]);
        let request = SupplyRequest { rail_cost: Some(&model), mode: Some(SupplyMode::Replace), ..Default::default() };
        let files = plan_supply_rebuild(&index, &request).unwrap();
        // Province 1 is joined to the hub at 2 by a line that reaches the hub: capital level.
        assert_eq!(String::from_utf8(files[1].content.clone()).unwrap(), "3 2 2 1\n");
    }
}
