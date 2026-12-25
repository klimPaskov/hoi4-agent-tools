//! Gameplay-neutral compact reflow: several deterministic repair and compression candidates are
//! measured with the same layout engine; invalid geometry cannot win, aesthetic tradeoffs are
//! settled by the score.
//!
//! Ported from `src/hoi4_agent_tools/focus/compact.ts` (the planning the tools call,
//! `compactFocusTreePlanAsync`, and `assertCompactLayoutQuality`).

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use hoi4_core::canonical::compare_code_units;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::ServiceError;
use crate::layout::{FocusLayoutWorkBudget, focus_lane_id, layout_focus_tree_with_budget};
use crate::limits::FOCUS_LAYOUT_WORK_MAX;
use crate::model::*;
use crate::quality::evaluate_focus_layout_quality;
use crate::quality::graph::build_quality_graph;
use crate::quality::js::math_round;
use crate::quality::orthogonal::measure_orthogonal_connectors;
use crate::quality::scorecard::QualityReport;
use crate::quality::types::QualityNode;

const COMPACT_SAME_ROW_SPACING: i64 = 2;
const COMPACT_LANE_SPACING: f64 = 8.0;
const SMALL_COMPACT_SCALES: [f64; 6] = [0.2, 0.3, 0.4, 0.55, 0.7, 0.9];
const LARGE_COMPACT_SCALES: [f64; 4] = [0.55, 0.6, 0.7, 0.8];
const COMPACT_LAYOUT_WORK_MAX: u64 = FOCUS_LAYOUT_WORK_MAX * 10;
const COMPACT_HARD_DIAGNOSTICS: [&str; 9] = [
    "FOCUS_LAYOUT_CONNECTOR_CROSSING_UNSATISFIED",
    "FOCUS_LAYOUT_CONNECTOR_THROUGH_NODE",
    "FOCUS_LAYOUT_COORDINATE_CONFLICT",
    "FOCUS_LAYOUT_LANE_BOUNDS_UNSATISFIED",
    "FOCUS_LAYOUT_MUTUAL_EXCLUSION_SPACING_UNSATISFIED",
    "FOCUS_LAYOUT_PARENT_NOT_ABOVE",
    "FOCUS_LAYOUT_PARENT_ORDER_UNSATISFIED",
    "FOCUS_LAYOUT_SAME_ROW_SPACING_UNSATISFIED",
    "FOCUS_LAYOUT_VISIBLE_OVERLAP",
];
const COMPACT_AESTHETIC_DIAGNOSTICS: [&str; 6] = [
    "FOCUS_LAYOUT_LINEAR_DETOUR",
    "FOCUS_LAYOUT_LONG_CONNECTOR",
    "FOCUS_LAYOUT_SIBLING_ANCHOR_DEVIATION",
    "FOCUS_LAYOUT_SIBLING_ASYMMETRY",
    "FOCUS_LAYOUT_STAIRCASE_CHAIN",
    "FOCUS_LAYOUT_ZIGZAG_CHAIN",
];
/// The curved-connector diagnostics are replaced by the orthogonal model.
const CURVED_CONNECTOR_DIAGNOSTICS: [&str; 2] = ["FOCUS_LAYOUT_CONNECTOR_CROSSING_UNSATISFIED", "FOCUS_LAYOUT_CONNECTOR_THROUGH_NODE"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymmetryPair {
    pub left_focus_id: String,
    pub right_focus_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymmetryGroup {
    pub center_focus_id: String,
    pub pairs: Vec<SymmetryPair>,
}

#[derive(Clone, Debug, Default)]
pub struct CompactFocusSelection {
    pub focus_ids: Option<Vec<String>>,
    pub pinned_focus_ids: Vec<String>,
    pub symmetry_groups: Vec<SymmetryGroup>,
}

pub struct CompactFocusResult {
    pub plan: FocusTreePlan,
    pub current_layout: FocusLayoutResult,
    pub proposed_layout: FocusLayoutResult,
    /// `improved` or `nothing_to_improve`.
    pub outcome: &'static str,
    /// Why a candidate could not replace the layout in place.
    pub blocked_by: Option<Vec<&'static str>>,
    /// `verdict_pass`, `no_better_candidate` or `candidates_regress`.
    pub reason: Option<&'static str>,
}

struct Selection<'s> {
    focus_ids: Option<HashSet<&'s str>>,
    pinned: HashSet<&'s str>,
    groups: &'s [SymmetryGroup],
}

#[derive(Clone, Copy)]
struct GateReading {
    hard_diagnostics: i64,
    crossings: i64,
    stems_through_plaques: i64,
    too_close_same_row: i64,
    bounding_center_offset_twice: i64,
}

/// A plan with its layout, and what was already read from the two.
struct Side {
    plan: FocusTreePlan,
    layout: FocusLayoutResult,
    gate: OnceCell<GateReading>,
    verdict: OnceCell<u8>,
}

impl Side {
    fn new(plan: FocusTreePlan, layout: FocusLayoutResult) -> Self {
        Self { plan, layout, gate: OnceCell::new(), verdict: OnceCell::new() }
    }
}

fn required_metrics(layout: &FocusLayoutResult) -> Result<&FocusLayoutMetrics, ServiceError> {
    layout.metrics.as_ref().ok_or_else(|| {
        ServiceError::new("FOCUS_COMPACT_METRICS_REQUIRED", "Compact focus reflow requires current layout quality metrics")
            .with_details(json!({ "treeId": layout.tree_id }))
    })
}

fn count_diagnostics(layout: &FocusLayoutResult, codes: &[&str]) -> i64 {
    layout.diagnostics.iter().filter(|diagnostic| codes.contains(&diagnostic.code.as_str())).count() as i64
}

fn named(found: &[(bool, &'static str)]) -> Vec<&'static str> {
    found.iter().filter(|(regressed, _)| *regressed).map(|(_, name)| *name).collect()
}

fn absolute_compact_regressions(layout: &FocusLayoutResult) -> Result<Vec<&'static str>, ServiceError> {
    let metrics = required_metrics(layout)?;
    Ok(named(&[
        (count_diagnostics(layout, &COMPACT_HARD_DIAGNOSTICS) > 0, "hardLayoutDiagnostics"),
        (metrics.connectors.crossing_count > 0, "connectorCrossingCount"),
        (metrics.connectors.node_intersection_count > 0, "connectorNodeIntersections"),
        (metrics.spacing.too_close_same_row_pair_count > 0, "sameRowSpacing"),
        (metrics.symmetry.bounding_center_offset_twice > 1, "boundingCenter"),
    ]))
}

fn relative_compact_regressions(current: &FocusLayoutResult, proposed: &FocusLayoutResult) -> Result<Vec<&'static str>, ServiceError> {
    let before = required_metrics(current)?;
    let after = required_metrics(proposed)?;
    Ok(named(&[
        (count_diagnostics(proposed, &COMPACT_HARD_DIAGNOSTICS) > count_diagnostics(current, &COMPACT_HARD_DIAGNOSTICS), "hardLayoutDiagnostics"),
        (after.connectors.crossing_count > before.connectors.crossing_count, "connectorCrossingCount"),
        (after.connectors.node_intersection_count > before.connectors.node_intersection_count, "connectorNodeIntersections"),
        (after.spacing.too_close_same_row_pair_count > before.spacing.too_close_same_row_pair_count, "sameRowSpacing"),
    ]))
}

fn quality_nodes(layout: &FocusLayoutResult) -> Vec<QualityNode> {
    layout.nodes.iter().map(|node| QualityNode { id: node.id.clone(), x: node.x, y: node.y }).collect()
}

fn quality_report(plan: &FocusTreePlan, layout: &FocusLayoutResult) -> QualityReport {
    evaluate_focus_layout_quality(&plan.id, &plan.focuses, &plan.branch_groups, &quality_nodes(layout), None).report
}

/// Reads a layout under the in-game connector model. Connectors inside an all-to-all bundle share
/// one bar in the game, so a bundle never counts against a layout.
fn read_gate(side: &Side) -> Result<GateReading, ServiceError> {
    if let Some(reading) = side.gate.get() {
        return Ok(*reading);
    }
    let metrics = required_metrics(&side.layout)?;
    let graph = build_quality_graph(&side.plan.focuses, &side.plan.branch_groups, &quality_nodes(&side.layout));
    let orthogonal = measure_orthogonal_connectors(&graph);
    let reading = GateReading {
        hard_diagnostics: side
            .layout
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                let code = diagnostic.code.as_str();
                COMPACT_HARD_DIAGNOSTICS.contains(&code) && !CURVED_CONNECTOR_DIAGNOSTICS.contains(&code)
            })
            .count() as i64,
        crossings: orthogonal.crossings.len() as i64,
        stems_through_plaques: orthogonal.stems_through_plaques.len() as i64,
        too_close_same_row: metrics.spacing.too_close_same_row_pair_count,
        bounding_center_offset_twice: metrics.symmetry.bounding_center_offset_twice,
    };
    Ok(*side.gate.get_or_init(|| reading))
}

