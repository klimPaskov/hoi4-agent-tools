//! The deterministic focus layout: places every focus, repairs connector crossings, refines the
//! connector quality and reports layout diagnostics and metrics.
//!
//! Ported from `src/hoi4_agent_tools/focus/layout.ts`. The TypeScript code runs as generators that
//! yield for protocol cancellation; the port runs straight through, because the engine operation
//! has no event loop to yield to. Every `work.spend` call is kept with the same phase and amount,
//! because the budget decides when a layout is blocked, and every search keeps its order, because
//! the order decides which of two equal layouts wins.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation, sort_diagnostics};
use serde_json::{Map, Value, json};

use crate::diagnostic_collector::DiagnosticCollector;
use crate::error::ServiceError;
use crate::geometry::*;
use crate::limits::*;
use crate::model::*;

const DEFAULT_LANE_SPACING: i64 = 8;
const DEFAULT_NODE_SPACING: i64 = 2;
const LONG_CONNECTOR_HORIZONTAL_SPAN: i64 = 8;
const LONG_CONNECTOR_VERTICAL_SPAN: i64 = 4;
const LONG_CONNECTOR_MANHATTAN_SPAN: i64 = 10;
const CONNECTOR_REFINEMENT_WORK_MAX: u64 = 7_000_000;

/// `FocusLayoutWorkBudget`: a reusable ceiling shared by one or more layout runs.
#[derive(Debug)]
pub struct FocusLayoutWorkBudget {
    used: u64,
    maximum_work: u64,
}

impl FocusLayoutWorkBudget {
    pub fn new() -> Self {
        Self { used: 0, maximum_work: FOCUS_LAYOUT_WORK_MAX }
    }

    pub fn with_maximum(maximum_work: u64) -> Result<Self, ServiceError> {
        if maximum_work == 0 {
            return Err(ServiceError::new("FOCUS_LAYOUT_WORK_BUDGET_INVALID", "Focus layout work budget must be a positive safe integer")
                .with_details(json!({ "maximumWork": maximum_work })));
        }
        Ok(Self { used: 0, maximum_work })
    }

    pub fn consumed(&self) -> u64 {
        self.used
    }

    pub fn spend(&mut self, phase: &str, amount: u64) -> Result<(), ServiceError> {
        if amount > self.maximum_work - self.used {
            return Err(ServiceError::new("FOCUS_LAYOUT_WORK_BUDGET_BLOCKED", "Focus layout exceeds the fixed placement and comparison work ceiling")
                .with_details(json!({ "phase": phase, "used": self.used, "requested": amount, "maximumWork": self.maximum_work })));
        }
        self.used += amount;
        Ok(())
    }
}

impl Default for FocusLayoutWorkBudget {
    fn default() -> Self {
        Self::new()
    }
}

enum LayoutError {
    Service(ServiceError),
    /// `FocusLayoutSubBudgetExhausted`: the connector refinement ran out of its own allowance.
    SubBudgetExhausted,
}

impl From<ServiceError> for LayoutError {
    fn from(error: ServiceError) -> Self {
        LayoutError::Service(error)
    }
}

type Res<T> = Result<T, LayoutError>;

/// A connector between two placed focuses, with the coordinates it was read at.
#[derive(Clone, Copy, Debug)]
struct Edge {
    parent: usize,
    child: usize,
    px: i64,
    py: i64,
    cx: i64,
    cy: i64,
}

#[derive(Clone, Copy)]
struct Definition {
    key: usize,
    parent: usize,
    child: usize,
}

#[derive(Clone)]
struct PNode {
    x: i64,
    y: i64,
    lane: String,
    preserved: bool,
    source_mode: &'static str,
}

#[derive(Clone, Copy)]
struct LaneBounds {
    minimum: f64,
    maximum: f64,
}

#[derive(Default, Clone)]
struct CandidateConflicts {
    visible_overlaps: Vec<usize>,
    focus_spacing: Vec<usize>,
    mutual_exclusions: Vec<usize>,
}

impl CandidateConflicts {
    fn any(&self) -> bool {
        !self.visible_overlaps.is_empty() || !self.focus_spacing.is_empty() || !self.mutual_exclusions.is_empty()
    }
}

struct CandidateCoordinate {
    x: i64,
    conflicts_at_preferred: CandidateConflicts,
    crossings_at_preferred: i64,
    crossings: i64,
}

#[derive(Clone, Copy)]
struct Spans {
    horizontal: i64,
    vertical: i64,
    manhattan: i64,
}

fn spans_of(edge: &Edge) -> Spans {
    let horizontal = (edge.px - edge.cx).abs();
    let vertical = (edge.py - edge.cy).abs();
    Spans { horizontal, vertical, manhattan: horizontal + vertical }
}

fn long_spans(spans: Spans) -> bool {
    spans.horizontal > LONG_CONNECTOR_HORIZONTAL_SPAN || spans.vertical > LONG_CONNECTOR_VERTICAL_SPAN || spans.manhattan > LONG_CONNECTOR_MANHATTAN_SPAN
}

fn long_connector(edge: &Edge) -> bool {
    long_spans(spans_of(edge))
}

fn shares_endpoint(left: &Edge, right: &Edge) -> bool {
    left.parent == right.parent || left.parent == right.child || left.child == right.parent || left.child == right.child
}

fn vertical_interiors_overlap(left: &Edge, right: &Edge) -> bool {
    let left_minimum = left.py.min(left.cy);
    let left_maximum = left.py.max(left.cy);
    let right_minimum = right.py.min(right.cy);
    let right_maximum = right.py.max(right.cy);
    left_minimum.max(right_minimum) < left_maximum.min(right_maximum)
}

fn edge_points(edge: &Edge) -> Vec<FocusPoint> {
    flatten_focus_connector_curve(&focus_connector_curve((edge.px, edge.py), (edge.cx, edge.cy), &FocusGeometry::default()))
}

fn js_round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

#[derive(Clone, Copy, Default)]
struct GlobalScore {
    crossing_count: i64,
    maximum_horizontal_span: i64,
    column_count: i64,
    total_horizontal_span: i64,
    bounding_center_offset_twice: i64,
}

fn better_global_score(c: &GlobalScore, k: &GlobalScore) -> bool {
    let left = [c.crossing_count, c.maximum_horizontal_span, c.column_count, c.total_horizontal_span, c.bounding_center_offset_twice];
    let right = [k.crossing_count, k.maximum_horizontal_span, k.column_count, k.total_horizontal_span, k.bounding_center_offset_twice];
    left < right
}

#[derive(Clone, Copy, Default)]
struct ConnectorScore {
    crossing_count: i64,
    node_intersection_count: i64,
    linear_detour_count: i64,
    asymmetric_sibling_cohort_count: i64,
    maximum_sibling_deviation: i64,
    total_sibling_deviation: i64,
    off_anchor_sibling_cohort_count: i64,
    maximum_sibling_anchor_deviation: i64,
    total_sibling_anchor_deviation: i64,
    long_connector_count: i64,
    maximum_manhattan_span: i64,
    maximum_horizontal_span: i64,
    total_manhattan_span: i64,
    total_horizontal_span: i64,
    column_count: i64,
    bounding_center_offset_twice: i64,
}

fn better_connector_score(c: &ConnectorScore, k: &ConnectorScore, aggressive: bool) -> bool {
    if c.long_connector_count > k.long_connector_count {
        return false;
    }
    let fields = |s: &ConnectorScore| -> Vec<i64> {
        if aggressive {
            vec![
                s.crossing_count,
                s.node_intersection_count,
                s.long_connector_count,
                s.linear_detour_count,
                s.asymmetric_sibling_cohort_count,
                s.maximum_sibling_deviation,
                s.total_sibling_deviation,
                s.off_anchor_sibling_cohort_count,
                s.maximum_sibling_anchor_deviation,
                s.total_sibling_anchor_deviation,
                s.maximum_manhattan_span,
                s.maximum_horizontal_span,
                s.total_manhattan_span,
                s.total_horizontal_span,
                s.column_count,
                s.bounding_center_offset_twice,
            ]
        } else {
            vec![
                s.crossing_count,
                s.node_intersection_count,
                s.maximum_manhattan_span,
                s.maximum_horizontal_span,
                s.long_connector_count,
                s.total_manhattan_span,
                s.total_horizontal_span,
                s.asymmetric_sibling_cohort_count,
                s.maximum_sibling_deviation,
                s.total_sibling_deviation,
                s.off_anchor_sibling_cohort_count,
                s.maximum_sibling_anchor_deviation,
                s.total_sibling_anchor_deviation,
                s.column_count,
                s.bounding_center_offset_twice,
            ]
        }
    };
    let (left, right) = (fields(c), fields(k));
    for (a, b) in left.iter().zip(right.iter()) {
        if a == b {
            continue;
        }
        return a < b;
    }
    false
}

struct SiblingQuality {
    asymmetric_sibling_cohort_count: i64,
    maximum_sibling_deviation: i64,
    total_sibling_deviation: i64,
    off_anchor_sibling_cohort_count: i64,
    maximum_sibling_anchor_deviation: i64,
    total_sibling_anchor_deviation: i64,
    parent_focus_ids: BTreeSet<usize>,
}

struct SymmetrySummary {
    asymmetric_sibling_cohort_count: i64,
    total_sibling_deviation: i64,
    maximum_sibling_deviation: i64,
    off_anchor_sibling_cohort_count: i64,
    total_sibling_anchor_deviation: i64,
    maximum_sibling_anchor_deviation: i64,
}

struct SpacingSummary {
    same_row_pair_count: i64,
    too_close_same_row_pair_count: i64,
    minimum_same_row_spacing: i64,
}

type Override<'a> = Option<&'a [(usize, i64)]>;

fn override_x(over: Override, id: usize) -> Option<i64> {
    over.and_then(|list| list.iter().find(|(focus, _)| *focus == id).map(|(_, x)| *x))
}

struct Ctx<'a> {
    focuses: Vec<&'a FocusNodePlan>,
    index: HashMap<String, usize>,
    previous: HashMap<usize, FocusLayoutNode>,
    placed: Vec<Option<PNode>>,
    placed_order: Vec<usize>,
    occupied: HashMap<(i64, i64), usize>,
    occupied_rows: HashMap<i64, HashMap<i64, usize>>,
    definitions_by_focus: HashMap<usize, Vec<Definition>>,
    definitions: Vec<Definition>,
    placed_connectors: Vec<usize>,
    mutual_exclusions: HashMap<usize, BTreeSet<usize>>,
    lane_bases: HashMap<String, i64>,
    lane_bounds: HashMap<String, LaneBounds>,
    lane_ids: Vec<String>,
    sibling_offsets: HashMap<usize, i64>,
    sibling_cohorts: Vec<Vec<usize>>,
    node_spacing: i64,
    minimum_mutual_exclusion_spacing: i64,
    aggressive: bool,
    decisions: Vec<FocusLayoutDecision>,
    diagnostics: DiagnosticCollector,
    plan_lane_order: HashMap<String, usize>,
    work: &'a mut FocusLayoutWorkBudget,
    sub: Option<(u64, u64)>,
}

fn location_of(focus: &FocusNodePlan) -> Option<SourceLocation> {
    focus.source_location.clone()
}

fn layout_note(code: &str, severity: Severity, message: String, location: Option<SourceLocation>, details: Option<Value>) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(code, severity, Category::Layout, message);
    diagnostic.location = location;
    diagnostic.details = details.and_then(|value| value.as_object().cloned());
    diagnostic
}

/// The lane a focus is laid out in: its own lane, its branch's lane, its branch, or `default`.
pub fn focus_lane_id(plan: &FocusTreePlan, focus: &FocusNodePlan) -> String {
    if let Some(lane) = &focus.lane_id {
        return lane.clone();
    }
    if let Some(branch_id) = &focus.branch_id {
        if let Some(branch) = plan.branch_groups.iter().find(|branch| &branch.id == branch_id) {
            if let Some(lane) = &branch.lane_id {
                return lane.clone();
            }
        }
        return branch_id.clone();
    }
    "default".to_string()
}

fn configured_lanes(plan: &FocusTreePlan) -> Vec<&FocusLaneGroup> {
    let mut configured: Vec<&FocusLaneGroup> = plan.lane_groups.iter().collect();
    configured.sort_by(|left, right| left.order.cmp(&right.order).then_with(|| compare_code_units(&left.id, &right.id)));
    configured
}

