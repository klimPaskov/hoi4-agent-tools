//! The focus plan model and the layout result types.
//!
//! Ported from `src/hoi4_agent_tools/focus/model.ts`. Field names and the JSON shape are the
//! TypeScript ones (camel case, an absent optional field is omitted), because plans travel to
//! agents and into artifacts unchanged. Canonical JSON sorts keys, so the order of the fields
//! below never changes a hash.

use hoi4_core::canonical::hash_canonical;
use hoi4_core::diagnostics::{Diagnostic, SourceLocation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FOCUS_PLAN_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawClausewitzBlock {
    pub text: String,
    pub referenced_focus_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RawEntryKind {
    Assignment,
    Scalar,
    Block,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawPassthroughEntry {
    pub kind: RawEntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub order: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusPrerequisiteGroup {
    /// Always `or`: a Clausewitz prerequisite block is an OR group.
    pub operator: String,
    pub focus_ids: Vec<String>,
    pub raw_passthrough: Vec<RawPassthroughEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FocusPrerequisites {
    /// Always `and`: separate prerequisite blocks are combined as AND.
    pub operator: String,
    pub groups: Vec<FocusPrerequisiteGroup>,
}

impl Default for FocusPrerequisites {
    fn default() -> Self {
        Self { operator: "and".into(), groups: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum FocusPosition {
    Fixed {
        x: i64,
        y: i64,
        pinned: bool,
    },
    #[serde(rename_all = "camelCase")]
    Relative {
        x: i64,
        y: i64,
        relative_to: String,
        pinned: bool,
    },
    #[serde(rename_all = "camelCase")]
    Auto {
        pinned: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferred_x: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferred_y: Option<i64>,
    },
}

impl FocusPosition {
    pub fn mode(&self) -> &'static str {
        match self {
            FocusPosition::Fixed { .. } => "fixed",
            FocusPosition::Relative { .. } => "relative",
            FocusPosition::Auto { .. } => "auto",
        }
    }

    pub fn pinned(&self) -> bool {
        match self {
            FocusPosition::Fixed { pinned, .. } | FocusPosition::Relative { pinned, .. } => *pinned,
            FocusPosition::Auto { .. } => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusVisibility {
    Normal,
    Hidden,
    Crisis,
    Conditional,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusReveal {
    /// `allow_branch`, `event`, `decision`, `scripted_trigger` or `manual`.
    pub kind: String,
    pub references: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<RawClausewitzBlock>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusRouteLock {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// `all` or `any`.
    pub mode: String,
    pub required_focus_ids: Vec<String>,
    pub excluded_focus_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_impossible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum FocusIcon {
    #[serde(rename_all = "camelCase")]
    Static {
        sprite: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_location: Option<SourceLocation>,
    },
    #[serde(rename_all = "camelCase")]
    Dynamic {
        sprite: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<RawClausewitzBlock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_location: Option<SourceLocation>,
    },
}

impl FocusIcon {
    pub fn sprite(&self) -> &str {
        match self {
            FocusIcon::Static { sprite, .. } | FocusIcon::Dynamic { sprite, .. } => sprite,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusReferenceLink {
    /// `decision`, `decision_category`, `event`, `idea`, `leader`, `formable` or `helper`.
    pub kind: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusLocalisation {
    pub title_key: String,
    pub description_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusAiMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<RawClausewitzBlock>,
    pub major_route: bool,
    pub strategy_ids: Vec<String>,
}

/// A focus cost: a number or a file constant such as `@focus_cost_standard`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FocusCost {
    Number(f64),
    Constant(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusNodePlan {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    pub prerequisites: FocusPrerequisites,
    pub mutually_exclusive: Vec<String>,
    pub route_locks: Vec<FocusRouteLock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<RawClausewitzBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<RawClausewitzBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_branch: Option<RawClausewitzBlock>,
    pub position: FocusPosition,
    pub visibility: FocusVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reveal: Option<FocusReveal>,
    pub convergence: bool,
    pub shared_support: bool,
    pub icons: Vec<FocusIcon>,
    pub localisation: FocusLocalisation,
    pub ai: FocusAiMetadata,
    pub filters: Vec<String>,
    pub links: Vec<FocusReferenceLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<FocusCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_reward: Option<RawClausewitzBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payoff: Option<String>,
    /// `capstone`, `convergence`, `failure`, `route_lock`, `formable` or `side_payoff`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_kind: Option<String>,
    pub raw_passthrough: Vec<RawPassthroughEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusBranchGroup {
    pub id: String,
    pub label: String,
    pub family: String,
    pub focus_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    pub major: bool,
    pub hidden: bool,
    pub crisis: bool,
    pub conditional: bool,
    pub ai_strategy_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusLaneGroup {
    pub id: String,
    pub label: String,
    pub order: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_x: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_x: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusCountryAssignment {
    pub raw: RawClausewitzBlock,
    pub country_tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusRuntimeAssignment {
    pub replaces_existing_country_tree: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_created_guard: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinuousFocusDefinition {
    pub id: String,
    pub icons: Vec<FocusIcon>,
    pub localisation: FocusLocalisation,
    pub raw_passthrough: Vec<RawPassthroughEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridPoint {
    pub x: i64,
    pub y: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusPlanProvenance {
    pub source_path: String,
    pub source_hash: String,
    pub imported_plan_hash: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinuousFocusPalettePlan {
    pub schema_version: u32,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_assignment: Option<FocusCountryAssignment>,
    pub default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_on_civil_war: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<GridPoint>,
    pub focuses: Vec<ContinuousFocusDefinition>,
    pub raw_passthrough: Vec<RawPassthroughEntry>,
    pub provenance: FocusPlanProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusTreePlan {
    pub schema_version: u32,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_assignment: Option<FocusCountryAssignment>,
    pub default: bool,
    pub branch_groups: Vec<FocusBranchGroup>,
    pub lane_groups: Vec<FocusLaneGroup>,
    pub entry_focus_ids: Vec<String>,
    pub focuses: Vec<FocusNodePlan>,
    pub shared_focus_ids: Vec<String>,
    pub continuous_focus_palette_ids: Vec<String>,
    pub continuous_focus_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous_focus_position: Option<GridPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_show_position: Option<RawClausewitzBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_assignment: Option<FocusRuntimeAssignment>,
    pub raw_passthrough: Vec<RawPassthroughEntry>,
    pub provenance: FocusPlanProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusGeneratedSourceMapping {
    pub focus_id: String,
    pub generated_location: SourceLocation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_node_location: Option<SourceLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusGeneratedSourceMap {
    pub schema_version: u32,
    pub tree_id: String,
    pub generated_path: String,
    pub generated_sha256: String,
    pub mappings: Vec<FocusGeneratedSourceMapping>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusImportResult {
    pub plans: Vec<FocusTreePlan>,
    pub continuous_focus_palettes: Vec<ContinuousFocusPalettePlan>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusLayoutNode {
    pub id: String,
    pub x: i64,
    pub y: i64,
    pub lane_id: String,
    pub preserved: bool,
    /// `fixed`, `relative` or `auto`.
    pub source_mode: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusLayoutDecision {
    pub focus_id: String,
    /// `preserved`, `relative`, `placed`, `moved_for_collision` and the other moves.
    pub kind: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutBounds {
    pub minimum_x: i64,
    pub maximum_x: i64,
    pub minimum_y: i64,
    pub maximum_y: i64,
    pub column_span: i64,
    pub row_span: i64,
    pub column_count: i64,
    pub row_count: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutConnectorMetrics {
    pub count: i64,
    pub crossing_count: i64,
    pub node_intersection_count: i64,
    pub long_connector_count: i64,
    pub total_horizontal_span: i64,
    pub maximum_horizontal_span: i64,
    pub total_vertical_span: i64,
    pub maximum_vertical_span: i64,
    pub total_manhattan_span: i64,
    pub maximum_manhattan_span: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutSymmetryMetrics {
    pub sibling_cohort_count: i64,
    pub asymmetric_sibling_cohort_count: i64,
    pub total_sibling_deviation: i64,
    pub maximum_sibling_deviation: i64,
    pub off_anchor_sibling_cohort_count: i64,
    pub total_sibling_anchor_deviation: i64,
    pub maximum_sibling_anchor_deviation: i64,
    pub bounding_center_offset_twice: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutSpacingMetrics {
    pub required_same_row_spacing: i64,
    pub same_row_pair_count: i64,
    pub too_close_same_row_pair_count: i64,
    pub minimum_same_row_spacing: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FocusLayoutMetrics {
    pub bounds: LayoutBounds,
    pub connectors: LayoutConnectorMetrics,
    pub symmetry: LayoutSymmetryMetrics,
    pub spacing: LayoutSpacingMetrics,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorMeasurement {
    pub parent_id: String,
    pub child_id: String,
    pub horizontal_span: i64,
    pub vertical_span: i64,
    pub manhattan_span: i64,
    pub long: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusLayoutResult {
    pub tree_id: String,
    pub nodes: Vec<FocusLayoutNode>,
    pub decisions: Vec<FocusLayoutDecision>,
    pub diagnostics: Vec<Diagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<FocusLayoutMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_measurements: Option<Vec<ConnectorMeasurement>>,
    pub layout_hash: String,
}

/// The options of one deterministic layout run (`FocusLayoutOptions`).
#[derive(Clone, Debug, Default)]
pub struct FocusLayoutOptions {
    pub previous: Option<FocusLayoutResult>,
    pub lane_spacing: Option<i64>,
    pub node_spacing: Option<i64>,
    pub aggressive_aesthetic_repair: bool,
}

fn without_transient_fields(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(without_transient_fields).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| key.as_str() != "provenance" && key.as_str() != "sourceLocation")
                .map(|(key, child)| (key.clone(), without_transient_fields(child)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `focusPlanHash`: the canonical hash of a plan without its provenance and source locations.
pub fn focus_plan_hash<T: Serialize>(plan: &T) -> String {
    let value = serde_json::to_value(plan).expect("a plan serializes");
    hash_canonical(&without_transient_fields(&value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn positions_round_trip_in_the_typescript_shape() {
        let fixed: FocusPosition = serde_json::from_value(json!({ "mode": "fixed", "x": 2, "y": 1, "pinned": true })).unwrap();
        assert_eq!(fixed, FocusPosition::Fixed { x: 2, y: 1, pinned: true });
        let relative = FocusPosition::Relative { x: 1, y: 2, relative_to: "A".into(), pinned: false };
        assert_eq!(serde_json::to_value(&relative).unwrap(), json!({ "mode": "relative", "x": 1, "y": 2, "relativeTo": "A", "pinned": false }));
        let auto = FocusPosition::Auto { pinned: false, preferred_x: None, preferred_y: Some(3) };
        assert_eq!(serde_json::to_value(&auto).unwrap(), json!({ "mode": "auto", "pinned": false, "preferredY": 3 }));
    }

    #[test]
    fn the_plan_hash_ignores_provenance_and_locations() {
        let left = json!({ "id": "t", "provenance": { "sourceHash": "a" }, "focuses": [{ "id": "f", "sourceLocation": { "x": 1 } }] });
        let right = json!({ "id": "t", "provenance": { "sourceHash": "b" }, "focuses": [{ "id": "f" }] });
        assert_eq!(focus_plan_hash(&left), focus_plan_hash(&right));
        assert_ne!(focus_plan_hash(&left), focus_plan_hash(&json!({ "id": "u" })));
    }
}