/// A candidate may not be worse than the layout it replaces, and a new tree starts from zero.
/// Whole-tree reflow also keeps the bounding box centred unless it already was not.
fn bundle_aware_regressions(candidate: &Side, baseline: Option<&Side>, whole_tree: bool) -> Result<Vec<&'static str>, ServiceError> {
    let after = read_gate(candidate)?;
    let before = match baseline {
        Some(side) => read_gate(side)?,
        None => GateReading { hard_diagnostics: 0, crossings: 0, stems_through_plaques: 0, too_close_same_row: 0, bounding_center_offset_twice: 1 },
    };
    Ok(named(&[
        (after.hard_diagnostics > before.hard_diagnostics, "hardLayoutDiagnostics"),
        (after.crossings > before.crossings, "connectorCrossingCount"),
        (after.stems_through_plaques > before.stems_through_plaques, "connectorNodeIntersections"),
        (after.too_close_same_row > before.too_close_same_row, "sameRowSpacing"),
        (whole_tree && after.bounding_center_offset_twice > before.bounding_center_offset_twice.max(1), "boundingCenter"),
    ]))
}

fn verdict_rank(side: &Side) -> u8 {
    *side.verdict.get_or_init(|| match quality_report(&side.plan, &side.layout).verdict {
        "pass" => 0,
        "review" => 1,
        "revise" => 2,
        _ => 3,
    })
}

/// Regressions that refuse a candidate. A candidate the curved-connector gate accepted is still
/// accepted; one that only failed it because of a bundle or an artefact of the curve model is
/// accepted when it is no worse than the current layout under the in-game connector model.
fn candidate_regressions(candidate: &Side, baseline: Option<&Side>, bounded: bool) -> Result<Vec<&'static str>, ServiceError> {
    let legacy = match baseline {
        Some(side) if bounded => relative_compact_regressions(&side.layout, &candidate.layout)?,
        _ => absolute_compact_regressions(&candidate.layout)?,
    };
    let regressions = if legacy.is_empty() { legacy } else { bundle_aware_regressions(candidate, baseline, !bounded)? };
    // Whatever the curve model says, compaction may not leave a layout that focus_inspect would
    // judge worse than the one in place.
    if regressions.is_empty() && baseline.is_some_and(|side| verdict_rank(candidate) > verdict_rank(side)) {
        return Ok(vec!["layoutVerdict"]);
    }
    Ok(regressions)
}