fn compute_lane_bases(plan: &FocusTreePlan, discovered: &[String], spacing: i64) -> HashMap<String, i64> {
    let configured = configured_lanes(plan);
    let mut all: Vec<String> = configured.iter().map(|lane| lane.id.clone()).collect();
    all.extend(discovered.iter().filter(|id| !configured.iter().any(|lane| &lane.id == *id)).cloned());
    let mut unique: Vec<String> = Vec::new();
    for id in all {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    let count = unique.len() as f64;
    let mut result = HashMap::new();
    for (index, id) in unique.iter().enumerate() {
        let lane = configured.iter().find(|candidate| &candidate.id == id);
        let default_x = js_round((index as f64 - (count - 1.0) / 2.0) * spacing as f64) as f64;
        let minimum = lane.and_then(|l| l.minimum_x).map_or(f64::NEG_INFINITY, |v| v as f64);
        let maximum = lane.and_then(|l| l.maximum_x).map_or(f64::INFINITY, |v| v as f64);
        let bounded = minimum.max(maximum.min(default_x));
        result.insert(id.clone(), bounded as i64);
    }
    result
}

fn compute_lane_bounds(plan: &FocusTreePlan) -> Result<HashMap<String, LaneBounds>, ServiceError> {
    let mut result = HashMap::new();
    for lane in &plan.lane_groups {
        let minimum = lane.minimum_x.map_or(f64::NEG_INFINITY, |v| v as f64);
        let maximum = lane.maximum_x.map_or(f64::INFINITY, |v| v as f64);
        if minimum > maximum {
            let mut details = Map::new();
            details.insert("laneId".into(), json!(lane.id));
            details.insert("minimumX".into(), json!(lane.minimum_x));
            details.insert("maximumX".into(), json!(lane.maximum_x));
            return Err(ServiceError::new("FOCUS_LAYOUT_LANE_BOUNDS_INVALID", "Focus lane minimumX must be less than or equal to maximumX")
                .with_details(Value::Object(details)));
        }
        result.insert(lane.id.clone(), LaneBounds { minimum, maximum });
    }
    Ok(result)
}

fn prerequisite_ids(focus: &FocusNodePlan) -> Vec<&str> {
    focus.prerequisites.groups.iter().flat_map(|group| group.focus_ids.iter().map(String::as_str)).collect()
}

fn preferred_of(focus: &FocusNodePlan) -> (Option<i64>, Option<i64>) {
    match &focus.position {
        FocusPosition::Auto { preferred_x, preferred_y, .. } => (*preferred_x, *preferred_y),
        _ => (None, None),
    }
}

fn is_auto(focus: &FocusNodePlan) -> bool {
    matches!(focus.position, FocusPosition::Auto { .. })
}

/// Cohort keys are `JSON.stringify` of an array in the TypeScript code; any injective encoding of
/// the same fields groups identically.
fn cohort_key(lane: Option<&str>, parents: &[&str], preferred_x: Option<i64>, preferred_y: Option<i64>) -> String {
    json!([lane, parents, preferred_x, preferred_y]).to_string()
}

fn automatic_sibling_layout(plan: &FocusTreePlan, focuses: &[&FocusNodePlan], lane_ids: &[String], spacing: i64) -> (HashMap<usize, i64>, Vec<Vec<usize>>) {
    let mut placement_keys: Vec<String> = Vec::new();
    let mut placement_cohorts: HashMap<String, Vec<usize>> = HashMap::new();
    let mut metric_keys: Vec<String> = Vec::new();
    let mut metric_cohorts: HashMap<String, Vec<usize>> = HashMap::new();
    let lane_order: HashMap<&str, usize> = configured_lanes(plan).iter().enumerate().map(|(index, lane)| (lane.id.as_str(), index)).collect();
    for (index, focus) in focuses.iter().enumerate() {
        if !is_auto(focus) {
            continue;
        }
        let mut parents = prerequisite_ids(focus);
        parents.sort_by(|a, b| compare_code_units(a, b));
        let lane = if parents.is_empty() { Some(lane_ids[index].as_str()) } else { None };
        let (preferred_x, preferred_y) = preferred_of(focus);
        let placement_key = cohort_key(lane, &parents, preferred_x, preferred_y);
        let metric_key = json!([lane, parents, preferred_y]).to_string();
        let entry = placement_cohorts.entry(placement_key.clone()).or_default();
        if entry.is_empty() {
            placement_keys.push(placement_key);
        }
        entry.push(index);
        let entry = metric_cohorts.entry(metric_key.clone()).or_default();
        if entry.is_empty() {
            metric_keys.push(metric_key);
        }
        entry.push(index);
    }
    let mut offsets = HashMap::new();
    for key in &placement_keys {
        let cohort = placement_cohorts.get_mut(key).expect("a recorded key");
        cohort.sort_by(|left, right| {
            let left_lane = lane_ids[*left].as_str();
            let right_lane = lane_ids[*right].as_str();
            let order = |lane: &str| lane_order.get(lane).copied().unwrap_or(usize::MAX >> 11);
            order(left_lane)
                .cmp(&order(right_lane))
                .then_with(|| compare_code_units(left_lane, right_lane))
                .then_with(|| compare_code_units(&focuses[*left].id, &focuses[*right].id))
        });
        let len = cohort.len() as i64;
        for (index, focus) in cohort.iter().enumerate() {
            // Integer HOI4 coordinates cannot center an even cohort on an integer column. Floor
            // keeps exact mirror spacing around the adjacent half-grid.
            offsets.insert(*focus, ((2 * index as i64 - (len - 1)) * spacing).div_euclid(2));
        }
    }
    let mut cohorts = Vec::new();
    for key in &metric_keys {
        let cohort = metric_cohorts.get_mut(key).expect("a recorded key");
        cohort.sort_by(|a, b| compare_code_units(&focuses[*a].id, &focuses[*b].id));
        if cohort.len() > 1 {
            cohorts.push(cohort.clone());
        }
    }
    (offsets, cohorts)
}

impl<'a> Ctx<'a> {
    fn id(&self, focus: usize) -> &str {
        &self.focuses[focus].id
    }

    fn spend(&mut self, phase: &str, amount: u64) -> Res<()> {
        match self.sub {
            Some((started_at, maximum)) => {
                if self.work.consumed() - started_at + amount > maximum {
                    return Err(LayoutError::SubBudgetExhausted);
                }
                self.work.spend(&format!("connector refinement: {phase}"), amount)?;
                Ok(())
            }
            None => {
                self.work.spend(phase, amount)?;
                Ok(())
            }
        }
    }

    fn lane_of(&self, focus: usize) -> &str {
        &self.lane_ids[focus]
    }

    fn bounds_for(&self, focus: usize) -> LaneBounds {
        self.lane_bounds.get(self.lane_of(focus)).copied().unwrap_or(LaneBounds { minimum: f64::NEG_INFINITY, maximum: f64::INFINITY })
    }

    fn within_lane(&self, focus: usize, x: i64) -> bool {
        let bounds = self.bounds_for(focus);
        x as f64 >= bounds.minimum && x as f64 <= bounds.maximum
    }

    fn node(&self, focus: usize) -> Option<&PNode> {
        self.placed[focus].as_ref()
    }

    fn placed_nodes(&self) -> Vec<(usize, &PNode)> {
        self.placed_order.iter().map(|&i| (i, self.placed[i].as_ref().expect("a placed focus"))).collect()
    }

    fn structural_anchor_x(&self, focus: &FocusNodePlan, parents: &[(i64, i64)], lane: &str) -> i64 {
        if parents.len() > 1 && focus.convergence {
            return parents.iter().map(|p| p.0).sum::<i64>().div_euclid(parents.len() as i64);
        }
        if !parents.is_empty() {
            let mut ordered: Vec<i64> = parents.iter().map(|p| p.0).collect();
            ordered.sort();
            let middle = ordered.len() / 2;
            if ordered.len() % 2 == 1 {
                return ordered[middle];
            }
            return (ordered[middle - 1] + ordered[middle]).div_euclid(2);
        }
        self.lane_bases.get(lane).copied().unwrap_or(0)
    }

    fn live_edge(&self, definition: &Definition) -> Option<Edge> {
        let parent = self.node(definition.parent)?;
        let child = self.node(definition.child)?;
        Some(Edge { parent: definition.parent, child: definition.child, px: parent.x, py: parent.y, cx: child.x, cy: child.y })
    }

    /// The placed connectors in the order they were recorded.
    fn placed_edges(&self) -> Vec<Edge> {
        self.placed_connectors.iter().filter_map(|&key| self.live_edge(&self.definitions[key])).collect()
    }

    fn connector_edges(&mut self) -> Res<Vec<Edge>> {
        let mut edges = Vec::new();
        for key in self.placed_connectors.clone() {
            self.spend("connector edge snapshot", 1)?;
            if let Some(edge) = self.live_edge(&self.definitions[key]) {
                edges.push(edge);
            }
        }
        edges.sort_by(|left, right| {
            compare_code_units(self.id(left.parent), self.id(right.parent)).then_with(|| compare_code_units(self.id(left.child), self.id(right.child)))
        });
        Ok(edges)
    }

    fn connector_crossings(&mut self, edges: &[Edge]) -> Res<(i64, Vec<(Edge, Edge)>)> {
        let mut crossings: Vec<(Edge, Edge)> = Vec::new();
        let flattened: Vec<Vec<FocusPoint>> = edges.iter().map(edge_points).collect();
        // Most focus connectors span one or two grid rows. Index those rows so unrelated branches
        // do not consume the fixed work budget as an E^2 scan.
        let maximum_bucket_span: i64 = 64;
        let mut by_row: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut long_edges: Vec<usize> = Vec::new();
        let intervals: Vec<(i64, i64)> = edges.iter().map(|e| (e.py.min(e.cy), e.py.max(e.cy))).collect();
        for (index, (minimum, maximum)) in intervals.iter().enumerate() {
            let span = maximum - minimum;
            if span <= 0 {
                continue;
            }
            if span > maximum_bucket_span {
                long_edges.push(index);
                continue;
            }
            for row in *minimum..*maximum {
                self.spend("connector row index", 1)?;
                by_row.entry(row).or_default().push(index);
            }
        }
        let mut crossing_count = 0;
        for left_index in 0..flattened.len() {
            let (minimum, maximum) = intervals[left_index];
            let span = maximum - minimum;
            if span <= 0 {
                continue;
            }
            let mut candidates: BTreeSet<usize> = BTreeSet::new();
            if span > maximum_bucket_span {
                for index in left_index + 1..edges.len() {
                    candidates.insert(index);
                }
            } else {
                for row in minimum..maximum {
                    if let Some(bucket) = by_row.get(&row) {
                        candidates.extend(bucket.iter().copied().filter(|&index| index > left_index));
                    }
                }
                candidates.extend(long_edges.iter().copied().filter(|&index| index > left_index));
            }
            for right_index in candidates {
                self.spend("connector pair examination", 1)?;
                if shares_endpoint(&edges[left_index], &edges[right_index]) {
                    continue;
                }
                if !vertical_interiors_overlap(&edges[left_index], &edges[right_index]) {
                    continue;
                }
                if focus_connector_polylines_intersect(&flattened[left_index], &flattened[right_index]) {
                    crossing_count += 1;
                    if crossings.len() < FOCUS_DIAGNOSTIC_MAX - 1 {
                        crossings.push((edges[left_index], edges[right_index]));
                    }
                }
            }
        }
        Ok((crossing_count, crossings))
    }

    fn candidate_edge(&self, definition: &Definition, focus: usize, x: i64, y: i64) -> Option<Edge> {
        let parent = if definition.parent == focus { Some((x, y)) } else { self.node(definition.parent).map(|n| (n.x, n.y)) };
        let child = if definition.child == focus { Some((x, y)) } else { self.node(definition.child).map(|n| (n.x, n.y)) };
        let (parent, child) = (parent?, child?);
        Some(Edge { parent: definition.parent, child: definition.child, px: parent.0, py: parent.1, cx: child.0, cy: child.1 })
    }

    fn crossing_count_for_candidate(&mut self, focus: usize, x: i64, y: i64, stop_at: i64) -> Res<i64> {
        let definitions = self.definitions_by_focus.get(&focus).cloned().unwrap_or_default();
        let mut candidate_edges = Vec::new();
        for definition in &definitions {
            self.spend("candidate connector edge construction", 1)?;
            if let Some(edge) = self.candidate_edge(definition, focus, x, y) {
                candidate_edges.push(edge);
            }
        }
        // Snapshot once so every incident candidate edge is compared.
        let existing: Vec<(Edge, Vec<FocusPoint>)> = self.placed_edges().into_iter().map(|edge| (edge, edge_points(&edge))).collect();
        let candidates: Vec<(Edge, Vec<FocusPoint>)> = candidate_edges.into_iter().map(|edge| (edge, edge_points(&edge))).collect();
        let mut crossings = 0;
        for (candidate_edge, candidate_points) in &candidates {
            for (existing_edge, existing_points) in &existing {
                self.spend("candidate connector pair examination", 1)?;
                if shares_endpoint(candidate_edge, existing_edge) {
                    continue;
                }
                if !vertical_interiors_overlap(candidate_edge, existing_edge) {
                    continue;
                }
                if focus_connector_polylines_intersect(candidate_points, existing_points) {
                    crossings += 1;
                    if crossings >= stop_at {
                        return Ok(crossings);
                    }
                }
            }
        }
        Ok(crossings)
    }

    fn horizontal_span_for_candidate(&self, focus: usize, x: i64) -> i64 {
        let mut span = 0;
        for definition in self.definitions_by_focus.get(&focus).map(Vec::as_slice).unwrap_or(&[]) {
            let other = if definition.parent == focus { definition.child } else { definition.parent };
            if let Some(node) = self.node(other) {
                span += (x - node.x).abs();
            }
        }
        span
    }

    fn candidate_conflicts(&mut self, focus: usize, x: i64, y: i64) -> Res<CandidateConflicts> {
        self.spend("candidate overlap lookup", 1)?;
        // Focus coordinates are integers and the rendered node is smaller than one grid step on
        // both axes, so visible overlap is exactly a coordinate-key collision.
        let visible_overlaps = match self.occupied.get(&(x, y)) {
            Some(&other) if other != focus => vec![other],
            _ => Vec::new(),
        };
        let mut focus_spacing: Vec<usize> = Vec::new();
        if self.occupied_rows.contains_key(&y) {
            for offset in 1..self.node_spacing {
                self.spend("candidate same-row spacing lookup", 2)?;
                for candidate_x in [x - offset, x + offset] {
                    if let Some(&neighbor) = self.occupied_rows.get(&y).and_then(|row| row.get(&candidate_x)) {
                        if neighbor != focus {
                            focus_spacing.push(neighbor);
                        }
                    }
                }
            }
        }
        focus_spacing.sort_by(|a, b| compare_code_units(self.id(*a), self.id(*b)));
        let mut mutual_exclusions: Vec<usize> = Vec::new();
        let others: Vec<usize> = self.mutual_exclusions.get(&focus).map(|set| set.iter().copied().collect()).unwrap_or_default();
        for other in others {
            self.spend("candidate mutual-exclusion comparison", 1)?;
            if let Some(node) = self.node(other) {
                if (x - node.x).abs() < self.minimum_mutual_exclusion_spacing {
                    mutual_exclusions.push(other);
                }
            }
        }
        mutual_exclusions.sort_by(|a, b| compare_code_units(self.id(*a), self.id(*b)));
        Ok(CandidateConflicts { visible_overlaps, focus_spacing, mutual_exclusions })
    }

    fn record_occupied(&mut self, focus: usize, x: i64, y: i64) {
        if let Some(&existing) = self.occupied.get(&(x, y)) {
            if existing != focus {
                let message = format!("Focuses {} and {} occupy ({}, {})", self.id(existing), self.id(focus), x, y);
                let ids = json!([self.id(existing), self.id(focus)]);
                let location = location_of(self.focuses[focus]);
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_COORDINATE_CONFLICT",
                    Severity::Error,
                    message,
                    location,
                    Some(json!({ "focusIds": ids, "x": x, "y": y })),
                ));
                return;
            }
        }
        self.occupied.insert((x, y), focus);
        self.occupied_rows.entry(y).or_default().insert(x, focus);
    }

    fn record_placed(&mut self, focus: usize, node: PNode) -> Res<()> {
        let (x, y) = (node.x, node.y);
        self.placed[focus] = Some(node);
        self.placed_order.push(focus);
        self.record_occupied(focus, x, y);
        for definition in self.definitions_by_focus.get(&focus).cloned().unwrap_or_default() {
            self.spend("connector adjacency update", 1)?;
            if self.node(definition.parent).is_some() && self.node(definition.child).is_some() && !self.placed_connectors.contains(&definition.key) {
                self.placed_connectors.push(definition.key);
            }
        }
        Ok(())
    }

    fn move_placed_x(&mut self, focus: usize, x: i64) {
        let (old_x, y) = {
            let node = self.node(focus).expect("a placed focus");
            (node.x, node.y)
        };
        self.occupied.remove(&(old_x, y));
        if let Some(row) = self.occupied_rows.get_mut(&y) {
            row.remove(&old_x);
            if row.is_empty() {
                self.occupied_rows.remove(&y);
            }
        }
        self.placed[focus].as_mut().expect("a placed focus").x = x;
        self.occupied.insert((x, y), focus);
        self.occupied_rows.entry(y).or_default().insert(x, focus);
    }

    fn rebuild_occupancy(&mut self) {
        self.occupied.clear();
        self.occupied_rows.clear();
        for index in 0..self.placed_order.len() {
            let focus = self.placed_order[index];
            let (x, y) = {
                let node = self.node(focus).expect("a placed focus");
                (node.x, node.y)
            };
            self.occupied.insert((x, y), focus);
            self.occupied_rows.entry(y).or_default().insert(x, focus);
        }
    }

    fn available_x(&mut self, focus: usize, preferred: i64, y: i64) -> Res<CandidateCoordinate> {
        let conflicts_at_preferred = self.candidate_conflicts(focus, preferred, y)?;
        let crossings_at_preferred = self.crossing_count_for_candidate(focus, preferred, y, i64::MAX)?;
        if !conflicts_at_preferred.any() && crossings_at_preferred == 0 {
            return Ok(CandidateCoordinate { x: preferred, conflicts_at_preferred, crossings_at_preferred, crossings: 0 });
        }
        struct Best {
            x: i64,
            crossings: i64,
            distance: i64,
            horizontal_span: i64,
        }
        let mut best: Option<Best> = if conflicts_at_preferred.any() {
            None
        } else {
            Some(Best { x: preferred, crossings: crossings_at_preferred, distance: 0, horizontal_span: self.horizontal_span_for_candidate(focus, preferred) })
        };
        // Crossing optimization is deliberately local to the declared lane or preferred
        // coordinate. Thirty-two spacing steps cover a 129-column search window.
        let optimization_steps: i64 = 32;
        for distance in 1..=optimization_steps {
            for offset in [-distance, distance] {
                self.spend("automatic placement candidate", 1)?;
                let x = preferred + offset * self.node_spacing;
                if !self.within_lane(focus, x) {
                    continue;
                }
                let conflicts = self.candidate_conflicts(focus, x, y)?;
                if conflicts.any() {
                    continue;
                }
                let stop = best.as_ref().map_or(i64::MAX, |b| b.crossings);
                let crossings = self.crossing_count_for_candidate(focus, x, y, stop)?;
                let horizontal_span = self.horizontal_span_for_candidate(focus, x);
                let better = match &best {
                    None => true,
                    Some(b) => {
                        crossings < b.crossings
                            || (crossings == b.crossings && distance < b.distance)
                            || (crossings == b.crossings && distance == b.distance && horizontal_span < b.horizontal_span)
                            || (crossings == b.crossings && distance == b.distance && horizontal_span == b.horizontal_span && x.abs() < b.x.abs())
                            || (crossings == b.crossings && distance == b.distance && horizontal_span == b.horizontal_span && x.abs() == b.x.abs() && x < b.x)
                    }
                };
                if better {
                    best = Some(Best { x, crossings, distance, horizontal_span });
                }
            }
            if let Some(b) = &best {
                if b.crossings == 0 && b.distance == distance {
                    return Ok(CandidateCoordinate { x: b.x, conflicts_at_preferred, crossings_at_preferred, crossings: b.crossings });
                }
            }
        }
        if let Some(b) = &best {
            return Ok(CandidateCoordinate { x: b.x, conflicts_at_preferred, crossings_at_preferred, crossings: b.crossings });
        }
        for distance in optimization_steps + 1..10_000 {
            for offset in [-distance, distance] {
                self.spend("automatic placement fallback candidate", 1)?;
                let x = preferred + offset * self.node_spacing;
                if !self.within_lane(focus, x) {
                    continue;
                }
                if self.candidate_conflicts(focus, x, y)?.any() {
                    continue;
                }
                let crossings = self.crossing_count_for_candidate(focus, x, y, i64::MAX)?;
                return Ok(CandidateCoordinate { x, conflicts_at_preferred, crossings_at_preferred, crossings });
            }
        }
        let lane_id = self.lane_of(focus).to_string();
        let bounds = self.bounds_for(focus);
        let mut details = Map::new();
        details.insert("focusId".into(), json!(self.id(focus)));
        details.insert("laneId".into(), json!(lane_id));
        if bounds.minimum.is_finite() {
            details.insert("minimumX".into(), json!(bounds.minimum as i64));
        }
        if bounds.maximum.is_finite() {
            details.insert("maximumX".into(), json!(bounds.maximum as i64));
        }
        Err(ServiceError::new("FOCUS_LAYOUT_LANE_CAPACITY_BLOCKED", "No collision-free coordinate is available inside the focus lane bounds")
            .with_details(Value::Object(details))
            .into())
    }

    fn crossing_count_for_candidate_set(&mut self, candidates: &[(usize, i64)], stop_at: i64) -> Res<i64> {
        let mut definitions: BTreeMap<usize, Definition> = BTreeMap::new();
        for (focus, _) in candidates {
            for definition in self.definitions_by_focus.get(focus).map(Vec::as_slice).unwrap_or(&[]) {
                definitions.insert(definition.key, *definition);
            }
        }
        let set_x = |id: usize| candidates.iter().find(|(focus, _)| *focus == id).map(|(_, x)| *x);
        let mut candidate_edges: Vec<(Edge, Vec<FocusPoint>)> = Vec::new();
        for definition in definitions.values() {
            let (Some(parent), Some(child)) = (self.node(definition.parent), self.node(definition.child)) else { continue };
            let edge = Edge {
                parent: definition.parent,
                child: definition.child,
                px: set_x(definition.parent).unwrap_or(parent.x),
                py: parent.y,
                cx: set_x(definition.child).unwrap_or(child.x),
                cy: child.y,
            };
            let points = edge_points(&edge);
            candidate_edges.push((edge, points));
        }
        let candidate_ids: HashSet<usize> = candidates.iter().map(|(focus, _)| *focus).collect();
        let unaffected: Vec<(Edge, Vec<FocusPoint>)> = self
            .placed_edges()
            .into_iter()
            .filter(|edge| !candidate_ids.contains(&edge.parent) && !candidate_ids.contains(&edge.child))
            .map(|edge| (edge, edge_points(&edge)))
            .collect();
        let mut crossings = 0;
        for (candidate_index, (edge, points)) in candidate_edges.iter().enumerate() {
            for (unaffected_edge, unaffected_points) in &unaffected {
                self.spend("paired candidate connector pair examination", 1)?;
                if shares_endpoint(edge, unaffected_edge) {
                    continue;
                }
                if !vertical_interiors_overlap(edge, unaffected_edge) {
                    continue;
                }
                if !focus_connector_polylines_intersect(points, unaffected_points) {
                    continue;
                }
                crossings += 1;
                if crossings >= stop_at {
                    return Ok(crossings);
                }
            }
            for (other_edge, other_points) in &candidate_edges[candidate_index + 1..] {
                self.spend("paired candidate internal pair examination", 1)?;
                if shares_endpoint(edge, other_edge) || !vertical_interiors_overlap(edge, other_edge) {
                    continue;
                }
                if !focus_connector_polylines_intersect(points, other_points) {
                    continue;
                }
                crossings += 1;
                if crossings >= stop_at {
                    return Ok(crossings);
                }
            }
        }
        Ok(crossings)
    }

    fn candidate_set_conflicts(&self, candidates: &[(usize, i64)]) -> bool {
        let candidate_ids: HashSet<usize> = candidates.iter().map(|(focus, _)| *focus).collect();
        for &(focus, x) in candidates {
            if !self.within_lane(focus, x) {
                return true;
            }
            let Some(node) = self.node(focus) else { return true };
            if let Some(row) = self.occupied_rows.get(&node.y) {
                for offset in 0..self.node_spacing {
                    let xs: Vec<i64> = if offset == 0 { vec![x] } else { vec![x - offset, x + offset] };
                    for other_x in xs {
                        if let Some(&other) = row.get(&other_x) {
                            if !candidate_ids.contains(&other) {
                                return true;
                            }
                        }
                    }
                }
            }
            for excluded in self.mutual_exclusions.get(&focus).into_iter().flatten() {
                let excluded_x = candidates.iter().find(|(id, _)| id == excluded).map(|(_, x)| *x).or_else(|| self.node(*excluded).map(|n| n.x));
                if let Some(excluded_x) = excluded_x {
                    if (x - excluded_x).abs() < self.minimum_mutual_exclusion_spacing {
                        return true;
                    }
                }
            }
        }
        for left_index in 0..candidates.len() {
            let (left_id, left_x) = candidates[left_index];
            let Some(left) = self.node(left_id) else { continue };
            for &(right_id, right_x) in &candidates[left_index + 1..] {
                let Some(right) = self.node(right_id) else { continue };
                if left.y == right.y && (left_x - right_x).abs() < self.node_spacing {
                    return true;
                }
            }
        }
        false
    }

    fn can_move_for_soft_constraint(&self, focus: usize) -> bool {
        is_auto(self.focuses[focus]) && !self.previous.contains_key(&focus)
    }

    fn global_score(&self, crossing_count: i64, horizontal_spans: &[(Edge, i64)]) -> GlobalScore {
        let total: i64 = horizontal_spans.iter().map(|(_, span)| *span).sum();
        let maximum = horizontal_spans.iter().map(|(_, span)| *span).max().unwrap_or(0);
        let nodes = self.placed_nodes();
        let minimum_x = nodes.iter().map(|(_, n)| n.x).min().unwrap_or(0);
        let maximum_x = nodes.iter().map(|(_, n)| n.x).max().unwrap_or(0);
        GlobalScore {
            crossing_count,
            maximum_horizontal_span: maximum,
            column_count: maximum_x - minimum_x + 1,
            total_horizontal_span: total,
            bounding_center_offset_twice: (minimum_x + maximum_x).abs(),
        }
    }

    fn repair_connector_crossings(&mut self) -> Res<()> {
        let maximum_accepted_moves = 10;
        let maximum_distance: i64 = 24;
        let maximum_pair_distance: i64 = 8;
        let maximum_pair_candidates = 1_000;
        let maximum_repair_work: u64 = 500_000;
        let repair_started_at = self.work.consumed();
        let mut pair_candidates = 0;
        for _ in 0..maximum_accepted_moves {
            if self.work.consumed() - repair_started_at >= maximum_repair_work {
                return Ok(());
            }
            let edges = self.connector_edges()?;
            let (crossing_count, samples) = self.connector_crossings(&edges)?;
            if crossing_count == 0 {
                return Ok(());
            }
            let horizontal_spans: Vec<(Edge, i64)> = edges.iter().map(|edge| (*edge, spans_of(edge).horizontal)).collect();
            let total_horizontal_span: i64 = horizontal_spans.iter().map(|(_, s)| *s).sum();
            let nodes: Vec<(usize, i64)> = self.placed_nodes().iter().map(|(id, n)| (*id, n.x)).collect();
            let current_score = self.global_score(crossing_count, &horizontal_spans);
            let mut endpoint_ids: Vec<usize> = Vec::new();
            for (left, right) in &samples {
                for id in [left.parent, left.child, right.parent, right.child] {
                    if !endpoint_ids.contains(&id) {
                        endpoint_ids.push(id);
                    }
                }
            }
            endpoint_ids.sort_by(|a, b| compare_code_units(self.id(*a), self.id(*b)));
            let mut accepted = false;
            for &focus in &endpoint_ids {
                if !self.can_move_for_soft_constraint(focus) {
                    continue;
                }
                let Some(node) = self.node(focus).map(|n| (n.x, n.y)) else { continue };
                let incident: Vec<&(Edge, i64)> = horizontal_spans.iter().filter(|(edge, _)| edge.parent == focus || edge.child == focus).collect();
                let non_incident: Vec<&(Edge, i64)> = horizontal_spans.iter().filter(|(edge, _)| edge.parent != focus && edge.child != focus).collect();
                let current_incident_crossings = self.crossing_count_for_candidate(focus, node.0, node.1, i64::MAX)?;
                let current_incident_horizontal_span: i64 = incident.iter().map(|(_, s)| *s).sum();
                let maximum_non_incident: i64 = non_incident.iter().map(|(_, s)| *s).max().unwrap_or(0);
                let other_xs: Vec<i64> = nodes.iter().filter(|(id, _)| *id != focus).map(|(_, x)| *x).collect();
                let minimum_other_x = other_xs.iter().copied().min().unwrap_or(i64::MAX);
                let maximum_other_x = other_xs.iter().copied().max().unwrap_or(i64::MIN);
                self.spend("global crossing repair focus snapshot", (horizontal_spans.len() + nodes.len()) as u64)?;
                let mut distance = 1;
                while distance <= maximum_distance && !accepted {
                    if self.work.consumed() - repair_started_at >= maximum_repair_work {
                        return Ok(());
                    }
                    for x in [node.0 - distance, node.0 + distance] {
                        self.spend("global crossing repair candidate", 1)?;
                        if !self.within_lane(focus, x) {
                            continue;
                        }
                        if self.candidate_conflicts(focus, x, node.1)?.any() {
                            continue;
                        }
                        let candidate_incident_crossings = self.crossing_count_for_candidate(focus, x, node.1, current_incident_crossings + 1)?;
                        if candidate_incident_crossings > current_incident_crossings {
                            continue;
                        }
                        let candidate_incident_spans: Vec<i64> = incident
                            .iter()
                            .map(|(edge, _)| {
                                let other = if edge.parent == focus { edge.cx } else { edge.px };
                                (x - other).abs()
                            })
                            .collect();
                        let candidate_minimum_x = minimum_other_x.min(x);
                        let candidate_maximum_x = maximum_other_x.max(x);
                        let candidate_score = GlobalScore {
                            crossing_count: crossing_count - current_incident_crossings + candidate_incident_crossings,
                            maximum_horizontal_span: maximum_non_incident.max(candidate_incident_spans.iter().copied().max().unwrap_or(i64::MIN)),
                            column_count: candidate_maximum_x - candidate_minimum_x + 1,
                            total_horizontal_span: total_horizontal_span - current_incident_horizontal_span + candidate_incident_spans.iter().sum::<i64>(),
                            bounding_center_offset_twice: (candidate_minimum_x + candidate_maximum_x).abs(),
                        };
                        if !better_global_score(&candidate_score, &current_score) {
                            continue;
                        }
                        self.decisions.push(FocusLayoutDecision {
                            focus_id: self.id(focus).to_string(),
                            kind: "moved_to_reduce_crossings".into(),
                            message: format!(
                                "Global crossing repair moved ({}, {}) to ({}, {}); crossings {} -> {}",
                                node.0, node.1, x, node.1, current_score.crossing_count, candidate_score.crossing_count
                            ),
                        });
                        self.move_placed_x(focus, x);
                        accepted = true;
                        break;
                    }
                    distance += 1;
                }
                if accepted {
                    break;
                }
            }
            let mut left_index = 0;
            while left_index < endpoint_ids.len() && !accepted {
                let left_id = endpoint_ids[left_index];
                left_index += 1;
                if !self.can_move_for_soft_constraint(left_id) {
                    continue;
                }
                let Some(left_node) = self.node(left_id).map(|n| (n.x, n.y)) else { continue };
                let mut right_index = left_index;
                while right_index < endpoint_ids.len() && !accepted {
                    let right_id = endpoint_ids[right_index];
                    right_index += 1;
                    if !self.can_move_for_soft_constraint(right_id) {
                        continue;
                    }
                    let Some(right_node) = self.node(right_id).map(|n| (n.x, n.y)) else { continue };
                    let incident_edges: Vec<Edge> =
                        edges.iter().filter(|e| [left_id, right_id].contains(&e.parent) || [left_id, right_id].contains(&e.child)).copied().collect();
                    let non_incident_edges: Vec<Edge> =
                        edges.iter().filter(|e| ![left_id, right_id].contains(&e.parent) && ![left_id, right_id].contains(&e.child)).copied().collect();
                    let current_candidates = [(left_id, left_node.0), (right_id, right_node.0)];
                    let current_affected_crossings = self.crossing_count_for_candidate_set(&current_candidates, i64::MAX)?;
                    let current_incident_horizontal_span: i64 = incident_edges.iter().map(|e| spans_of(e).horizontal).sum();
                    let maximum_non_incident: i64 = non_incident_edges.iter().map(|e| spans_of(e).horizontal).max().unwrap_or(0);
                    let other_xs: Vec<i64> = nodes.iter().filter(|(id, _)| *id != left_id && *id != right_id).map(|(_, x)| *x).collect();
                    let minimum_other_x = other_xs.iter().copied().min().unwrap_or(i64::MAX);
                    let maximum_other_x = other_xs.iter().copied().max().unwrap_or(i64::MIN);
                    let mut left_distance = 1;
                    while left_distance <= maximum_pair_distance && !accepted {
                        for left_x in [left_node.0 - left_distance, left_node.0 + left_distance] {
                            let mut right_distance = 1;
                            while right_distance <= maximum_pair_distance && !accepted {
                                for right_x in [right_node.0 - right_distance, right_node.0 + right_distance] {
                                    if self.work.consumed() - repair_started_at >= maximum_repair_work {
                                        return Ok(());
                                    }
                                    pair_candidates += 1;
                                    self.spend("paired global crossing repair candidate", 1)?;
                                    if pair_candidates > maximum_pair_candidates {
                                        return Ok(());
                                    }
                                    let candidates = [(left_id, left_x), (right_id, right_x)];
                                    if self.candidate_set_conflicts(&candidates) {
                                        continue;
                                    }
                                    let candidate_affected_crossings = self.crossing_count_for_candidate_set(&candidates, current_affected_crossings + 1)?;
                                    if candidate_affected_crossings > current_affected_crossings {
                                        continue;
                                    }
                                    let x_of = |id: usize, fallback: i64| candidates.iter().find(|(focus, _)| *focus == id).map_or(fallback, |(_, x)| *x);
                                    let candidate_incident_spans: Vec<i64> =
                                        incident_edges.iter().map(|e| (x_of(e.parent, e.px) - x_of(e.child, e.cx)).abs()).collect();
                                    let candidate_minimum_x = minimum_other_x.min(left_x).min(right_x);
                                    let candidate_maximum_x = maximum_other_x.max(left_x).max(right_x);
                                    let candidate_score = GlobalScore {
                                        crossing_count: crossing_count - current_affected_crossings + candidate_affected_crossings,
                                        maximum_horizontal_span: maximum_non_incident.max(candidate_incident_spans.iter().copied().max().unwrap_or(i64::MIN)),
                                        column_count: candidate_maximum_x - candidate_minimum_x + 1,
                                        total_horizontal_span: total_horizontal_span - current_incident_horizontal_span
                                            + candidate_incident_spans.iter().sum::<i64>(),
                                        bounding_center_offset_twice: (candidate_minimum_x + candidate_maximum_x).abs(),
                                    };
                                    if !better_global_score(&candidate_score, &current_score) {
                                        continue;
                                    }
                                    self.decisions.push(FocusLayoutDecision {
                                        focus_id: self.id(left_id).to_string(),
                                        kind: "moved_to_reduce_crossings".into(),
                                        message: format!(
                                            "Paired crossing repair moved ({}, {}) to ({}, {}); crossings {} -> {}",
                                            left_node.0, left_node.1, left_x, left_node.1, current_score.crossing_count, candidate_score.crossing_count
                                        ),
                                    });
                                    self.decisions.push(FocusLayoutDecision {
                                        focus_id: self.id(right_id).to_string(),
                                        kind: "moved_to_reduce_crossings".into(),
                                        message: format!(
                                            "Paired crossing repair moved ({}, {}) to ({}, {}); crossings {} -> {}",
                                            right_node.0, right_node.1, right_x, right_node.1, current_score.crossing_count, candidate_score.crossing_count
                                        ),
                                    });
                                    self.placed[left_id].as_mut().expect("placed").x = left_x;
                                    self.placed[right_id].as_mut().expect("placed").x = right_x;
                                    self.rebuild_occupancy();
                                    accepted = true;
                                    break;
                                }
                                right_distance += 1;
                            }
                            if accepted {
                                break;
                            }
                        }
                        left_distance += 1;
                    }
                }
            }
            if !accepted {
                return Ok(());
            }
        }
        Ok(())
    }

    fn center_fully_automatic_layout(&mut self) {
        if !self.previous.is_empty()
            || self.focuses.iter().any(|focus| !is_auto(focus))
            || self.lane_bounds.values().any(|bounds| bounds.minimum.is_finite() || bounds.maximum.is_finite())
        {
            return;
        }
        let xs: Vec<i64> = self.placed_nodes().iter().map(|(_, n)| n.x).collect();
        if xs.is_empty() {
            return;
        }
        let minimum_x = xs.iter().copied().min().unwrap_or(0);
        let maximum_x = xs.iter().copied().max().unwrap_or(0);
        let shift = js_round(-((minimum_x + maximum_x) as f64) / 2.0);
        if shift == 0 {
            return;
        }
        for &focus in &self.placed_order.clone() {
            self.placed[focus].as_mut().expect("placed").x += shift;
        }
        for base in self.lane_bases.values_mut() {
            *base += shift;
        }
        self.rebuild_occupancy();
    }

    fn place_focus(&mut self, focus_index: usize, inherited_stack: &[usize]) -> Res<(i64, i64)> {
        self.spend("focus placement", 1)?;
        if let Some(existing) = self.node(focus_index) {
            return Ok((existing.x, existing.y));
        }
        let focus = self.focuses[focus_index];
        if inherited_stack.contains(&focus_index) {
            let lane = self.lane_of(focus_index).to_string();
            self.diagnostics.push(layout_note(
                "FOCUS_LAYOUT_DEPENDENCY_CYCLE",
                Severity::Error,
                format!("Layout dependency cycle contains {}", focus.id),
                location_of(focus),
                None,
            ));
            let fallback = PNode { x: self.lane_bases.get(&lane).copied().unwrap_or(0), y: 0, lane, preserved: false, source_mode: focus.position.mode() };
            let at = (fallback.x, fallback.y);
            self.record_placed(focus_index, fallback)?;
            return Ok(at);
        }
        if inherited_stack.len() >= FOCUS_GRAPH_MAX_DEPTH {
            return Err(ServiceError::new("FOCUS_LAYOUT_DEPTH_BUDGET_BLOCKED", "Focus layout dependency depth exceeds the fixed recursion ceiling")
                .with_details(json!({ "focusId": focus.id, "depth": inherited_stack.len() + 1, "maximumDepth": FOCUS_GRAPH_MAX_DEPTH }))
                .into());
        }
        let mut stack = inherited_stack.to_vec();
        stack.push(focus_index);
        let lane = self.lane_of(focus_index).to_string();
        let node: PNode;
        match &focus.position {
            FocusPosition::Fixed { x, y, .. } => {
                node = PNode { x: *x, y: *y, lane, preserved: true, source_mode: "fixed" };
                self.decisions.push(FocusLayoutDecision {
                    focus_id: focus.id.clone(),
                    kind: "preserved".into(),
                    message: format!("Preserved fixed coordinate ({}, {})", node.x, node.y),
                });
            }
            FocusPosition::Relative { x, y, relative_to, .. } => {
                match self.index.get(relative_to).copied() {
                    None => {
                        self.diagnostics.push(layout_note(
                            "FOCUS_LAYOUT_RELATIVE_TARGET_MISSING",
                            Severity::Error,
                            format!("Relative position target {relative_to} does not exist"),
                            location_of(focus),
                            Some(json!({ "focusId": focus.id, "target": relative_to })),
                        ));
                        node = PNode { x: *x, y: *y, lane, preserved: true, source_mode: "relative" };
                    }
                    Some(target) => {
                        let anchor = self.place_focus(target, &stack)?;
                        node = PNode { x: anchor.0 + x, y: anchor.1 + y, lane, preserved: true, source_mode: "relative" };
                    }
                }
                self.decisions.push(FocusLayoutDecision {
                    focus_id: focus.id.clone(),
                    kind: "relative".into(),
                    message: format!("Preserved relative offset from {relative_to}"),
                });
            }
            FocusPosition::Auto { preferred_x, preferred_y, .. } => {
                let mut parents: Vec<(i64, i64)> = Vec::new();
                for id in prerequisite_ids(focus) {
                    let Some(&parent) = self.index.get(id) else { continue };
                    parents.push(self.place_focus(parent, &stack)?);
                }
                let required_y = if parents.is_empty() { 0 } else { parents.iter().map(|p| p.1 + 1).max().unwrap_or(0) };
                if let Some(previous) = self.previous.get(&focus_index) {
                    let node = PNode { x: previous.x, y: previous.y, lane, preserved: true, source_mode: "auto" };
                    self.decisions.push(FocusLayoutDecision {
                        focus_id: focus.id.clone(),
                        kind: "preserved".into(),
                        message: format!("Preserved prior automatic coordinate ({}, {})", node.x, node.y),
                    });
                    let at = (node.x, node.y);
                    self.record_placed(focus_index, node)?;
                    return Ok(at);
                }
                let structural_x = self.structural_anchor_x(focus, &parents, &lane)
                    + if preferred_x.is_none() { self.sibling_offsets.get(&focus_index).copied().unwrap_or(0) } else { 0 };
                let requested_preferred_x = preferred_x.unwrap_or(structural_x);
                let requested_preferred_y = preferred_y.unwrap_or(required_y);
                let bounds = self.bounds_for(focus_index);
                let preferred_x_value = (requested_preferred_x as f64).min(bounds.maximum).max(bounds.minimum) as i64;
                let preferred_y_value = required_y.max(requested_preferred_y);
                let coordinate = self.available_x(focus_index, preferred_x_value, preferred_y_value)?;
                let moved = coordinate.x != requested_preferred_x || preferred_y_value != requested_preferred_y;
                node = PNode { x: coordinate.x, y: preferred_y_value, lane: lane.clone(), preserved: false, source_mode: "auto" };
                let names = |list: &[usize]| list.iter().map(|&i| self.id(i).to_string()).collect::<Vec<_>>().join(", ");
                let mut explanations: Vec<String> = Vec::new();
                if preferred_x_value != requested_preferred_x {
                    explanations.push(format!("lane {lane} bounds clamped x {requested_preferred_x} -> {preferred_x_value}"));
                }
                if preferred_y_value != requested_preferred_y {
                    explanations.push(format!("parent ordering raised y {requested_preferred_y} -> {preferred_y_value}"));
                }
                let conflicts = &coordinate.conflicts_at_preferred;
                if !conflicts.visible_overlaps.is_empty() {
                    explanations.push(format!("visible overlap with {}", names(&conflicts.visible_overlaps)));
                }
                if !conflicts.focus_spacing.is_empty() {
                    explanations.push(format!("same-row spacing from {}", names(&conflicts.focus_spacing)));
                }
                if !conflicts.mutual_exclusions.is_empty() {
                    explanations.push(format!("mutual-exclusion spacing from {}", names(&conflicts.mutual_exclusions)));
                }
                if coordinate.crossings < coordinate.crossings_at_preferred {
                    explanations.push(format!("connector crossings {} -> {}", coordinate.crossings_at_preferred, coordinate.crossings));
                }
                let moved_kind = if !conflicts.visible_overlaps.is_empty() {
                    "moved_for_collision"
                } else if !conflicts.focus_spacing.is_empty() {
                    "moved_for_spacing"
                } else if !conflicts.mutual_exclusions.is_empty() {
                    "moved_for_mutual_exclusion"
                } else if preferred_y_value != requested_preferred_y {
                    "moved_for_parent_order"
                } else if preferred_x_value != requested_preferred_x {
                    "moved_for_lane_bounds"
                } else {
                    "moved_to_reduce_crossings"
                };
                let message = if moved {
                    format!(
                        "Moved from preferred ({requested_preferred_x}, {requested_preferred_y}) to ({}, {}) to resolve {}",
                        node.x,
                        node.y,
                        explanations.join(" and ")
                    )
                } else {
                    format!("Placed in lane {lane} at ({}, {}); connector crossings {}", node.x, node.y, coordinate.crossings)
                };
                self.decisions.push(FocusLayoutDecision { focus_id: focus.id.clone(), kind: (if moved { moved_kind } else { "placed" }).into(), message });
            }
        }
        if let Some(fallback) = self.node(focus_index) {
            return Ok((fallback.x, fallback.y));
        }
        let at = (node.x, node.y);
        self.record_placed(focus_index, node)?;
        Ok(at)
    }

    fn visible_overlap_diagnostics(&mut self) -> Res<()> {
        let mut nodes: Vec<(usize, i64, i64)> = self.placed_nodes().iter().map(|(id, n)| (*id, n.x, n.y)).collect();
        nodes.sort_by(|a, b| compare_code_units(self.id(a.0), self.id(b.0)));
        let mut cells: HashMap<(i64, i64), Vec<(usize, i64, i64)>> = HashMap::new();
        for node in &nodes {
            cells.entry((node.1, node.2)).or_default().push(*node);
        }
        for left in &nodes {
            let mut candidates: Vec<(usize, i64, i64)> = Vec::new();
            for y in left.2 - 1..=left.2 + 1 {
                for x in left.1 - 1..=left.1 + 1 {
                    if let Some(cell) = cells.get(&(x, y)) {
                        for candidate in cell {
                            if compare_code_units(self.id(candidate.0), self.id(left.0)) == std::cmp::Ordering::Greater {
                                candidates.push(*candidate);
                            }
                        }
                    }
                }
            }
            candidates.sort_by(|a, b| compare_code_units(self.id(a.0), self.id(b.0)));
            for right in candidates {
                self.spend("final visible-overlap comparison", 1)?;
                if !focus_nodes_visibly_overlap((left.1, left.2), (right.1, right.2)) {
                    continue;
                }
                let (left_id, right_id) = (self.id(left.0).to_string(), self.id(right.0).to_string());
                let location = location_of(self.focuses[right.0]);
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_VISIBLE_OVERLAP",
                    Severity::Error,
                    format!("Focuses {left_id} and {right_id} visibly overlap"),
                    location,
                    Some(json!({ "focusIds": [left_id, right_id], "left": { "x": left.1, "y": left.2 }, "right": { "x": right.1, "y": right.2 } })),
                ));
            }
        }
        Ok(())
    }

    fn same_row_spacing_diagnostics(&mut self) -> Res<SpacingSummary> {
        let mut rows: BTreeMap<i64, Vec<(usize, i64)>> = BTreeMap::new();
        for (id, node) in self.placed_nodes() {
            rows.entry(node.y).or_default().push((id, node.x));
        }
        let mut same_row_pair_count = 0;
        let mut too_close = 0;
        let mut minimum_spacing: Option<i64> = None;
        for (y, mut row) in rows {
            row.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| compare_code_units(self.id(a.0), self.id(b.0))));
            for index in 1..row.len() {
                self.spend("same-row spacing diagnostic", 1)?;
                let (left, right) = (row[index - 1], row[index]);
                let spacing = right.1 - left.1;
                same_row_pair_count += 1;
                minimum_spacing = Some(minimum_spacing.map_or(spacing, |m| m.min(spacing)));
                if spacing >= self.node_spacing {
                    continue;
                }
                too_close += 1;
                let (left_id, right_id) = (self.id(left.0).to_string(), self.id(right.0).to_string());
                let movable: Vec<String> =
                    [left.0, right.0].iter().filter(|&&id| self.can_move_for_soft_constraint(id)).map(|&id| self.id(id).to_string()).collect();
                let location = location_of(self.focuses[right.0]);
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_SAME_ROW_SPACING_UNSATISFIED",
                    Severity::Warning,
                    format!("Focuses {left_id} and {right_id} are {spacing} columns apart on row {y}; {} are required", self.node_spacing),
                    location,
                    Some(json!({ "focusIds": [left_id, right_id], "y": y, "actualSpacing": spacing, "requiredSpacing": self.node_spacing, "movableFocusIds": movable })),
                ));
            }
        }
        Ok(SpacingSummary { same_row_pair_count, too_close_same_row_pair_count: too_close, minimum_same_row_spacing: minimum_spacing.unwrap_or(0) })
    }

    fn mutual_exclusion_spacing_diagnostics(&mut self) -> Res<()> {
        let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
        let entries: Vec<(usize, Vec<usize>)> = {
            let mut list: Vec<(usize, Vec<usize>)> = self.mutual_exclusions.iter().map(|(k, v)| (*k, v.iter().copied().collect())).collect();
            list.sort_by_key(|(k, _)| *k);
            list
        };
        for (focus, excluded) in &entries {
            self.spend("mutual-exclusion diagnostic construction", 1)?;
            for other in excluded {
                self.spend("mutual-exclusion diagnostic construction", 1)?;
                let mut pair = [self.id(*focus).to_string(), self.id(*other).to_string()];
                pair.sort_by(|a, b| compare_code_units(a, b));
                pairs.insert((pair[0].clone(), pair[1].clone()));
            }
        }
        let mut ordered: Vec<(String, String)> = pairs.into_iter().collect();
        ordered.sort_by(|a, b| compare_code_units(&format!("{}\0{}", a.0, a.1), &format!("{}\0{}", b.0, b.1)));
        for (left_id, right_id) in ordered {
            let (Some(&left_index), Some(&right_index)) = (self.index.get(&left_id), self.index.get(&right_id)) else { continue };
            let (Some(left), Some(right)) = (self.node(left_index), self.node(right_index)) else { continue };
            let distance = (left.x - right.x).abs();
            if distance >= self.minimum_mutual_exclusion_spacing {
                continue;
            }
            let movable: Vec<String> =
                [left_index, right_index].iter().filter(|&&id| self.can_move_for_soft_constraint(id)).map(|&id| self.id(id).to_string()).collect();
            let preserved: Vec<String> =
                [left_index, right_index].iter().filter(|&&id| !self.can_move_for_soft_constraint(id)).map(|&id| self.id(id).to_string()).collect();
            let reason = if movable.is_empty() {
                "both endpoints are fixed or relative"
            } else {
                "the remaining movable endpoint cannot change the authored relative relationship safely"
            };
            let location = location_of(self.focuses[right_index]);
            self.diagnostics.push(layout_note(
                "FOCUS_LAYOUT_MUTUAL_EXCLUSION_SPACING_UNSATISFIED",
                Severity::Warning,
                format!(
                    "Mutually exclusive focuses {left_id} and {right_id} are {distance} columns apart; {} are required, but {reason}",
                    self.minimum_mutual_exclusion_spacing
                ),
                location,
                Some(json!({
                    "focusIds": [left_id, right_id],
                    "actualSpacing": distance,
                    "requiredSpacing": self.minimum_mutual_exclusion_spacing,
                    "movableFocusIds": movable,
                    "preservedFocusIds": preserved,
                })),
            ));
        }
        Ok(())
    }

    fn connector_node_intersection_diagnostics(&mut self, edges: &[Edge]) -> Res<i64> {
        let mut nodes_by_y: Vec<(usize, i64, i64)> = self.placed_nodes().iter().map(|(id, n)| (*id, n.x, n.y)).collect();
        nodes_by_y.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| compare_code_units(self.id(a.0), self.id(b.0))));
        let mut intersection_count = 0;
        for edge in edges {
            let flattened = edge_points(edge);
            let (mut minimum_x, mut maximum_x, mut minimum_y, mut maximum_y) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
            for point in &flattened {
                minimum_x = minimum_x.min(point.x);
                maximum_x = maximum_x.max(point.x);
                minimum_y = minimum_y.min(point.y);
                maximum_y = maximum_y.max(point.y);
            }
            let minimum_node_y = (minimum_y - FOCUS_NODE_HEIGHT_PIXELS) / FOCUS_VERTICAL_GRID_PIXELS;
            let maximum_node_y = maximum_y / FOCUS_VERTICAL_GRID_PIXELS;
            let minimum_node_x = (minimum_x - FOCUS_NODE_WIDTH_PIXELS) / FOCUS_HORIZONTAL_GRID_PIXELS;
            let maximum_node_x = maximum_x / FOCUS_HORIZONTAL_GRID_PIXELS;
            let low = nodes_by_y.partition_point(|n| (n.2 as f64) < minimum_node_y);
            let mut candidates: Vec<(usize, i64, i64)> = Vec::new();
            for node in &nodes_by_y[low..] {
                if node.2 as f64 > maximum_node_y {
                    break;
                }
                if node.1 as f64 >= minimum_node_x && node.1 as f64 <= maximum_node_x {
                    candidates.push(*node);
                }
            }
            candidates.sort_by(|a, b| compare_code_units(self.id(a.0), self.id(b.0)));
            for node in candidates {
                if node.0 == edge.parent || node.0 == edge.child {
                    continue;
                }
                self.spend("connector-node intersection comparison", 1)?;
                if !focus_connector_polyline_intersects_rectangle(&flattened, &focus_node_rectangle((node.1, node.2), &FocusGeometry::default())) {
                    continue;
                }
                intersection_count += 1;
                let location = location_of(self.focuses[node.0]);
                let (parent_id, child_id, focus_id) = (self.id(edge.parent).to_string(), self.id(edge.child).to_string(), self.id(node.0).to_string());
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_CONNECTOR_THROUGH_NODE",
                    Severity::Warning,
                    format!("Connector {parent_id} -> {child_id} intersects unrelated focus {focus_id}"),
                    location,
                    Some(json!({ "parentId": parent_id, "childId": child_id, "focusId": focus_id })),
                ));
            }
        }
        Ok(intersection_count)
    }

    fn connector_crossing_diagnostics(&mut self, crossings: &[(Edge, Edge)]) {
        for (first, second) in crossings {
            let mut endpoint_ids: Vec<usize> = Vec::new();
            for id in [first.parent, first.child, second.parent, second.child] {
                if !endpoint_ids.contains(&id) {
                    endpoint_ids.push(id);
                }
            }
            let movable: Vec<String> = endpoint_ids.iter().filter(|&&id| self.can_move_for_soft_constraint(id)).map(|&id| self.id(id).to_string()).collect();
            let preserved: Vec<String> = endpoint_ids.iter().filter(|&&id| !self.can_move_for_soft_constraint(id)).map(|&id| self.id(id).to_string()).collect();
            let reason = if movable.is_empty() {
                "all connector endpoints are fixed or relative"
            } else {
                "no collision-free deterministic candidate reduced the crossing without moving preserved endpoints"
            };
            let location = location_of(self.focuses[second.child]);
            let (a, b, c, d) =
                (self.id(first.parent).to_string(), self.id(first.child).to_string(), self.id(second.parent).to_string(), self.id(second.child).to_string());
            self.diagnostics.push(layout_note(
                "FOCUS_LAYOUT_CONNECTOR_CROSSING_UNSATISFIED",
                Severity::Warning,
                format!("Connectors {a} -> {b} and {c} -> {d} still cross because {reason}"),
                location,
                Some(json!({ "first": [a, b], "second": [c, d], "movableFocusIds": movable, "preservedFocusIds": preserved })),
            ));
        }
    }

    fn linear_detour_count(&self, edges: &[Edge]) -> i64 {
        let (incoming, outgoing) = degree_counts(edges);
        edges
            .iter()
            .filter(|edge| {
                if outgoing.get(&edge.parent).copied().unwrap_or(0) != 1 || incoming.get(&edge.child).copied().unwrap_or(0) != 1 {
                    return false;
                }
                let spans = spans_of(edge);
                spans.horizontal != 0 || spans.vertical != 1
            })
            .count() as i64
    }

    fn affected_node_intersection_count(&mut self, edges: &[Edge], focus: usize, x: i64) -> Res<i64> {
        let Some(moved_y) = self.node(focus).map(|n| n.y) else { return Ok(0) };
        let nodes: Vec<(usize, i64, i64)> = self.placed_nodes().iter().map(|(id, n)| (*id, n.x, n.y)).collect();
        let mut count = 0;
        for definition in self.definitions_by_focus.get(&focus).cloned().unwrap_or_default() {
            let Some(edge) = self.candidate_edge(&definition, focus, x, moved_y) else { continue };
            let flattened = edge_points(&edge);
            for node in &nodes {
                if node.0 == edge.parent || node.0 == edge.child {
                    continue;
                }
                self.spend("quality candidate connector-node comparison", 1)?;
                if focus_connector_polyline_intersects_rectangle(&flattened, &focus_node_rectangle((node.1, node.2), &FocusGeometry::default())) {
                    count += 1;
                }
            }
        }
        let rectangle = focus_node_rectangle((x, moved_y), &FocusGeometry::default());
        for edge in edges {
            if edge.parent == focus || edge.child == focus {
                continue;
            }
            self.spend("quality candidate node-connector comparison", 1)?;
            if focus_connector_polyline_intersects_rectangle(&edge_points(edge), &rectangle) {
                count += 1;
            }
        }
        Ok(count)
    }

    fn connector_node_intersection_summary(&mut self, edges: &[Edge], over: Override) -> Res<(i64, BTreeSet<usize>)> {
        let mut nodes: Vec<(usize, i64, i64)> = self.placed_nodes().iter().map(|(id, n)| (*id, override_x(over, *id).unwrap_or(n.x), n.y)).collect();
        nodes.sort_by(|a, b| compare_code_units(self.id(a.0), self.id(b.0)));
        let mut involved = BTreeSet::new();
        let mut count = 0;
        for edge in edges {
            let flattened = edge_points(edge);
            for node in &nodes {
                if node.0 == edge.parent || node.0 == edge.child {
                    continue;
                }
                self.spend("quality connector-node comparison", 1)?;
                if !focus_connector_polyline_intersects_rectangle(&flattened, &focus_node_rectangle((node.1, node.2), &FocusGeometry::default())) {
                    continue;
                }
                count += 1;
                involved.insert(edge.parent);
                involved.insert(edge.child);
                involved.insert(node.0);
            }
        }
        Ok((count, involved))
    }

    /// The x of a cohort's parents and members, as the quality score reads them.
    fn sibling_anchor_twice(&self, focus: &FocusNodePlan, focus_index: usize, coordinates: &[i64], parent_coordinates: &[i64]) -> i64 {
        if coordinates.len() >= 4 && coordinates[coordinates.len() - 1] - coordinates[0] > 2 * LONG_CONNECTOR_HORIZONTAL_SPAN {
            return coordinates[0] + coordinates[coordinates.len() - 1];
        }
        if parent_coordinates.len() > 1 && focus.convergence {
            return 2 * parent_coordinates.iter().sum::<i64>().div_euclid(parent_coordinates.len() as i64);
        }
        if !parent_coordinates.is_empty() {
            let middle = parent_coordinates.len() / 2;
            let anchor = if parent_coordinates.len() % 2 == 1 {
                parent_coordinates[middle]
            } else {
                (parent_coordinates[middle - 1] + parent_coordinates[middle]).div_euclid(2)
            };
            return 2 * anchor;
        }
        2 * self.lane_bases.get(self.lane_of(focus_index)).copied().unwrap_or(0)
    }

    fn sibling_quality(&self, over: Override) -> SiblingQuality {
        let mut quality = SiblingQuality {
            asymmetric_sibling_cohort_count: 0,
            maximum_sibling_deviation: 0,
            total_sibling_deviation: 0,
            off_anchor_sibling_cohort_count: 0,
            maximum_sibling_anchor_deviation: 0,
            total_sibling_anchor_deviation: 0,
            parent_focus_ids: BTreeSet::new(),
        };
        for cohort in &self.sibling_cohorts {
            let Some(&first) = cohort.first() else { continue };
            let focus = self.focuses[first];
            let mut coordinates: Vec<i64> = cohort.iter().filter_map(|&id| self.node(id).map(|n| override_x(over, id).unwrap_or(n.x))).collect();
            coordinates.sort();
            let parent_ids: Vec<usize> = prerequisite_ids(focus).iter().filter_map(|id| self.index.get(*id).copied()).collect();
            // A prerequisite that is not a focus of the plan has no node, so it adds nothing here.
            quality.parent_focus_ids.extend(parent_ids.iter().copied());
            let mut parent_coordinates: Vec<i64> = parent_ids.iter().filter_map(|&id| self.node(id).map(|n| override_x(over, id).unwrap_or(n.x))).collect();
            parent_coordinates.sort();
            let anchor_twice = self.sibling_anchor_twice(focus, first, &coordinates, &parent_coordinates);
            let (first_x, last_x) = (coordinates.first().copied().unwrap_or(0), coordinates.last().copied().unwrap_or(0));
            let internal_center_twice = first_x + last_x;
            let mut internal_deviation = 0;
            let mut anchor_deviation = 0;
            if !coordinates.is_empty() {
                for index in 0..=(coordinates.len() - 1) / 2 {
                    let pair_sum = coordinates[index] + coordinates[coordinates.len() - 1 - index];
                    internal_deviation += (pair_sum - internal_center_twice).abs();
                    anchor_deviation += (pair_sum - anchor_twice).abs();
                }
            }
            quality.total_sibling_deviation += internal_deviation;
            quality.maximum_sibling_deviation = quality.maximum_sibling_deviation.max(internal_deviation);
            if internal_deviation > 0 {
                quality.asymmetric_sibling_cohort_count += 1;
            }
            quality.total_sibling_anchor_deviation += anchor_deviation;
            quality.maximum_sibling_anchor_deviation = quality.maximum_sibling_anchor_deviation.max(anchor_deviation);
            if anchor_deviation > 0 {
                quality.off_anchor_sibling_cohort_count += 1;
            }
        }
        quality
    }

    fn connector_quality_score(
        &self,
        edges: &[Edge],
        crossing_count: i64,
        node_intersection_count: i64,
        symmetry: &SiblingQuality,
        over: Override,
    ) -> ConnectorScore {
        let spans: Vec<Spans> = edges.iter().map(spans_of).collect();
        let xs: Vec<i64> = self.placed_nodes().iter().map(|(id, n)| override_x(over, *id).unwrap_or(n.x)).collect();
        let minimum_x = xs.iter().copied().min().unwrap_or(0);
        let maximum_x = xs.iter().copied().max().unwrap_or(0);
        ConnectorScore {
            crossing_count,
            node_intersection_count,
            linear_detour_count: self.linear_detour_count(edges),
            asymmetric_sibling_cohort_count: symmetry.asymmetric_sibling_cohort_count,
            maximum_sibling_deviation: symmetry.maximum_sibling_deviation,
            total_sibling_deviation: symmetry.total_sibling_deviation,
            off_anchor_sibling_cohort_count: symmetry.off_anchor_sibling_cohort_count,
            maximum_sibling_anchor_deviation: symmetry.maximum_sibling_anchor_deviation,
            total_sibling_anchor_deviation: symmetry.total_sibling_anchor_deviation,
            long_connector_count: edges.iter().filter(|e| long_connector(e)).count() as i64,
            maximum_manhattan_span: spans.iter().map(|s| s.manhattan).max().unwrap_or(0),
            maximum_horizontal_span: spans.iter().map(|s| s.horizontal).max().unwrap_or(0),
            total_manhattan_span: spans.iter().map(|s| s.manhattan).sum(),
            total_horizontal_span: spans.iter().map(|s| s.horizontal).sum(),
            column_count: maximum_x - minimum_x + 1,
            bounding_center_offset_twice: (minimum_x + maximum_x).abs(),
        }
    }

    fn sibling_batch_conflicts(&self, cohort: &HashSet<usize>, over: &[(usize, i64)]) -> bool {
        let moved: Vec<(usize, i64, i64)> = over.iter().filter_map(|&(id, x)| self.node(id).map(|n| (id, x, n.y))).collect();
        for &(id, x, y) in &moved {
            if !self.within_lane(id, x) {
                return true;
            }
            for (other_id, other) in self.placed_nodes() {
                if cohort.contains(&other_id) || other.y != y {
                    continue;
                }
                if (other.x - x).abs() < self.node_spacing {
                    return true;
                }
            }
            for excluded in self.mutual_exclusions.get(&id).into_iter().flatten() {
                let Some(other) = self.node(*excluded) else { continue };
                let other_x = override_x(Some(over), *excluded).unwrap_or(other.x);
                if (other_x - x).abs() < self.minimum_mutual_exclusion_spacing {
                    return true;
                }
            }
        }
        let mut ordered = moved;
        ordered.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.1.cmp(&b.1)).then_with(|| compare_code_units(self.id(a.0), self.id(b.0))));
        for index in 1..ordered.len() {
            let (left, right) = (ordered[index - 1], ordered[index]);
            if left.2 == right.2 && (right.1 - left.1).abs() < self.node_spacing {
                return true;
            }
        }
        false
    }

    fn edges_with_override(edges: &[Edge], over: &[(usize, i64)]) -> Vec<Edge> {
        edges
            .iter()
            .map(|edge| {
                let mut copy = *edge;
                if let Some(x) = override_x(Some(over), edge.parent) {
                    copy.px = x;
                }
                if let Some(x) = override_x(Some(over), edge.child) {
                    copy.cx = x;
                }
                copy
            })
            .collect()
    }

    fn sibling_cohort_anchor(&self, cohort: &[usize]) -> (f64, &'static str) {
        let first = cohort.first().copied();
        let mut coordinates: Vec<i64> = cohort.iter().filter_map(|&id| self.node(id).map(|n| n.x)).collect();
        coordinates.sort();
        if coordinates.len() >= 4 && coordinates[coordinates.len() - 1] - coordinates[0] > 2 * LONG_CONNECTOR_HORIZONTAL_SPAN {
            return ((coordinates[0] + coordinates[coordinates.len() - 1]) as f64 / 2.0, "subtree_envelope");
        }
        if let Some(first) = first {
            let focus = self.focuses[first];
            let parents: Vec<(i64, i64)> =
                prerequisite_ids(focus).iter().filter_map(|id| self.index.get(*id)).filter_map(|&id| self.node(id).map(|n| (n.x, n.y))).collect();
            if !parents.is_empty() {
                let anchor = self.structural_anchor_x(focus, &parents, self.lane_of(first));
                return (anchor as f64, if parents.len() > 1 && focus.convergence { "parent_average" } else { "parent_median" });
            }
        }
        let lane = first.map_or("default", |f| self.lane_of(f));
        (self.lane_bases.get(lane).copied().unwrap_or(0) as f64, "lane_base")
    }

    fn refine_sibling_cohorts(&mut self, edges: &[Edge], initial: ConnectorScore) -> Res<ConnectorScore> {
        let mut current = initial;
        let mut evaluated_edges: Vec<Edge> = edges.to_vec();
        for _ in 0..2 {
            let mut accepted = false;
            for cohort in self.sibling_cohorts.clone() {
                if cohort.iter().any(|&id| !self.can_move_for_soft_constraint(id)) {
                    continue;
                }
                let mut nodes: Vec<(usize, i64, i64)> = cohort.iter().filter_map(|&id| self.node(id).map(|n| (id, n.x, n.y))).collect();
                nodes.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| compare_code_units(self.id(a.0), self.id(b.0))));
                if nodes.len() < 2 {
                    continue;
                }
                let (anchor_x, _) = self.sibling_cohort_anchor(&cohort);
                let current_span = nodes[nodes.len() - 1].1 - nodes[0].1;
                let spacing = self.node_spacing.max((current_span as f64 / ((nodes.len() - 1).max(1)) as f64).ceil() as i64);
                let cohort_ids: HashSet<usize> = cohort.iter().copied().collect();
                let internal_center = (nodes[0].1 + nodes[nodes.len() - 1].1) as f64 / 2.0;
                let mut best: Option<(Vec<(usize, i64)>, ConnectorScore)> = None;
                let mut centers = vec![internal_center];
                if anchor_x != internal_center {
                    centers.push(anchor_x);
                }
                for center in centers {
                    let over: Vec<(usize, i64)> = nodes
                        .iter()
                        .enumerate()
                        .map(|(index, node)| (node.0, js_round(center + (index as f64 - (nodes.len() as f64 - 1.0) / 2.0) * spacing as f64)))
                        .collect();
                    if nodes.iter().all(|node| override_x(Some(&over), node.0) == Some(node.1)) {
                        continue;
                    }
                    if self.sibling_batch_conflicts(&cohort_ids, &over) {
                        continue;
                    }
                    let candidate_edges = Self::edges_with_override(&evaluated_edges, &over);
                    let (crossing_count, _) = self.connector_crossings(&candidate_edges)?;
                    if crossing_count > current.crossing_count {
                        continue;
                    }
                    let (intersection_count, _) = self.connector_node_intersection_summary(&candidate_edges, Some(&over))?;
                    if intersection_count > current.node_intersection_count {
                        continue;
                    }
                    let symmetry = self.sibling_quality(Some(&over));
                    let score = self.connector_quality_score(&candidate_edges, crossing_count, intersection_count, &symmetry, Some(&over));
                    if !better_connector_score(&score, &current, true) {
                        continue;
                    }
                    if let Some((_, best_score)) = &best {
                        if !better_connector_score(&score, best_score, true) {
                            continue;
                        }
                    }
                    best = Some((over, score));
                }
                let Some((over, score)) = best else { continue };
                for node in &nodes {
                    let Some(x) = override_x(Some(&over), node.0) else { continue };
                    if x == node.1 {
                        continue;
                    }
                    self.decisions.push(FocusLayoutDecision {
                        focus_id: self.id(node.0).to_string(),
                        kind: "moved_to_improve_connector_quality".into(),
                        message: format!("Sibling-balance refinement moved ({}, {}) to ({}, {})", node.1, node.2, x, node.2),
                    });
                    self.move_placed_x(node.0, x);
                }
                current = score;
                evaluated_edges = Self::edges_with_override(&evaluated_edges, &over);
                accepted = true;
            }
            if !accepted {
                break;
            }
        }
        Ok(current)
    }

    #[allow(clippy::too_many_arguments)]
    fn candidate_quality_score(
        &self,
        edges: &[Edge],
        current: &ConnectorScore,
        focus: usize,
        x: i64,
        current_affected_crossings: i64,
        candidate_affected_crossings: i64,
        current_affected_node_intersections: i64,
        candidate_affected_node_intersections: i64,
    ) -> ConnectorScore {
        let incident: Vec<Edge> = edges.iter().filter(|e| e.parent == focus || e.child == focus).copied().collect();
        let non_incident: Vec<Edge> = edges.iter().filter(|e| e.parent != focus && e.child != focus).copied().collect();
        let candidate_incident: Vec<Edge> = incident
            .iter()
            .map(|edge| {
                let mut copy = *edge;
                if edge.parent == focus {
                    copy.px = x;
                }
                if edge.child == focus {
                    copy.cx = x;
                }
                copy
            })
            .collect();
        let current_spans: Vec<Spans> = incident.iter().map(spans_of).collect();
        let candidate_spans: Vec<Spans> = candidate_incident.iter().map(spans_of).collect();
        let non_incident_spans: Vec<Spans> = non_incident.iter().map(spans_of).collect();
        let other_xs: Vec<i64> = self.placed_nodes().iter().filter(|(id, _)| *id != focus).map(|(_, n)| n.x).collect();
        let minimum_x = other_xs.iter().copied().fold(x, i64::min);
        let maximum_x = other_xs.iter().copied().fold(x, i64::max);
        let symmetry = self.sibling_quality(Some(&[(focus, x)]));
        let current_long = current_spans.iter().filter(|s| long_spans(**s)).count() as i64;
        let candidate_long = candidate_incident.iter().filter(|e| long_connector(e)).count() as i64;
        let mut combined = non_incident.clone();
        combined.extend(candidate_incident.iter().copied());
        ConnectorScore {
            crossing_count: current.crossing_count - current_affected_crossings + candidate_affected_crossings,
            node_intersection_count: current.node_intersection_count - current_affected_node_intersections + candidate_affected_node_intersections,
            linear_detour_count: self.linear_detour_count(&combined),
            asymmetric_sibling_cohort_count: symmetry.asymmetric_sibling_cohort_count,
            maximum_sibling_deviation: symmetry.maximum_sibling_deviation,
            total_sibling_deviation: symmetry.total_sibling_deviation,
            off_anchor_sibling_cohort_count: symmetry.off_anchor_sibling_cohort_count,
            maximum_sibling_anchor_deviation: symmetry.maximum_sibling_anchor_deviation,
            total_sibling_anchor_deviation: symmetry.total_sibling_anchor_deviation,
            long_connector_count: current.long_connector_count - current_long + candidate_long,
            maximum_manhattan_span: non_incident_spans.iter().chain(candidate_spans.iter()).map(|s| s.manhattan).max().unwrap_or(0).max(0),
            maximum_horizontal_span: non_incident_spans.iter().chain(candidate_spans.iter()).map(|s| s.horizontal).max().unwrap_or(0).max(0),
            total_manhattan_span: current.total_manhattan_span - current_spans.iter().map(|s| s.manhattan).sum::<i64>()
                + candidate_spans.iter().map(|s| s.manhattan).sum::<i64>(),
            total_horizontal_span: current.total_horizontal_span - current_spans.iter().map(|s| s.horizontal).sum::<i64>()
                + candidate_spans.iter().map(|s| s.horizontal).sum::<i64>(),
            column_count: maximum_x - minimum_x + 1,
            bounding_center_offset_twice: (minimum_x + maximum_x).abs(),
        }
    }

    fn refine_connector_quality_within_budget(&mut self) -> Res<()> {
        let maximum_accepted_moves = if self.aggressive { 32 } else { 24 };
        let maximum_candidate_nodes = if self.aggressive { 48 } else { 32 };
        let mut edges = self.connector_edges()?;
        let (mut crossing_count, _) = self.connector_crossings(&edges)?;
        let (mut intersection_count, mut involved) = self.connector_node_intersection_summary(&edges, None)?;
        let mut symmetry = self.sibling_quality(None);
        let mut current = self.connector_quality_score(&edges, crossing_count, intersection_count, &symmetry, None);
        if self.aggressive {
            self.refine_sibling_cohorts(&edges, current)?;
            edges = self.connector_edges()?;
            crossing_count = self.connector_crossings(&edges)?.0;
            let summary = self.connector_node_intersection_summary(&edges, None)?;
            intersection_count = summary.0;
            involved = summary.1;
            symmetry = self.sibling_quality(None);
            current = self.connector_quality_score(&edges, crossing_count, intersection_count, &symmetry, None);
        }
        let mut candidate_ids: BTreeSet<usize> = involved.clone();
        let mut long_focus_ids: HashSet<usize> = HashSet::new();
        for edge in edges.iter().filter(|e| long_connector(e)) {
            candidate_ids.insert(edge.parent);
            candidate_ids.insert(edge.child);
            long_focus_ids.insert(edge.parent);
            long_focus_ids.insert(edge.child);
        }
        let sibling_focus_ids: HashSet<usize> = self.sibling_cohorts.iter().flatten().copied().collect();
        if self.aggressive {
            for cohort in &self.sibling_cohorts {
                candidate_ids.extend(cohort.iter().copied());
            }
        }
        candidate_ids.extend(symmetry.parent_focus_ids.iter().copied());
        let mut incoming: HashMap<usize, i64> = HashMap::new();
        let mut outgoing: HashMap<usize, i64> = HashMap::new();
        let mut linear_focus_ids: HashSet<usize> = HashSet::new();
        if self.aggressive {
            for edge in &edges {
                *incoming.entry(edge.child).or_insert(0) += 1;
                *outgoing.entry(edge.parent).or_insert(0) += 1;
            }
        }
        for edge in &edges {
            if outgoing.get(&edge.parent).copied().unwrap_or(0) != 1 || incoming.get(&edge.child).copied().unwrap_or(0) != 1 {
                continue;
            }
            let spans = spans_of(edge);
            if spans.horizontal == 0 && spans.vertical == 1 {
                continue;
            }
            candidate_ids.insert(edge.parent);
            candidate_ids.insert(edge.child);
            linear_focus_ids.insert(edge.parent);
            linear_focus_ids.insert(edge.child);
        }
        let degree = |ctx: &Ctx, id: usize| ctx.definitions_by_focus.get(&id).map_or(0, Vec::len) as i64;
        let priority = |id: usize| -> i64 {
            (if involved.contains(&id) { 8 } else { 0 })
                + (if long_focus_ids.contains(&id) { 4 } else { 0 })
                + (if linear_focus_ids.contains(&id) { 2 } else { 0 })
                + (if sibling_focus_ids.contains(&id) { 1 } else { 0 })
        };
        let mut ordered_candidate_ids: Vec<usize> = candidate_ids
            .iter()
            .copied()
            .filter(|&id| self.can_move_for_soft_constraint(id) && (self.aggressive || (!sibling_focus_ids.contains(&id) && degree(self, id) != 1)))
            .collect();
        // The TypeScript set iterates in insertion order and the sort is stable; every pair of
        // candidates differs in id, so the final order is total.
        ordered_candidate_ids.sort_by(|&left, &right| {
            priority(right)
                .cmp(&priority(left))
                .then_with(|| degree(self, right).cmp(&degree(self, left)))
                .then_with(|| compare_code_units(self.id(left), self.id(right)))
        });
        ordered_candidate_ids.truncate(maximum_candidate_nodes);

        for _ in 0..maximum_accepted_moves {
            let mut best: Option<(usize, i64, ConnectorScore, String)> = None;
            for &focus in &ordered_candidate_ids {
                let Some((node_x, node_y)) = self.node(focus).map(|n| (n.x, n.y)) else { continue };
                let adjacent: Vec<i64> = self
                    .definitions_by_focus
                    .get(&focus)
                    .map(Vec::as_slice)
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|definition| {
                        let other = if definition.parent == focus { definition.child } else { definition.parent };
                        self.node(other).map(|n| n.x)
                    })
                    .collect();
                let mut targets: BTreeSet<i64> = BTreeSet::new();
                for distance in 1..=4 {
                    targets.insert(node_x - distance);
                    targets.insert(node_x + distance);
                }
                if !adjacent.is_empty() {
                    let midpoint = js_round((adjacent.iter().copied().min().unwrap_or(0) + adjacent.iter().copied().max().unwrap_or(0)) as f64 / 2.0);
                    for offset in -2..=2 {
                        targets.insert(midpoint + offset);
                    }
                }
                let current_affected_crossings = self.crossing_count_for_candidate(focus, node_x, node_y, i64::MAX)?;
                let current_affected_node_intersections = self.affected_node_intersection_count(&edges, focus, node_x)?;
                for x in targets {
                    if x == node_x || !self.within_lane(focus, x) {
                        continue;
                    }
                    if self.candidate_conflicts(focus, x, node_y)?.any() {
                        continue;
                    }
                    let candidate_affected_crossings = self.crossing_count_for_candidate(focus, x, node_y, current_affected_crossings + 1)?;
                    if candidate_affected_crossings > current_affected_crossings {
                        continue;
                    }
                    let candidate_affected_node_intersections = self.affected_node_intersection_count(&edges, focus, x)?;
                    let score = self.candidate_quality_score(
                        &edges,
                        &current,
                        focus,
                        x,
                        current_affected_crossings,
                        candidate_affected_crossings,
                        current_affected_node_intersections,
                        candidate_affected_node_intersections,
                    );
                    if !better_connector_score(&score, &current, self.aggressive) {
                        continue;
                    }
                    if let Some((_, _, best_score, _)) = &best {
                        if !better_connector_score(&score, best_score, self.aggressive) {
                            continue;
                        }
                    }
                    best = Some((focus, x, score, format!("Connector-quality refinement moved ({node_x}, {node_y}) to ({x}, {node_y})")));
                }
            }
            let Some((focus, x, score, message)) = best else { return Ok(()) };
            if self.node(focus).is_none() {
                return Ok(());
            }
            self.decisions.push(FocusLayoutDecision { focus_id: self.id(focus).to_string(), kind: "moved_to_improve_connector_quality".into(), message });
            self.move_placed_x(focus, x);
            current = score;
        }
        Ok(())
    }

    fn refine_connector_quality(&mut self) -> Res<()> {
        self.sub = Some((self.work.consumed(), CONNECTOR_REFINEMENT_WORK_MAX));
        let result = self.refine_connector_quality_within_budget();
        self.sub = None;
        match result {
            Err(LayoutError::SubBudgetExhausted) => Ok(()),
            other => other,
        }
    }

    fn connector_length_diagnostics(&mut self, edges: &[Edge]) -> Res<()> {
        for edge in edges {
            self.spend("connector length diagnostic", 1)?;
            if !long_connector(edge) {
                continue;
            }
            let spans = spans_of(edge);
            let location = location_of(self.focuses[edge.child]);
            let (parent_id, child_id) = (self.id(edge.parent).to_string(), self.id(edge.child).to_string());
            self.diagnostics.push(layout_note(
                "FOCUS_LAYOUT_LONG_CONNECTOR",
                Severity::Warning,
                format!("Connector {parent_id} -> {child_id} spans {} columns and {} rows", spans.horizontal, spans.vertical),
                location,
                Some(json!({
                    "parentId": parent_id,
                    "childId": child_id,
                    "horizontalSpan": spans.horizontal,
                    "verticalSpan": spans.vertical,
                    "manhattanSpan": spans.manhattan,
                    "thresholds": {
                        "horizontalSpan": LONG_CONNECTOR_HORIZONTAL_SPAN,
                        "verticalSpan": LONG_CONNECTOR_VERTICAL_SPAN,
                        "manhattanSpan": LONG_CONNECTOR_MANHATTAN_SPAN,
                    },
                })),
            ));
        }
        Ok(())
    }

    fn fake_complexity_diagnostics(&mut self, edges: &[Edge]) {
        let (incoming, outgoing) = degree_counts(edges);
        let linear_edges: Vec<Edge> =
            edges.iter().filter(|e| outgoing.get(&e.parent).copied().unwrap_or(0) == 1 && incoming.get(&e.child).copied().unwrap_or(0) == 1).copied().collect();
        // `new Map(linearEdges.map(edge => [edge.parentId, edge]))`: the last edge of a parent wins.
        let mut next: HashMap<usize, Edge> = HashMap::new();
        for edge in &linear_edges {
            next.insert(edge.parent, *edge);
        }
        let linear_children: HashSet<usize> = linear_edges.iter().map(|e| e.child).collect();
        for edge in &linear_edges {
            let spans = spans_of(edge);
            if spans.horizontal == 0 && spans.vertical == 1 {
                continue;
            }
            let location = location_of(self.focuses[edge.child]);
            let (parent_id, child_id) = (self.id(edge.parent).to_string(), self.id(edge.child).to_string());
            self.diagnostics.push(layout_note(
                "FOCUS_LAYOUT_LINEAR_DETOUR",
                Severity::Warning,
                format!("Mechanically linear connector {parent_id} -> {child_id} uses an unnecessary visual detour"),
                location,
                Some(json!({
                    "parentId": parent_id,
                    "childId": child_id,
                    "horizontalSpan": spans.horizontal,
                    "verticalSpan": spans.vertical,
                    "expectedHorizontalSpan": 0,
                    "expectedVerticalSpan": 1,
                })),
            ));
        }
        let mut starts: Vec<Edge> = linear_edges.iter().filter(|e| !linear_children.contains(&e.parent)).copied().collect();
        starts.sort_by(|a, b| compare_code_units(self.id(a.parent), self.id(b.parent)));
        for start in starts {
            let mut chain: Vec<Edge> = Vec::new();
            let mut visited: HashSet<usize> = HashSet::new();
            let mut current = Some(start);
            while let Some(edge) = current {
                if visited.contains(&edge.parent) {
                    break;
                }
                visited.insert(edge.parent);
                chain.push(edge);
                current = next.get(&edge.child).copied();
            }
            let directions: Vec<i64> = chain.iter().map(|e| (e.cx - e.px).signum()).filter(|d| *d != 0).collect();
            if directions.len() < 2 {
                continue;
            }
            let same_direction = directions.iter().all(|d| *d == directions[0]);
            let alternating = directions.iter().enumerate().all(|(index, d)| index == 0 || *d == -directions[index - 1]);
            let code = if same_direction {
                "FOCUS_LAYOUT_STAIRCASE_CHAIN"
            } else if alternating {
                "FOCUS_LAYOUT_ZIGZAG_CHAIN"
            } else {
                continue;
            };
            let mut focus_ids = vec![self.id(chain[0].parent).to_string()];
            focus_ids.extend(chain.iter().map(|e| self.id(e.child).to_string()));
            let last = chain.last().map(|e| e.child);
            let location = last.and_then(|id| location_of(self.focuses[id]));
            self.diagnostics.push(layout_note(
                code,
                Severity::Warning,
                format!(
                    "{} geometry makes the linear chain {} look artificially complex",
                    if same_direction { "Staircase" } else { "Zigzag" },
                    focus_ids.join(" -> ")
                ),
                location,
                Some(json!({ "focusIds": focus_ids, "horizontalDirections": directions })),
            ));
        }
    }

    fn sibling_symmetry_diagnostics(&mut self) -> SymmetrySummary {
        let mut summary = SymmetrySummary {
            asymmetric_sibling_cohort_count: 0,
            total_sibling_deviation: 0,
            maximum_sibling_deviation: 0,
            off_anchor_sibling_cohort_count: 0,
            total_sibling_anchor_deviation: 0,
            maximum_sibling_anchor_deviation: 0,
        };
        for cohort in self.sibling_cohorts.clone() {
            let mut nodes: Vec<(usize, i64)> = cohort.iter().filter_map(|&id| self.node(id).map(|n| (id, n.x))).collect();
            nodes.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| compare_code_units(self.id(a.0), self.id(b.0))));
            if nodes.len() < 2 {
                continue;
            }
            let (anchor_x, anchor_kind) = self.sibling_cohort_anchor(&cohort);
            let anchor_center_twice = (2.0 * anchor_x) as i64;
            let mirror_center_twice = nodes[0].1 + nodes[nodes.len() - 1].1;
            let mut mirror_deviation = 0;
            let mut anchor_deviation = 0;
            for index in 0..=(nodes.len() - 1) / 2 {
                let pair_sum = nodes[index].1 + nodes[nodes.len() - 1 - index].1;
                mirror_deviation += (pair_sum - mirror_center_twice).abs();
                anchor_deviation += (pair_sum - anchor_center_twice).abs();
            }
            summary.total_sibling_deviation += mirror_deviation;
            summary.maximum_sibling_deviation = summary.maximum_sibling_deviation.max(mirror_deviation);
            summary.total_sibling_anchor_deviation += anchor_deviation;
            summary.maximum_sibling_anchor_deviation = summary.maximum_sibling_anchor_deviation.max(anchor_deviation);
            let location = nodes.last().and_then(|n| location_of(self.focuses[n.0]));
            let cohort_names: Vec<String> = cohort.iter().map(|&id| self.id(id).to_string()).collect();
            let xs: Vec<i64> = nodes.iter().map(|n| n.1).collect();
            if mirror_deviation > 0 {
                summary.asymmetric_sibling_cohort_count += 1;
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_SIBLING_ASYMMETRY",
                    Severity::Warning,
                    format!("Sibling cohort {} is not mirror-symmetric", cohort_names.join(", ")),
                    location.clone(),
                    Some(json!({ "focusIds": cohort_names, "xCoordinates": xs, "centerTwice": mirror_center_twice, "deviation": mirror_deviation })),
                ));
            }
            if anchor_deviation > 0 {
                summary.off_anchor_sibling_cohort_count += 1;
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_SIBLING_ANCHOR_DEVIATION",
                    Severity::Warning,
                    format!("Sibling cohort {} is offset from its structural anchor", cohort_names.join(", ")),
                    location,
                    Some(json!({
                        "focusIds": cohort_names,
                        "xCoordinates": xs,
                        "centerTwice": anchor_center_twice,
                        "anchorX": anchor_x,
                        "anchorKind": anchor_kind,
                        "deviation": anchor_deviation,
                    })),
                ));
            }
        }
        summary
    }

    fn layout_metrics(
        &self,
        edges: &[Edge],
        crossing_count: i64,
        node_intersection_count: i64,
        symmetry: &SymmetrySummary,
        spacing: &SpacingSummary,
    ) -> FocusLayoutMetrics {
        let nodes = self.placed_nodes();
        let xs: Vec<i64> = nodes.iter().map(|(_, n)| n.x).collect();
        let ys: Vec<i64> = nodes.iter().map(|(_, n)| n.y).collect();
        let minimum_x = xs.iter().copied().min().unwrap_or(0);
        let maximum_x = xs.iter().copied().max().unwrap_or(0);
        let minimum_y = ys.iter().copied().min().unwrap_or(0);
        let maximum_y = ys.iter().copied().max().unwrap_or(0);
        let spans: Vec<Spans> = edges.iter().map(spans_of).collect();
        FocusLayoutMetrics {
            bounds: LayoutBounds {
                minimum_x,
                maximum_x,
                minimum_y,
                maximum_y,
                column_span: maximum_x - minimum_x,
                row_span: maximum_y - minimum_y,
                column_count: if nodes.is_empty() { 0 } else { maximum_x - minimum_x + 1 },
                row_count: if nodes.is_empty() { 0 } else { maximum_y - minimum_y + 1 },
            },
            connectors: LayoutConnectorMetrics {
                count: edges.len() as i64,
                crossing_count,
                node_intersection_count,
                long_connector_count: edges.iter().filter(|e| long_connector(e)).count() as i64,
                total_horizontal_span: spans.iter().map(|s| s.horizontal).sum(),
                maximum_horizontal_span: spans.iter().map(|s| s.horizontal).max().unwrap_or(0),
                total_vertical_span: spans.iter().map(|s| s.vertical).sum(),
                maximum_vertical_span: spans.iter().map(|s| s.vertical).max().unwrap_or(0),
                total_manhattan_span: spans.iter().map(|s| s.manhattan).sum(),
                maximum_manhattan_span: spans.iter().map(|s| s.manhattan).max().unwrap_or(0),
            },
            symmetry: LayoutSymmetryMetrics {
                sibling_cohort_count: self.sibling_cohorts.len() as i64,
                asymmetric_sibling_cohort_count: symmetry.asymmetric_sibling_cohort_count,
                total_sibling_deviation: symmetry.total_sibling_deviation,
                maximum_sibling_deviation: symmetry.maximum_sibling_deviation,
                off_anchor_sibling_cohort_count: symmetry.off_anchor_sibling_cohort_count,
                total_sibling_anchor_deviation: symmetry.total_sibling_anchor_deviation,
                maximum_sibling_anchor_deviation: symmetry.maximum_sibling_anchor_deviation,
                bounding_center_offset_twice: (minimum_x + maximum_x).abs(),
            },
            spacing: LayoutSpacingMetrics {
                required_same_row_spacing: self.node_spacing,
                same_row_pair_count: spacing.same_row_pair_count,
                too_close_same_row_pair_count: spacing.too_close_same_row_pair_count,
                minimum_same_row_spacing: spacing.minimum_same_row_spacing,
            },
        }
    }

    fn parent_order_diagnostics(&mut self) -> Res<()> {
        for focus_index in 0..self.focuses.len() {
            let focus = self.focuses[focus_index];
            let Some(child_y) = self.node(focus_index).map(|n| n.y) else { continue };
            for parent_id in prerequisite_ids(focus) {
                self.spend("parent-order comparison", 1)?;
                let Some(parent_y) = self.index.get(parent_id).and_then(|&i| self.node(i)).map(|n| n.y) else { continue };
                if parent_y < child_y {
                    continue;
                }
                self.diagnostics.push(layout_note(
                    "FOCUS_LAYOUT_PARENT_NOT_ABOVE",
                    Severity::Error,
                    format!("Prerequisite {parent_id} is not above {}", focus.id),
                    location_of(focus),
                    Some(json!({ "parentId": parent_id, "childId": focus.id, "parentY": parent_y, "childY": child_y })),
                ));
            }
        }
        Ok(())
    }

    fn lane_bounds_diagnostics(&mut self) -> Res<()> {
        for (id, node) in self.placed_nodes().iter().map(|(id, n)| (*id, (*n).clone())).collect::<Vec<_>>() {
            self.spend("lane-bounds diagnostic", 1)?;
            let bounds = self.bounds_for(id);
            if node.x as f64 >= bounds.minimum && node.x as f64 <= bounds.maximum {
                continue;
            }
            let mut details = Map::new();
            details.insert("focusId".into(), json!(self.id(id)));
            details.insert("laneId".into(), json!(node.lane));
            details.insert("x".into(), json!(node.x));
            if bounds.minimum.is_finite() {
                details.insert("minimumX".into(), json!(bounds.minimum as i64));
            }
            if bounds.maximum.is_finite() {
                details.insert("maximumX".into(), json!(bounds.maximum as i64));
            }
            details.insert("preserved".into(), json!(node.preserved));
            let location = location_of(self.focuses[id]);
            self.diagnostics.push(layout_note(
                "FOCUS_LAYOUT_LANE_BOUNDS_VIOLATION",
                Severity::Error,
                format!(
                    "Focus {} is at x {}, outside lane {} bounds {} through {}",
                    self.id(id),
                    node.x,
                    node.lane,
                    js_bound(bounds.minimum),
                    js_bound(bounds.maximum)
                ),
                location,
                Some(Value::Object(details)),
            ));
        }
        Ok(())
    }
}

