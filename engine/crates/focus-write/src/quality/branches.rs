//! Groups focuses by their declared or derived branch. Ported from `quality/branches.ts`.

use hoi4_core::canonical::compare_code_units;

use super::types::QualityGraph;

#[derive(Clone, Debug, PartialEq)]
pub struct BranchSummary {
    /// Declared branch id, or the first focus of a derived branch. Empty: trunk and shared focuses.
    pub id: String,
    pub declared: bool,
    pub focus_count: usize,
    pub focus_ids: Vec<String>,
    pub minimum_x: i64,
    pub maximum_x: i64,
    pub minimum_y: i64,
    pub maximum_y: i64,
    pub centroid_x: f64,
    pub centroid_y: f64,
}

/// Trunk and shared focuses form no branch.
pub fn summarize_branches(graph: &QualityGraph) -> Vec<BranchSummary> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for node in &graph.nodes {
        let branch = graph.branch_of.get(&node.id).cloned().unwrap_or_default();
        if branch.is_empty() {
            continue;
        }
        let members = groups.entry(branch.clone()).or_default();
        if members.is_empty() {
            order.push(branch);
        }
        members.push(node.id.clone());
    }
    let mut summaries: Vec<BranchSummary> = order
        .into_iter()
        .map(|branch_id| {
            let focus_ids = groups.remove(&branch_id).unwrap_or_default();
            let points: Vec<(i64, i64)> = focus_ids.iter().map(|id| graph.position[id]).collect();
            let xs: Vec<i64> = points.iter().map(|p| p.0).collect();
            let ys: Vec<i64> = points.iter().map(|p| p.1).collect();
            let count = focus_ids.len();
            BranchSummary {
                id: branch_id,
                declared: graph.branches_declared,
                focus_count: count,
                minimum_x: xs.iter().copied().min().unwrap_or(0),
                maximum_x: xs.iter().copied().max().unwrap_or(0),
                minimum_y: ys.iter().copied().min().unwrap_or(0),
                maximum_y: ys.iter().copied().max().unwrap_or(0),
                centroid_x: xs.iter().sum::<i64>() as f64 / count as f64,
                centroid_y: ys.iter().sum::<i64>() as f64 / count as f64,
                focus_ids,
            }
        })
        .collect();
    summaries.sort_by(|a, b| a.minimum_x.cmp(&b.minimum_x).then_with(|| compare_code_units(&a.id, &b.id)));
    summaries
}