/// The first focus of every id.
fn first_focuses(plan: &FocusTreePlan) -> HashMap<&str, &FocusNodePlan> {
    let mut found = HashMap::new();
    for focus in &plan.focuses {
        found.entry(focus.id.as_str()).or_insert(focus);
    }
    found
}

fn prerequisite_ids<'a>(focuses: &HashMap<&str, &'a FocusNodePlan>, focus_id: &str) -> Vec<&'a str> {
    let mut ids: Vec<&str> = focuses
        .get(focus_id)
        .copied()
        .map(|focus| focus.prerequisites.groups.iter().flat_map(|group| group.focus_ids.iter().map(String::as_str)).collect())
        .unwrap_or_default();
    ids.sort_by(|left, right| compare_code_units(left, right));
    ids
}

fn compact_lane_bases(plan: &FocusTreePlan) -> HashMap<String, i64> {
    let mut configured: Vec<&FocusLaneGroup> = plan.lane_groups.iter().collect();
    configured.sort_by(|left, right| left.order.cmp(&right.order).then_with(|| compare_code_units(&left.id, &right.id)));
    let configured_ids: HashSet<&str> = configured.iter().map(|lane| lane.id.as_str()).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut discovered: Vec<String> =
        plan.focuses.iter().map(|focus| focus_lane_id(plan, focus)).filter(|id| !configured_ids.contains(id.as_str()) && seen.insert(id.clone())).collect();
    discovered.sort_by(|left, right| compare_code_units(left, right));
    let lane_ids: Vec<String> = configured.iter().map(|lane| lane.id.clone()).chain(discovered).collect();
    let middle = (lane_ids.len() as f64 - 1.0) / 2.0;
    lane_ids.into_iter().enumerate().map(|(index, id)| (id, math_round((index as f64 - middle) * COMPACT_LANE_SPACING) as i64)).collect()
}

fn structural_anchor_x(
    plan: &FocusTreePlan,
    focus: &FocusNodePlan,
    parents: &[&str],
    preferred_x: &HashMap<String, i64>,
    lane_bases: &HashMap<String, i64>,
) -> i64 {
    let mut coordinates: Vec<i64> = parents.iter().filter_map(|id| preferred_x.get(*id).copied()).collect();
    coordinates.sort_unstable();
    if coordinates.len() > 1 && focus.convergence {
        return coordinates.iter().sum::<i64>().div_euclid(coordinates.len() as i64);
    }
    if !coordinates.is_empty() {
        let middle = coordinates.len() / 2;
        if coordinates.len() % 2 == 1 {
            return coordinates[middle];
        }
        return (coordinates[middle - 1] + coordinates[middle]).div_euclid(2);
    }
    lane_bases.get(&focus_lane_id(plan, focus)).copied().unwrap_or(0)
}

fn structural_rows(plan: &FocusTreePlan) -> Option<HashMap<&str, i64>> {
    let focuses = first_focuses(plan);
    let parents_by_focus: HashMap<&str, Vec<&str>> = focuses
        .keys()
        .map(|&id| {
            let mut parents = prerequisite_ids(&focuses, id);
            parents.retain(|parent| focuses.contains_key(parent));
            parents.dedup();
            (id, parents)
        })
        .collect();
    let mut children_by_focus: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut unresolved: HashMap<&str, i64> = HashMap::new();
    for focus in &plan.focuses {
        let parents = parents_by_focus.get(focus.id.as_str()).map(Vec::as_slice).unwrap_or_default();
        unresolved.insert(focus.id.as_str(), parents.len() as i64);
        for &parent in parents {
            children_by_focus.entry(parent).or_default().push(focus.id.as_str());
        }
    }
    for children in children_by_focus.values_mut() {
        children.sort_by(|left, right| compare_code_units(left, right));
    }
    let mut rows: HashMap<&str, i64> = HashMap::new();
    let mut pending: Vec<&str> = plan.focuses.iter().map(|focus| focus.id.as_str()).filter(|id| unresolved.get(id).copied().unwrap_or(0) == 0).collect();
    pending.sort_by(|left, right| compare_code_units(right, left));
    for &id in &pending {
        rows.insert(id, 0);
    }
    let mut visited = 0usize;
    while let Some(id) = pending.pop() {
        visited += 1;
        let next_row = rows.get(id).copied().unwrap_or(0) + 1;
        for &child in children_by_focus.get(id).map(Vec::as_slice).unwrap_or_default() {
            let row = rows.get(child).copied().unwrap_or(0).max(next_row);
            rows.insert(child, row);
            let remaining = unresolved.get(child).copied().unwrap_or(0) - 1;
            unresolved.insert(child, remaining);
            if remaining == 0 {
                pending.push(child);
            }
        }
    }
    // The layout engine reports dependency cycles. A cyclic graph keeps its authored rows.
    (visited == plan.focuses.len()).then_some(rows)
}

type Cohort<'a> = (Option<String>, Vec<&'a str>, i64);