fn js_bound(value: f64) -> String {
    if value == f64::INFINITY {
        "Infinity".into()
    } else if value == f64::NEG_INFINITY {
        "-Infinity".into()
    } else {
        format!("{}", value as i64)
    }
}

fn degree_counts(edges: &[Edge]) -> (HashMap<usize, i64>, HashMap<usize, i64>) {
    let mut incoming = HashMap::new();
    let mut outgoing = HashMap::new();
    for edge in edges {
        *incoming.entry(edge.child).or_insert(0) += 1;
        *outgoing.entry(edge.parent).or_insert(0) += 1;
    }
    (incoming, outgoing)
}

fn layout_result_error(error: LayoutError) -> ServiceError {
    match error {
        LayoutError::Service(error) => error,
        // The sub-budget is always caught where it is installed.
        LayoutError::SubBudgetExhausted => {
            ServiceError::new("FOCUS_LAYOUT_WORK_BUDGET_BLOCKED", "Focus layout exceeds the fixed placement and comparison work ceiling")
        }
    }
}

/// `layoutFocusTree`: runs the deterministic layout of one plan with a fresh work budget.
pub fn layout_focus_tree(plan: &FocusTreePlan, options: &FocusLayoutOptions) -> Result<FocusLayoutResult, ServiceError> {
    let mut budget = FocusLayoutWorkBudget::new();
    layout_focus_tree_with_budget(plan, options, &mut budget)
}

