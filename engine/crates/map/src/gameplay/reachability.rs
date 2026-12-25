//! Overland reach of each realm through impassable land (ZR-28), ported from
//! `src/hoi4_agent_tools/map/gameplay/reachability.ts`.
//!
//! Compares two graphs of land provinces joined by shared borders and `sea` crossings: one with
//! every province and border, one without the impassable provinces and the blocked borders.
//! Whatever the first joins and the second separates was cut by impassable land; islands, which
//! neither graph joins, are never reported.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::facts::LAND;

/// `ReachInput`. Province indices are 0-based.
pub struct ReachInput<'a> {
    /// Province kind per index: 1 land.
    pub kind: &'a [u8],
    pub neighbors: &'a [Vec<usize>],
    /// Land provinces in impassable states.
    pub impassable: &'a HashSet<usize>,
    /// Province index pairs an impassable adjacency row blocks.
    pub blocked: &'a [(usize, usize)],
    /// Province index pairs a `sea` crossing joins.
    pub crossings: &'a [(usize, usize)],
    /// Owning realm per land province, in the order of the TypeScript map.
    pub owner: &'a [(usize, usize)],
    /// Capital province index per realm.
    pub capitals: &'a [usize],
    pub tags: &'a [String],
}

/// `ReachNote`; the severity is always `warning`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReachNote {
    pub code: &'static str,
    pub message: String,
    pub details: Value,
}

fn components(count: usize, include: &dyn Fn(usize) -> bool, edges: &dyn Fn(usize) -> Vec<usize>) -> Vec<i64> {
    let mut label = vec![-1_i64; count];
    let mut next = 0;
    for start in 0..count {
        if label[start] != -1 || !include(start) {
            continue;
        }
        let mut queue = vec![start];
        label[start] = next;
        let mut head = 0;
        while head < queue.len() {
            let id = queue[head];
            head += 1;
            for other in edges(id) {
                if label[other] == -1 && include(other) {
                    label[other] = next;
                    queue.push(other);
                }
            }
        }
        next += 1;
    }
    label
}

/// `realmReachNotes`.
pub fn realm_reach_notes(input: &ReachInput<'_>) -> Vec<ReachNote> {
    let count = input.kind.len();
    let key = |a: usize, b: usize| (a.min(b), a.max(b));
    let blocked: HashSet<(usize, usize)> = input.blocked.iter().map(|&(a, b)| key(a, b)).collect();
    let mut linked: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(a, b) in input.crossings {
        linked.entry(a).or_default().push(b);
        linked.entry(b).or_default().push(a);
    }
    let land = |id: usize| input.kind[id] == LAND;
    let around = |id: usize| -> Vec<usize> { input.neighbors[id].iter().chain(linked.get(&id).into_iter().flatten()).copied().collect() };
    let everything = components(count, &land, &around);
    let passable = components(count, &|id| land(id) && !input.impassable.contains(&id), &|id| {
        around(id).into_iter().filter(|&other| !blocked.contains(&key(id, other))).collect()
    });
    let mut notes = Vec::new();
    for (realm, &capital) in input.capitals.iter().enumerate() {
        let tag = input.tags.get(realm).cloned().unwrap_or_else(|| realm.to_string());
        let home = passable[capital];
        let cut: Vec<usize> = input
            .owner
            .iter()
            .filter(|&&(id, owner)| owner == realm && !input.impassable.contains(&id) && passable[id] != home && everything[id] == everything[capital])
            .map(|&(id, _)| id)
            .collect();
        if !cut.is_empty() {
            notes.push(ReachNote {
                code: "MAP_REALM_CUT_OFF",
                message: format!(
                    "{} land province(s) of {tag} are cut off from its capital by impassable land or borders; open a pass or give them to a realm on their side",
                    cut.len()
                ),
                details: json!({ "tag": tag, "provinces": cut.len(), "sample": cut.iter().take(10).map(|id| id + 1).collect::<Vec<_>>() }),
            });
        }
        // Boxed in: the land around the capital reaches another realm only through impassable land.
        let mut foreign_before = false;
        let mut foreign_after = false;
        for &(id, owner) in input.owner {
            if owner == realm {
                continue;
            }
            foreign_before |= everything[id] == everything[capital];
            foreign_after |= passable[id] == home;
        }
        if foreign_before && !foreign_after {
            notes.push(ReachNote {
                code: "MAP_REALM_ENCLOSED",
                message: format!("{tag} reaches no other realm over land: impassable land or borders close every way out of the land around its capital"),
                details: json!({ "tag": tag, "capitalProvince": capital + 1 }),
            });
        }
    }
    notes
}