fn mirror_sibling_cohorts(plan: &FocusTreePlan, preferred_x: &mut HashMap<String, i64>, preferred_y: &HashMap<String, i64>) {
    let focuses = first_focuses(plan);
    let lane_bases = compact_lane_bases(plan);
    // In the order of their first member: a cohort moves what later cohorts read.
    let mut cohorts: Vec<Vec<&str>> = Vec::new();
    let mut cohort_of: HashMap<Cohort, usize> = HashMap::new();
    let mut child_ids: HashMap<&str, Vec<&str>> = HashMap::new();
    for focus in &plan.focuses {
        let parents = prerequisite_ids(&focuses, &focus.id);
        for &parent in &parents {
            child_ids.entry(parent).or_default().push(focus.id.as_str());
        }
        let lane = parents.is_empty().then(|| focus_lane_id(plan, focus));
        let key = (lane, parents, preferred_y.get(&focus.id).copied().unwrap_or(0));
        let at = *cohort_of.entry(key).or_insert_with(|| {
            cohorts.push(Vec::new());
            cohorts.len() - 1
        });
        cohorts[at].push(focus.id.as_str());
    }
    for mut cohort in cohorts {
        if cohort.len() < 2 {
            continue;
        }
        cohort.sort_by(|left, right| {
            let x = |id: &str| preferred_x.get(id).copied().unwrap_or(0);
            x(left).cmp(&x(right)).then_with(|| compare_code_units(left, right))
        });
        let Some(focus) = focuses.get(cohort[0]).copied() else { continue };
        let parents = prerequisite_ids(&focuses, cohort[0]);
        let anchor = structural_anchor_x(plan, focus, &parents, preferred_x, &lane_bases);
        let first_x = anchor - ((cohort.len() as i64 - 1) * COMPACT_SAME_ROW_SPACING) / 2;
        let delta_x: HashMap<&str, i64> = cohort
            .iter()
            .enumerate()
            .map(|(index, &id)| (id, first_x + index as i64 * COMPACT_SAME_ROW_SPACING - preferred_x.get(id).copied().unwrap_or(0)))
            .collect();
        let mut reachable_by: HashMap<&str, HashSet<&str>> = HashMap::new();
        for &root in &cohort {
            let mut pending = vec![root];
            let mut visited: HashSet<&str> = HashSet::new();
            while let Some(id) = pending.pop() {
                if !visited.insert(id) {
                    continue;
                }
                reachable_by.entry(id).or_default().insert(root);
                pending.extend(child_ids.get(id).map(Vec::as_slice).unwrap_or_default());
            }
        }
        for (id, owners) in reachable_by {
            if owners.len() != 1 {
                continue;
            }
            let delta = owners.iter().next().and_then(|owner| delta_x.get(owner).copied());
            if let (Some(delta), Some(current)) = (delta, preferred_x.get_mut(id)) {
                *current += delta;
            }
        }
    }
}

fn straighten_linear_chains(plan: &FocusTreePlan, preferred_x: &mut HashMap<String, i64>, preferred_y: &mut HashMap<String, i64>) {
    let focuses = first_focuses(plan);
    let parent_ids: HashMap<&str, Vec<&str>> = focuses.keys().map(|&id| (id, prerequisite_ids(&focuses, id))).collect();
    let mut child_counts: HashMap<&str, usize> = HashMap::new();
    for parents in parent_ids.values() {
        for &parent in parents {
            *child_counts.entry(parent).or_default() += 1;
        }
    }
    let mut ordered: Vec<&FocusNodePlan> = plan.focuses.iter().collect();
    ordered.sort_by(|left, right| {
        let row = |focus: &FocusNodePlan| preferred_y.get(&focus.id).copied().unwrap_or(0);
        row(left).cmp(&row(right)).then_with(|| compare_code_units(&left.id, &right.id))
    });
    for focus in ordered {
        let [parent] = parent_ids.get(focus.id.as_str()).map(Vec::as_slice).unwrap_or_default() else { continue };
        if child_counts.get(parent).copied().unwrap_or(0) != 1 {
            continue;
        }
        let (Some(x), Some(y)) = (preferred_x.get(*parent).copied(), preferred_y.get(*parent).copied()) else { continue };
        preferred_x.insert(focus.id.clone(), x);
        preferred_y.insert(focus.id.clone(), y + 1);
    }
}

#[derive(Clone, Copy)]
struct Strategy {
    scale: f64,
    compress_rows: bool,
    structural_rows: bool,
    mirror_siblings: bool,
    straighten_chains: bool,
}

const PRESERVE: Strategy = Strategy { scale: 1.0, compress_rows: false, structural_rows: false, mirror_siblings: false, straighten_chains: false };

fn validated_selection<'s>(plan: &FocusTreePlan, requested: &'s CompactFocusSelection) -> Result<Selection<'s>, ServiceError> {
    if requested.focus_ids.as_ref().is_some_and(Vec::is_empty) {
        return Err(ServiceError::new("FOCUS_COMPACT_SELECTION_EMPTY", "Compact focus selection requires at least one focus"));
    }
    let known: HashSet<&str> = plan.focuses.iter().map(|focus| focus.id.as_str()).collect();
    let refused = |code: &str, message: &str, id: &str| ServiceError::new(code, message).with_details(json!({ "treeId": plan.id, "focusId": id }));
    for id in requested.focus_ids.iter().flatten().chain(&requested.pinned_focus_ids) {
        if !known.contains(id.as_str()) {
            return Err(refused("FOCUS_COMPACT_SELECTION_UNKNOWN", "Compact focus selection names an unknown focus", id));
        }
    }
    let mut used: HashSet<&str> = HashSet::new();
    for group in &requested.symmetry_groups {
        if !known.contains(group.center_focus_id.as_str()) {
            return Err(refused("FOCUS_COMPACT_SYMMETRY_UNKNOWN", "Symmetry center is unknown", &group.center_focus_id));
        }
        for pair in &group.pairs {
            for id in [&pair.left_focus_id, &pair.right_focus_id] {
                if !known.contains(id.as_str()) {
                    return Err(refused("FOCUS_COMPACT_SYMMETRY_UNKNOWN", "Symmetry focus is unknown", id));
                }
                if id == &group.center_focus_id || !used.insert(id.as_str()) {
                    return Err(refused("FOCUS_COMPACT_SYMMETRY_DUPLICATE", "A symmetry focus must belong to one pair and differ from its center", id));
                }
            }
        }
    }
    Ok(Selection {
        focus_ids: requested.focus_ids.as_ref().map(|ids| ids.iter().map(String::as_str).collect()),
        pinned: requested.pinned_focus_ids.iter().map(String::as_str).collect(),
        groups: &requested.symmetry_groups,
    })
}