/// `layoutFocusTree` with a work budget shared by several runs (`options.workBudget`).
pub fn layout_focus_tree_with_budget(
    plan: &FocusTreePlan,
    options: &FocusLayoutOptions,
    budget: &mut FocusLayoutWorkBudget,
) -> Result<FocusLayoutResult, ServiceError> {
    if plan.focuses.len() > FOCUS_GRAPH_MAX_NODES {
        return Err(ServiceError::new("FOCUS_LAYOUT_NODE_BUDGET_BLOCKED", "Focus layout exceeds the fixed node ceiling")
            .with_details(json!({ "nodes": plan.focuses.len(), "maximumNodes": FOCUS_GRAPH_MAX_NODES })));
    }
    let mut edge_count = 0usize;
    for focus in &plan.focuses {
        for group in &focus.prerequisites.groups {
            if group.focus_ids.len() > FOCUS_GRAPH_MAX_EDGES - edge_count {
                return Err(ServiceError::new("FOCUS_LAYOUT_EDGE_BUDGET_BLOCKED", "Focus layout exceeds the fixed graph edge ceiling")
                    .with_details(json!({ "edges": edge_count + group.focus_ids.len(), "maximumEdges": FOCUS_GRAPH_MAX_EDGES })));
            }
            edge_count += group.focus_ids.len();
        }
        let additional = focus.mutually_exclusive.len() + usize::from(matches!(focus.position, FocusPosition::Relative { .. }));
        if additional > FOCUS_GRAPH_MAX_EDGES - edge_count {
            return Err(ServiceError::new("FOCUS_LAYOUT_EDGE_BUDGET_BLOCKED", "Focus layout exceeds the fixed graph edge ceiling")
                .with_details(json!({ "edges": edge_count + additional, "maximumEdges": FOCUS_GRAPH_MAX_EDGES })));
        }
        edge_count += additional;
    }
    let mut diagnostics = DiagnosticCollector::new(
        FOCUS_DIAGNOSTIC_MAX,
        "FOCUS_LAYOUT_DIAGNOSTICS_TRUNCATED",
        Category::Layout,
        "Focus layout diagnostics exceeded the fixed global result ceiling",
    );
    let mut focuses: Vec<&FocusNodePlan> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for focus in &plan.focuses {
        if index.contains_key(&focus.id) {
            diagnostics.push(layout_note(
                "FOCUS_LAYOUT_DUPLICATE_ID",
                Severity::Error,
                format!("Cannot lay out duplicate focus ID {}", focus.id),
                location_of(focus),
                None,
            ));
            continue;
        }
        index.insert(focus.id.clone(), focuses.len());
        focuses.push(focus);
    }
    let lane_ids: Vec<String> = focuses.iter().map(|focus| focus_lane_id(plan, focus)).collect();
    let discovered: Vec<String> = lane_ids.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    let mut discovered_sorted = discovered;
    discovered_sorted.sort_by(|a, b| compare_code_units(a, b));
    let node_spacing = options.node_spacing.unwrap_or(DEFAULT_NODE_SPACING);
    let (sibling_offsets, sibling_cohorts) = automatic_sibling_layout(plan, &focuses, &lane_ids, node_spacing);

    // Connector definitions, keys in order of the plan's focuses and prerequisites.
    let mut definitions: Vec<Definition> = Vec::new();
    let mut definitions_by_focus: HashMap<usize, Vec<Definition>> = HashMap::new();
    for (child, focus) in focuses.iter().enumerate() {
        for parent_id in prerequisite_ids(focus) {
            let Some(&parent) = index.get(parent_id) else { continue };
            let definition = Definition { key: definitions.len(), parent, child };
            definitions.push(definition);
            let mut ends = vec![parent];
            if child != parent {
                ends.push(child);
            }
            for end in ends {
                definitions_by_focus.entry(end).or_default().push(definition);
            }
        }
    }
    let mut mutual_exclusions: HashMap<usize, BTreeSet<usize>> = HashMap::new();
    for (focus_index, focus) in focuses.iter().enumerate() {
        for other_id in &focus.mutually_exclusive {
            // An id the plan does not define has no node; it stays out of the map of indices.
            let Some(&other) = index.get(other_id) else { continue };
            mutual_exclusions.entry(focus_index).or_default().insert(other);
            mutual_exclusions.entry(other).or_default().insert(focus_index);
        }
    }
    let previous: HashMap<usize, FocusLayoutNode> = options
        .previous
        .as_ref()
        .map(|previous| previous.nodes.iter().filter_map(|node| index.get(&node.id).map(|&i| (i, node.clone()))).collect())
        .unwrap_or_default();
    let lane_bounds = compute_lane_bounds(plan)?;
    let count = focuses.len();
    let mut ctx = Ctx {
        focuses,
        index,
        previous,
        placed: vec![None; count],
        placed_order: Vec::new(),
        occupied: HashMap::new(),
        occupied_rows: HashMap::new(),
        definitions_by_focus,
        definitions,
        placed_connectors: Vec::new(),
        mutual_exclusions,
        lane_bases: compute_lane_bases(plan, &discovered_sorted, options.lane_spacing.unwrap_or(DEFAULT_LANE_SPACING)),
        lane_bounds,
        lane_ids,
        sibling_offsets,
        sibling_cohorts,
        node_spacing,
        minimum_mutual_exclusion_spacing: node_spacing,
        aggressive: options.aggressive_aesthetic_repair,
        decisions: Vec::new(),
        diagnostics,
        plan_lane_order: HashMap::new(),
        work: budget,
        sub: None,
    };
    let _ = &ctx.plan_lane_order;
    run_layout(plan, &mut ctx).map_err(layout_result_error)
}

