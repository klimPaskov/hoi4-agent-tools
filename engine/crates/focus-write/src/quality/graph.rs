//! Builds the graph the quality metrics read. Ported from `quality/graph.ts`.

use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;

use super::types::{QualityEdge, QualityGraph, QualityNode};
use crate::model::{FocusBranchGroup, FocusNodePlan, FocusPosition, FocusVisibility};

fn sorted_unique<'a>(values: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut unique: Vec<String> = values.into_iter().cloned().collect::<BTreeSet<_>>().into_iter().collect();
    unique.sort_by(|a, b| compare_code_units(a, b));
    unique
}

/// A focus whose game position depends on an `offset` block the offline tools do not evaluate.
fn has_offset_block(focus: &FocusNodePlan) -> bool {
    focus.raw_passthrough.iter().any(|entry| entry.key.as_deref() == Some("offset"))
}

fn declared_branches(focuses: &[FocusNodePlan], groups: &[FocusBranchGroup]) -> Option<HashMap<String, String>> {
    let mut declared: HashMap<String, String> = HashMap::new();
    for group in groups {
        for id in &group.focus_ids {
            declared.insert(id.clone(), group.id.clone());
        }
    }
    for focus in focuses {
        if let Some(branch) = &focus.branch_id {
            declared.entry(focus.id.clone()).or_insert_with(|| branch.clone());
        }
    }
    if declared.is_empty() { None } else { Some(declared) }
}

/// Derives branches when none are declared: the trunk of every root runs down its single-successor
/// chain to the first fork, the fork's children are branch roots, and every focus reached from
/// exactly one branch root belongs to it.
fn derived_branches(nodes: &[QualityNode], parents: &HashMap<String, Vec<String>>, children: &HashMap<String, Vec<String>>) -> HashMap<String, String> {
    let position: HashMap<&str, &QualityNode> = nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let mut roots: Vec<&QualityNode> = nodes.iter().filter(|node| parents.get(&node.id).map_or(0, Vec::len) == 0).collect();
    roots.sort_by(|left, right| left.x.cmp(&right.x).then_with(|| compare_code_units(&left.id, &right.id)));
    let mut branch_roots: Vec<String> = Vec::new();
    let mut trunk: HashSet<String> = HashSet::new();
    let empty: Vec<String> = Vec::new();
    for root in roots {
        let mut current = root.id.clone();
        let mut walked: HashSet<String> = HashSet::new();
        while !walked.contains(&current) {
            walked.insert(current.clone());
            let next = children.get(&current).unwrap_or(&empty);
            if next.len() != 1 {
                break;
            }
            let only = next[0].clone();
            if parents.get(&only).map_or(0, Vec::len) != 1 {
                break;
            }
            trunk.insert(current.clone());
            current = only;
        }
        let fork = children.get(&current).unwrap_or(&empty);
        if fork.len() >= 2 {
            trunk.insert(current.clone());
            let mut sorted = fork.clone();
            sorted.sort_by(|left, right| {
                let lx = position.get(left.as_str()).map_or(0, |n| n.x);
                let rx = position.get(right.as_str()).map_or(0, |n| n.x);
                lx.cmp(&rx).then_with(|| compare_code_units(left, right))
            });
            branch_roots.extend(sorted);
        } else {
            branch_roots.push(current);
        }
    }
    let mut reach: HashMap<String, HashSet<String>> = HashMap::new();
    for root_id in &branch_roots {
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack = vec![root_id.clone()];
        while let Some(id) = stack.pop() {
            if seen.contains(&id) {
                continue;
            }
            seen.insert(id.clone());
            for child in children.get(&id).unwrap_or(&empty) {
                stack.push(child.clone());
            }
        }
        for id in seen {
            reach.entry(id).or_default().insert(root_id.clone());
        }
    }
    let mut assignment = HashMap::new();
    for node in nodes {
        let owner = match reach.get(&node.id) {
            Some(owners) if owners.len() == 1 && !trunk.contains(&node.id) => owners.iter().next().cloned().unwrap_or_default(),
            _ => String::new(),
        };
        assignment.insert(node.id.clone(), owner);
    }
    assignment
}