fn points(layout: &FocusLayoutResult) -> HashMap<&str, (i64, i64)> {
    layout.nodes.iter().map(|node| (node.id.as_str(), (node.x, node.y))).collect()
}

fn symmetry_violations(layout: &FocusLayoutResult, groups: &[SymmetryGroup]) -> Vec<Value> {
    let positions = points(layout);
    let mut violations = Vec::new();
    for group in groups {
        let Some(center) = positions.get(group.center_focus_id.as_str()) else { continue };
        for pair in &group.pairs {
            let (Some(left), Some(right)) = (positions.get(pair.left_focus_id.as_str()), positions.get(pair.right_focus_id.as_str())) else {
                continue;
            };
            let x_offset = left.0 + right.0 - 2 * center.0;
            let y_offset = left.1 - right.1;
            if x_offset.abs() <= 1 && y_offset == 0 {
                continue;
            }
            violations.push(json!({
                "centerFocusId": group.center_focus_id,
                "leftFocusId": pair.left_focus_id,
                "rightFocusId": pair.right_focus_id,
                "xOffset": x_offset,
                "yOffset": y_offset,
            }));
        }
    }
    violations
}

fn apply_symmetry_groups(selection: &Selection, layout: &FocusLayoutResult, preferred_x: &mut HashMap<String, i64>, preferred_y: &mut HashMap<String, i64>) {
    let original = points(layout);
    let fixed = |id: &str| selection.pinned.contains(id) || selection.focus_ids.as_ref().is_some_and(|ids| !ids.contains(id));
    let original_x = |id: &str| original.get(id).map(|point| point.0);
    let original_y = |id: &str| original.get(id).map(|point| point.1);
    for group in selection.groups {
        let center = group.center_focus_id.as_str();
        let Some(center_x) = (if fixed(center) { original_x(center) } else { preferred_x.get(center).copied() }) else { continue };
        for pair in &group.pairs {
            let (left, right) = (pair.left_focus_id.as_str(), pair.right_focus_id.as_str());
            let (left_fixed, right_fixed) = (fixed(left), fixed(right));
            let left_x = if left_fixed { original_x(left) } else { preferred_x.get(left).copied() };
            let right_x = if right_fixed { original_x(right) } else { preferred_x.get(right).copied() };
            let (Some(left_x), Some(right_x)) = (left_x, right_x) else { continue };
            if !left_fixed && !right_fixed {
                let distance = (math_round((right_x - left_x) as f64 / 2.0) as i64).max(1);
                preferred_x.insert(left.to_string(), center_x - distance);
                preferred_x.insert(right.to_string(), center_x + distance);
            } else if !left_fixed {
                preferred_x.insert(left.to_string(), 2 * center_x - right_x);
            } else if !right_fixed {
                preferred_x.insert(right.to_string(), 2 * center_x - left_x);
            }
            let left_y = if left_fixed { original_y(left) } else { preferred_y.get(left).copied() };
            let right_y = if right_fixed { original_y(right) } else { preferred_y.get(right).copied() };
            let (Some(left_y), Some(right_y)) = (left_y, right_y) else { continue };
            let row = if left_fixed {
                left_y
            } else if right_fixed {
                right_y
            } else {
                math_round((left_y + right_y) as f64 / 2.0) as i64
            };
            if !left_fixed {
                preferred_y.insert(left.to_string(), row);
            }
            if !right_fixed {
                preferred_y.insert(right.to_string(), row);
            }
        }
    }
}

