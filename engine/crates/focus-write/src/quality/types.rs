//! Shared types of the focus layout quality rubric. Everything under `quality` is pure: it reads
//! resolved grid coordinates and prerequisite links and never touches source files.
//!
//! Ported from `src/hoi4_agent_tools/focus/quality/types.ts`.

use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub struct QualityNode {
    pub id: String,
    pub x: i64,
    pub y: i64,
}

/// One drawn prerequisite link. `or` marks a member of a multi-focus prerequisite block.
#[derive(Clone, Debug, PartialEq)]
pub struct QualityEdge {
    pub parent: String,
    pub child: String,
    pub group: usize,
    pub or: bool,
}

pub struct QualityGraph {
    /// Sorted by id.
    pub nodes: Vec<QualityNode>,
    pub position: HashMap<String, (i64, i64)>,
    /// Only links whose two ends are both placed, sorted by child, group and parent.
    pub edges: Vec<QualityEdge>,
    /// Unique neighbours, sorted.
    pub parents: HashMap<String, Vec<String>>,
    pub children: HashMap<String, Vec<String>>,
    pub exclusions: Vec<(String, String)>,
    /// Focuses whose game position is shifted by an `offset` block the tool cannot evaluate.
    pub offset_dependent: HashSet<String>,
    /// Focuses that are only visible when a condition holds.
    pub conditional: HashSet<String>,
    /// Declared branch id, or a derived one. Empty string: shared or trunk.
    pub branch_of: HashMap<String, String>,
    pub branches_declared: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityBundle {
    pub parents: Vec<String>,
    pub children: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualityRegion {
    pub minimum_x: i64,
    pub maximum_x: i64,
    pub minimum_y: i64,
    pub maximum_y: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DuplicateCoordinate {
    pub x: i64,
    pub y: i64,
    pub focus_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParentNotAbove {
    pub parent_id: String,
    pub child_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OverlapLocator {
    pub left_id: String,
    pub right_id: String,
    pub y: i64,
    pub distance: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StemLocator {
    pub parent_id: String,
    pub child_id: String,
    pub focus_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PairLocator {
    pub first_parent_id: String,
    pub first_child_id: String,
    pub second_parent_id: String,
    pub second_child_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DetourLocator {
    pub parent_id: String,
    pub child_id: String,
    pub dx: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OffCenterCohort {
    pub parent_id: String,
    pub child_ids: Vec<String>,
    pub offset: f64,
    pub centre: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MixedRowCohort {
    pub parent_id: String,
    pub child_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InterleavedPair {
    pub parent_id: String,
    pub first_child_id: String,
    pub second_child_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SlackChild {
    pub child_id: String,
    pub slack: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConvergingChoice {
    pub choice_ids: Vec<String>,
    pub convergence_id: String,
    pub rows: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowCentroids {
    pub minimum_row: i64,
    pub maximum_row: i64,
    pub minimum_mean: f64,
    pub maximum_mean: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sides {
    pub left: usize,
    pub right: usize,
    pub centre: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QualityLocators {
    pub duplicate_coordinates: Vec<DuplicateCoordinate>,
    pub parent_not_above: Vec<ParentNotAbove>,
    pub overlaps: Vec<OverlapLocator>,
    pub stems_through_plaques: Vec<StemLocator>,
    pub crossings: Vec<PairLocator>,
    pub merged_bars: Vec<PairLocator>,
    pub detours: Vec<DetourLocator>,
    pub off_center_cohorts: Vec<OffCenterCohort>,
    pub mixed_row_cohorts: Vec<MixedRowCohort>,
    pub interleaved_pairs: Vec<InterleavedPair>,
    pub slack_children: Vec<SlackChild>,
    pub empty_rectangle: Option<QualityRegion>,
    pub longest_chain: Vec<String>,
    pub converging_choices: Vec<ConvergingChoice>,
    pub row_centroids: Option<RowCentroids>,
    pub sides: Sides,
    pub bundles: Vec<QualityBundle>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualityCounts {
    pub duplicate_coordinates: i64,
    pub parent_not_above: i64,
    pub overlaps: i64,
    pub stems_through_plaques: i64,
    pub crossings: i64,
    pub merged_bars: i64,
    pub detours: i64,
    pub leaves: i64,
    pub cohorts: i64,
    pub bundle_edges: i64,
    pub exclusive_sets: i64,
}

/// Raw values of every metric. A key that is absent was not evaluated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QualityMeasurement {
    pub node_count: usize,
    pub edge_count: usize,
    pub width: i64,
    pub rows: i64,
    pub values: BTreeMap<String, f64>,
    pub counts: QualityCounts,
    pub locators: QualityLocators,
    pub not_evaluated: Vec<String>,
}