fn run_layout(plan: &FocusTreePlan, ctx: &mut Ctx) -> Res<FocusLayoutResult> {
    let mut ordered: Vec<usize> = (0..ctx.focuses.len()).collect();
    let priority = |ctx: &Ctx, focus: usize| -> i32 {
        match ctx.focuses[focus].position {
            FocusPosition::Fixed { .. } => 0,
            FocusPosition::Relative { .. } => 1,
            FocusPosition::Auto { .. } => {
                if ctx.previous.contains_key(&focus) {
                    2
                } else {
                    3
                }
            }
        }
    };
    ordered.sort_by(|&left, &right| priority(ctx, left).cmp(&priority(ctx, right)).then_with(|| compare_code_units(ctx.id(left), ctx.id(right))));
    for focus in ordered {
        ctx.place_focus(focus, &[])?;
    }
    ctx.repair_connector_crossings()?;
    ctx.refine_connector_quality()?;
    ctx.center_fully_automatic_layout();
    ctx.parent_order_diagnostics()?;
    ctx.lane_bounds_diagnostics()?;
    ctx.visible_overlap_diagnostics()?;
    let spacing = ctx.same_row_spacing_diagnostics()?;
    ctx.mutual_exclusion_spacing_diagnostics()?;
    let edges = ctx.connector_edges()?;
    let (crossing_count, samples) = ctx.connector_crossings(&edges)?;
    let node_intersection_count = ctx.connector_node_intersection_diagnostics(&edges)?;
    ctx.connector_crossing_diagnostics(&samples);
    ctx.connector_length_diagnostics(&edges)?;
    ctx.fake_complexity_diagnostics(&edges);
    let symmetry = ctx.sibling_symmetry_diagnostics();
    let mut nodes: Vec<FocusLayoutNode> = ctx
        .placed_nodes()
        .iter()
        .map(|(id, node)| FocusLayoutNode {
            id: ctx.id(*id).to_string(),
            x: node.x,
            y: node.y,
            lane_id: node.lane.clone(),
            preserved: node.preserved,
            source_mode: node.source_mode.to_string(),
        })
        .collect();
    nodes.sort_by(|a, b| compare_code_units(&a.id, &b.id));
    let mut decisions = ctx.decisions.clone();
    decisions.sort_by(|a, b| compare_code_units(&a.focus_id, &b.focus_id));
    let mut diagnostics = ctx.diagnostics.values();
    sort_diagnostics(&mut diagnostics);
    let mut measurements: Vec<ConnectorMeasurement> = edges
        .iter()
        .map(|edge| {
            let spans = spans_of(edge);
            ConnectorMeasurement {
                parent_id: ctx.id(edge.parent).to_string(),
                child_id: ctx.id(edge.child).to_string(),
                horizontal_span: spans.horizontal,
                vertical_span: spans.vertical,
                manhattan_span: spans.manhattan,
                long: long_spans(spans),
            }
        })
        .collect();
    measurements.sort_by(|a, b| compare_code_units(&a.parent_id, &b.parent_id).then_with(|| compare_code_units(&a.child_id, &b.child_id)));
    let layout_hash = hash_canonical(&Value::Array(nodes.iter().map(|n| json!({ "id": n.id, "laneId": n.lane_id, "x": n.x, "y": n.y })).collect()));
    Ok(FocusLayoutResult {
        tree_id: plan.id.clone(),
        nodes,
        decisions,
        diagnostics,
        metrics: Some(ctx.layout_metrics(&edges, crossing_count, node_intersection_count, &symmetry, &spacing)),
        connector_measurements: Some(measurements),
        layout_hash,
    })
}