fn compact_candidate(plan: &FocusTreePlan, layout: &FocusLayoutResult, strategy: Strategy, selection: &Selection) -> FocusTreePlan {
    let selected = |id: &str| selection.focus_ids.as_ref().is_none_or(|ids| ids.contains(id));
    let whole = selection.focus_ids.is_none();
    let scope: Vec<&FocusLayoutNode> = layout.nodes.iter().filter(|node| selected(&node.id)).collect();
    let minimum_x = scope.iter().map(|node| node.x).min().unwrap_or(0);
    let maximum_x = scope.iter().map(|node| node.x).max().unwrap_or(0);
    let minimum_y = scope.iter().map(|node| node.y).min().unwrap_or(0);
    let center_x = (minimum_x + maximum_x) as f64 / 2.0;
    let offset_x = if whole { 0.0 } else { center_x };
    let mut preferred_x: HashMap<String, i64> =
        layout.nodes.iter().map(|node| (node.id.clone(), math_round((node.x as f64 - center_x) * strategy.scale + offset_x) as i64)).collect();
    let mut source_rows: Vec<i64> = scope.iter().map(|node| node.y).collect();
    source_rows.sort_unstable();
    source_rows.dedup();
    let compact_rows: HashMap<i64, i64> = source_rows.iter().enumerate().map(|(index, &row)| (row, index as i64)).collect();
    let mut preferred_y: HashMap<String, i64> = layout
        .nodes
        .iter()
        .map(|node| {
            let row = if strategy.compress_rows {
                compact_rows.get(&node.y).copied().unwrap_or(node.y - minimum_y) + if whole { 0 } else { minimum_y }
            } else if whole {
                node.y - minimum_y
            } else {
                node.y
            };
            (node.id.clone(), row)
        })
        .collect();
    if strategy.structural_rows
        && let Some(rows) = structural_rows(plan)
    {
        for (id, row) in rows {
            preferred_y.insert(id.to_string(), row);
        }
    }
    let mut rows: BTreeMap<i64, Vec<&FocusLayoutNode>> = BTreeMap::new();
    for node in &layout.nodes {
        rows.entry(preferred_y.get(&node.id).copied().unwrap_or(node.y)).or_default().push(node);
    }
    for row in rows.values_mut() {
        row.sort_by(|left, right| left.x.cmp(&right.x).then_with(|| compare_code_units(&left.id, &right.id)));
        let mut placed: Vec<i64> = Vec::with_capacity(row.len());
        for node in row.iter() {
            let requested = preferred_x.get(&node.id).copied().unwrap_or(0);
            placed.push(placed.last().map_or(requested, |&previous| requested.max(previous + COMPACT_SAME_ROW_SPACING)));
        }
        let total: i64 = row.iter().zip(&placed).map(|(node, &at)| preferred_x.get(&node.id).copied().unwrap_or(0) - at).sum();
        let drift = math_round(total as f64 / row.len() as f64) as i64;
        for (node, at) in row.iter().zip(placed) {
            preferred_x.insert(node.id.clone(), at + drift);
        }
    }
    if strategy.mirror_siblings {
        mirror_sibling_cohorts(plan, &mut preferred_x, &preferred_y);
    }
    if strategy.straighten_chains {
        straighten_linear_chains(plan, &mut preferred_x, &mut preferred_y);
    }
    apply_symmetry_groups(selection, layout, &mut preferred_x, &mut preferred_y);
    let mut compacted = plan.clone();
    if whole {
        for lane in &mut compacted.lane_groups {
            lane.minimum_x = None;
            lane.maximum_x = None;
        }
    }
    let current = points(layout);
    for focus in &mut compacted.focuses {
        if !selected(&focus.id) {
            continue;
        }
        if selection.pinned.contains(focus.id.as_str()) {
            match &mut focus.position {
                FocusPosition::Auto { .. } => {
                    if let Some(&(x, y)) = current.get(focus.id.as_str()) {
                        focus.position = FocusPosition::Fixed { x, y, pinned: true };
                    }
                }
                FocusPosition::Fixed { pinned, .. } | FocusPosition::Relative { pinned, .. } => *pinned = true,
            }
            continue;
        }
        focus.position = FocusPosition::Auto {
            pinned: false,
            preferred_x: Some(preferred_x.get(&focus.id).copied().unwrap_or(0)),
            preferred_y: Some(preferred_y.get(&focus.id).copied().unwrap_or(0)),
        };
    }
    compacted.provenance.imported_plan_hash = focus_plan_hash(&compacted);
    compacted
}

/// The numbers a layout is ranked by, smaller first, and its hash to break ties.
#[derive(Clone, PartialEq, PartialOrd)]
struct Score {
    numbers: [i64; 16],
    layout_hash: String,
}

fn compact_score(layout: &FocusLayoutResult) -> Result<Score, ServiceError> {
    let metrics = required_metrics(layout)?;
    Ok(Score {
        numbers: [
            count_diagnostics(layout, &COMPACT_HARD_DIAGNOSTICS),
            metrics.connectors.crossing_count,
            metrics.connectors.node_intersection_count,
            metrics.spacing.too_close_same_row_pair_count,
            count_diagnostics(layout, &COMPACT_AESTHETIC_DIAGNOSTICS),
            metrics.connectors.long_connector_count,
            metrics.symmetry.asymmetric_sibling_cohort_count,
            metrics.symmetry.off_anchor_sibling_cohort_count,
            metrics.symmetry.total_sibling_deviation,
            metrics.symmetry.total_sibling_anchor_deviation,
            metrics.connectors.maximum_horizontal_span,
            metrics.connectors.maximum_manhattan_span,
            metrics.connectors.total_horizontal_span,
            metrics.connectors.total_vertical_span,
            metrics.bounds.row_count,
            metrics.bounds.column_count,
        ],
        layout_hash: layout.layout_hash.clone(),
    })
}

fn strategies(focus_count: usize) -> Vec<Strategy> {
    let scales: &[f64] = if focus_count <= 50 {
        &SMALL_COMPACT_SCALES
    } else if focus_count <= 500 {
        &LARGE_COMPACT_SCALES
    } else if focus_count <= 2_000 {
        &[0.55, 0.65, 0.75]
    } else {
        &[0.65]
    };
    let mut all = vec![
        PRESERVE,
        Strategy { compress_rows: true, ..PRESERVE },
        Strategy { straighten_chains: true, ..PRESERVE },
        Strategy { mirror_siblings: true, ..PRESERVE },
    ];
    for &scale in scales {
        let base = Strategy { scale, mirror_siblings: true, straighten_chains: true, ..PRESERVE };
        all.push(base);
        all.push(Strategy { structural_rows: true, ..base });
    }
    all
}

fn needs_presentation_normalization(plan: &FocusTreePlan) -> bool {
    plan.focuses.iter().any(|focus| !matches!(focus.position, FocusPosition::Auto { .. }))
        || plan.lane_groups.iter().any(|lane| lane.minimum_x.is_some() || lane.maximum_x.is_some())
}

/// A whole-tree reflow of a layout that already passes every calibrated metric has nothing to gain;
/// an explicit branch, pins or symmetry request is still honoured.
fn already_passes(plan: &FocusTreePlan, layout: &FocusLayoutResult, selection: &Selection) -> bool {
    if selection.focus_ids.is_some() || !selection.pinned.is_empty() || !selection.groups.is_empty() {
        return false;
    }
    let report = quality_report(plan, layout);
    report.soft_metrics_evaluated && report.verdict == "pass"
}