/// Builds the graph from a plan's focuses and branch groups and the resolved focus positions.
pub fn build_quality_graph(focuses: &[FocusNodePlan], branch_groups: &[FocusBranchGroup], positions: &[QualityNode]) -> QualityGraph {
    let mut nodes: Vec<QualityNode> = positions.to_vec();
    nodes.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    let position: HashMap<String, (i64, i64)> = nodes.iter().map(|node| (node.id.clone(), (node.x, node.y))).collect();
    let mut edges: Vec<QualityEdge> = Vec::new();
    let mut exclusion_keys: HashSet<String> = HashSet::new();
    let mut exclusions: Vec<(String, String)> = Vec::new();
    let mut offset_dependent: HashSet<String> = HashSet::new();
    let mut ordered: Vec<&FocusNodePlan> = focuses.iter().collect();
    ordered.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    for focus in ordered {
        if !position.contains_key(&focus.id) {
            continue;
        }
        if has_offset_block(focus) {
            offset_dependent.insert(focus.id.clone());
        }
        for (group_index, group) in focus.prerequisites.groups.iter().enumerate() {
            let mut parents: Vec<&String> = group.focus_ids.iter().collect();
            parents.sort_by(|a, b| compare_code_units(a, b));
            for parent in parents {
                if !position.contains_key(parent) {
                    continue;
                }
                edges.push(QualityEdge { parent: parent.clone(), child: focus.id.clone(), group: group_index, or: group.focus_ids.len() > 1 });
            }
        }
        for other in &focus.mutually_exclusive {
            if !position.contains_key(other) {
                continue;
            }
            let pair = if compare_code_units(&focus.id, other) == std::cmp::Ordering::Less {
                (focus.id.clone(), other.clone())
            } else {
                (other.clone(), focus.id.clone())
            };
            let key = format!("{}\0{}", pair.0, pair.1);
            if !exclusion_keys.insert(key) {
                continue;
            }
            exclusions.push(pair);
        }
    }
    exclusions.sort_by(|left, right| compare_code_units(&format!("{}\0{}", left.0, left.1), &format!("{}\0{}", right.0, right.1)));
    // A focus placed relative to a shifted or unresolved focus moves with it.
    let mut anchors: HashMap<&str, &str> = HashMap::new();
    for focus in focuses {
        if let FocusPosition::Relative { relative_to, .. } = &focus.position {
            anchors.insert(focus.id.as_str(), relative_to.as_str());
        }
    }
    fn uncertain<'a>(
        id: &'a str,
        offset_dependent: &HashSet<String>,
        anchors: &HashMap<&'a str, &'a str>,
        position: &HashMap<String, (i64, i64)>,
        seen: &mut HashSet<String>,
    ) -> bool {
        if offset_dependent.contains(id) {
            return true;
        }
        let Some(anchor) = anchors.get(id).copied() else { return false };
        if seen.contains(id) {
            return false;
        }
        // An anchor outside this tree (a shared focus) leaves the real position unknown.
        if !position.contains_key(anchor) {
            return true;
        }
        seen.insert(id.to_string());
        uncertain(anchor, offset_dependent, anchors, position, seen)
    }
    for node in &nodes {
        let mut seen = HashSet::new();
        if uncertain(&node.id, &offset_dependent, &anchors, &position, &mut seen) {
            offset_dependent.insert(node.id.clone());
        }
    }
    let mut conditional: HashSet<String> = HashSet::new();
    for focus in focuses {
        if position.contains_key(&focus.id) && (focus.allow_branch.is_some() || focus.visibility != FocusVisibility::Normal) {
            conditional.insert(focus.id.clone());
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for edge in &edges {
            if conditional.contains(&edge.parent) && !conditional.contains(&edge.child) {
                conditional.insert(edge.child.clone());
                changed = true;
            }
        }
    }
    let mut parent_sets: HashMap<String, BTreeSet<String>> = nodes.iter().map(|n| (n.id.clone(), BTreeSet::new())).collect();
    let mut child_sets: HashMap<String, BTreeSet<String>> = nodes.iter().map(|n| (n.id.clone(), BTreeSet::new())).collect();
    for edge in &edges {
        parent_sets.get_mut(&edge.child).expect("a placed child").insert(edge.parent.clone());
        child_sets.get_mut(&edge.parent).expect("a placed parent").insert(edge.child.clone());
    }
    let parents: HashMap<String, Vec<String>> = parent_sets.iter().map(|(id, set)| (id.clone(), sorted_unique(set))).collect();
    let children: HashMap<String, Vec<String>> = child_sets.iter().map(|(id, set)| (id.clone(), sorted_unique(set))).collect();
    let declared = declared_branches(focuses, branch_groups);
    let branches_declared = declared.is_some();
    let branch_of = declared.unwrap_or_else(|| derived_branches(&nodes, &parents, &children));
    let branch_of = nodes.iter().map(|node| (node.id.clone(), branch_of.get(&node.id).cloned().unwrap_or_default())).collect();
    QualityGraph { nodes, position, edges, parents, children, exclusions, offset_dependent, conditional, branch_of, branches_declared }
}