/// The candidate beats the layout in place. The layout hash only breaks ties between equal layouts,
/// and recentring a tree that is off the centre of its bounding box counts as an improvement.
fn strictly_better(candidate: &FocusLayoutResult, current: &FocusLayoutResult) -> Result<bool, ServiceError> {
    let left = compact_score(candidate)?.numbers;
    let right = compact_score(current)?.numbers;
    if left != right {
        return Ok(left < right);
    }
    Ok(required_metrics(candidate)?.symmetry.bounding_center_offset_twice < required_metrics(current)?.symmetry.bounding_center_offset_twice - 1)
}

fn moved_outside_selection(current: &FocusLayoutResult, proposed: &FocusLayoutResult, selection: &Selection) -> Vec<String> {
    let mut fixed: HashSet<&str> = selection.pinned.clone();
    if let Some(ids) = &selection.focus_ids {
        fixed.extend(current.nodes.iter().map(|node| node.id.as_str()).filter(|id| !ids.contains(id)));
    }
    let before = points(current);
    proposed
        .nodes
        .iter()
        .filter(|node| fixed.contains(node.id.as_str()) && before.get(node.id.as_str()) != Some(&(node.x, node.y)))
        .map(|node| node.id.clone())
        .collect()
}

fn unchanged(plan: &FocusTreePlan, layout: FocusLayoutResult, blocked_by: Vec<&'static str>, reason: &'static str) -> CompactFocusResult {
    CompactFocusResult {
        plan: plan.clone(),
        proposed_layout: layout.clone(),
        current_layout: layout,
        outcome: "nothing_to_improve",
        blocked_by: Some(blocked_by),
        reason: Some(reason),
    }
}

fn improved(candidate: &Side, current_layout: FocusLayoutResult) -> CompactFocusResult {
    CompactFocusResult {
        plan: candidate.plan.clone(),
        current_layout,
        proposed_layout: candidate.layout.clone(),
        outcome: "improved",
        blocked_by: None,
        reason: None,
    }
}

/// Compact planning of one tree. Every candidate layout shares one work budget, `maximum_work`
/// when given.
pub fn compact_focus_tree_plan(plan: &FocusTreePlan, requested: &CompactFocusSelection, maximum_work: Option<u64>) -> Result<CompactFocusResult, ServiceError> {
    let selection = validated_selection(plan, requested)?;
    let mut budget = FocusLayoutWorkBudget::with_maximum(maximum_work.unwrap_or(COMPACT_LAYOUT_WORK_MAX))?;
    let mut options = FocusLayoutOptions { aggressive_aesthetic_repair: true, ..FocusLayoutOptions::default() };
    let current_layout = layout_focus_tree_with_budget(plan, &options, &mut budget)?;
    if already_passes(plan, &current_layout, &selection) {
        return Ok(unchanged(plan, current_layout, Vec::new(), "verdict_pass"));
    }
    let normalized = needs_presentation_normalization(plan).then(|| compact_candidate(plan, &current_layout, PRESERVE, &selection));
    let previous = selection.focus_ids.as_ref().map(|ids| {
        let mut scoped = current_layout.clone();
        scoped.nodes.retain(|node| !ids.contains(node.id.as_str()));
        scoped
    });
    options.previous = previous;
    let normalized_layout = match &normalized {
        Some(candidate) => Some(layout_focus_tree_with_budget(candidate, &options, &mut budget)?),
        None => None,
    };
    let baseline = Side::new(plan.clone(), current_layout);
    let bounded = selection.focus_ids.is_some();
    let mut selected: Option<(Score, Rc<Side>)> = None;
    let mut fallback: Option<(Score, Rc<Side>)> = None;
    let mut exhausted: Option<ServiceError> = None;
    let mut blocked_focus_ids: Vec<String> = Vec::new();
    let mut blocked_symmetry: Vec<Value> = Vec::new();
    for strategy in strategies(plan.focuses.len()) {
        let candidate = compact_candidate(normalized.as_ref().unwrap_or(plan), normalized_layout.as_ref().unwrap_or(&baseline.layout), strategy, &selection);
        let layout = match layout_focus_tree_with_budget(&candidate, &options, &mut budget) {
            Ok(layout) => layout,
            Err(error) if error.code == "FOCUS_LAYOUT_WORK_BUDGET_BLOCKED" => {
                exhausted = Some(error);
                break;
            }
            Err(error) => return Err(error),
        };
        let moved = moved_outside_selection(&baseline.layout, &layout, &selection);
        if !moved.is_empty() {
            blocked_focus_ids.extend(moved);
            continue;
        }
        let symmetry = symmetry_violations(&layout, selection.groups);
        if !symmetry.is_empty() {
            blocked_symmetry = symmetry;
            continue;
        }
        let score = compact_score(&layout)?;
        let side = Rc::new(Side::new(candidate, layout));
        if fallback.as_ref().is_none_or(|(best, _)| score < *best) {
            fallback = Some((score.clone(), Rc::clone(&side)));
        }
        if !candidate_regressions(&side, Some(&baseline), bounded)?.is_empty() {
            continue;
        }
        if selected.as_ref().is_none_or(|(best, _)| score < *best) {
            selected = Some((score, side));
        }
    }

    if let Some((_, side)) = selected {
        if !strictly_better(&side.layout, &baseline.layout)? {
            return Ok(unchanged(plan, baseline.layout, Vec::new(), "no_better_candidate"));
        }
        return Ok(improved(&side, baseline.layout));
    }
    if let Some(error) = exhausted {
        return Err(error);
    }
    if let Some((_, side)) = fallback {
        // Every candidate is worse than the layout in place on something the gate protects: keep it
        // and name what blocked the best one.
        let regressions = candidate_regressions(&side, Some(&baseline), bounded)?;
        if !regressions.is_empty() {
            return Ok(unchanged(plan, baseline.layout, regressions, "candidates_regress"));
        }
        return Ok(improved(&side, baseline.layout));
    }
    if !blocked_focus_ids.is_empty() {
        blocked_focus_ids.sort_by(|left, right| compare_code_units(left, right));
        blocked_focus_ids.dedup();
        return Err(ServiceError::new("FOCUS_COMPACT_ANCHOR_CONFLICT", "No compact candidate preserves the selected branch boundary and pinned anchors")
            .with_details(json!({ "treeId": plan.id, "movedFocusIds": blocked_focus_ids })));
    }
    if !blocked_symmetry.is_empty() {
        return Err(ServiceError::new("FOCUS_COMPACT_SYMMETRY_CONFLICT", "No compact candidate satisfies the requested symmetry pairs")
            .with_details(json!({ "treeId": plan.id, "pairs": blocked_symmetry })));
    }
    Err(ServiceError::new("FOCUS_COMPACT_LAYOUT_REQUIRED", "Compact focus planning did not produce a measurable layout candidate")
        .with_details(json!({ "treeId": plan.id })))
}

fn remedy(name: &str) -> &'static str {
    match name {
        "hardLayoutDiagnostics" => "Fix the hard layout errors first (hoi4.focus_inspect lists them: overlaps, a prerequisite that is not above, lane bounds)",
        "connectorCrossingCount" => {
            "Move one of the crossing connectors to another column, or declare the crossing group as a bundle by giving every parent the same children"
        }
        "connectorNodeIntersections" => {
            "Move the focus a connector runs through out of the column of its parent, or pass compactFocusIds for the branch and pinnedFocusIds for its neighbours"
        }
        "sameRowSpacing" => "Keep focuses on one row at least 2 columns apart",
        "boundingCenter" => "Recentre the tree: pin the trunk and compact each side with compactFocusIds",
        "layoutVerdict" => "The candidate would be judged worse by hoi4.focus_inspect than the layout in place; compact only keeps layouts that are not worse",
        _ => "Inspect the layout and repair the named metric",
    }
}

fn blocking_items(regressions: &[&'static str], proposed: &Side, baseline: Option<&Side>) -> Result<Vec<Value>, ServiceError> {
    let after = read_gate(proposed)?;
    let before = baseline.map(read_gate).transpose()?;
    Ok(regressions
        .iter()
        .map(|&name| {
            let (was, is) = match name {
                "layoutVerdict" => (baseline.map(|side| i64::from(verdict_rank(side))), i64::from(verdict_rank(proposed))),
                "hardLayoutDiagnostics" => (before.map(|reading| reading.hard_diagnostics), after.hard_diagnostics),
                "connectorCrossingCount" => (before.map(|reading| reading.crossings), after.crossings),
                "connectorNodeIntersections" => (before.map(|reading| reading.stems_through_plaques), after.stems_through_plaques),
                "sameRowSpacing" => (before.map(|reading| reading.too_close_same_row), after.too_close_same_row),
                "boundingCenter" => (before.map(|reading| reading.bounding_center_offset_twice), after.bounding_center_offset_twice),
                _ => (None, 0),
            };
            json!({ "name": name, "before": was, "after": is, "remedy": remedy(name) })
        })
        .collect())
}

/// Refuses compact rewrites that still contain invalid or unreadable geometry. With the plans, the
/// check reads connectors in the in-game model, treats bundles as one bar and only refuses a layout
/// that is worse than the one in place; without them it keeps the strict curved-connector gate.
pub fn assert_compact_layout_quality(
    current: Option<&FocusLayoutResult>,
    proposed: &FocusLayoutResult,
    relative_to_baseline: bool,
    plans: Option<(Option<&FocusTreePlan>, &FocusTreePlan)>,
) -> Result<(), ServiceError> {
    let proposed_side = plans.map(|(_, plan)| Side::new(plan.clone(), proposed.clone()));
    let baseline_side = match (plans.and_then(|(plan, _)| plan), current) {
        (Some(plan), Some(layout)) => Some(Side::new(plan.clone(), layout.clone())),
        _ => None,
    };
    let regressions = match (&proposed_side, current) {
        (Some(side), _) => candidate_regressions(side, baseline_side.as_ref(), relative_to_baseline)?,
        (None, Some(layout)) if relative_to_baseline => relative_compact_regressions(layout, proposed)?,
        (None, _) => absolute_compact_regressions(proposed)?,
    };
    if regressions.is_empty() {
        return Ok(());
    }
    let mut details = Map::new();
    details.insert("treeId".into(), json!(proposed.tree_id));
    details.insert("regressions".into(), json!(regressions));
    if let Some(side) = &proposed_side {
        details.insert("blocking".into(), Value::Array(blocking_items(&regressions, side, baseline_side.as_ref())?));
    }
    if let Some(layout) = current {
        details.insert("before".into(), json!(required_metrics(layout)?));
    }
    details.insert("proposed".into(), json!(required_metrics(proposed)?));
    Err(ServiceError::new("FOCUS_COMPACT_QUALITY_BLOCKED", "Compact focus reflow failed the layout-correctness gate").with_details(Value::Object(details)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::{FocusImportOptions, import_focus_trees, with_source};

    fn plan(text: &str) -> FocusTreePlan {
        with_source(text.as_bytes(), "t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()).plans.remove(0))
    }

    #[test]
    fn refuses_a_selection_that_names_an_unknown_focus() {
        let plan = plan("focus_tree = { id = t focus = { id = a x = 0 y = 0 } }\n");
        let selection = CompactFocusSelection { focus_ids: Some(vec!["b".into()]), ..CompactFocusSelection::default() };
        assert_eq!(compact_focus_tree_plan(&plan, &selection, None).err().unwrap().code, "FOCUS_COMPACT_SELECTION_UNKNOWN");
    }
}
