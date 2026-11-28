//! The shared scenario model of the condition evaluator and its callers.
//!
//! Ported from `src/hoi4_agent_tools/probability/model.ts` (`ProbabilityScenario`, scope and
//! provenance types) and `src/hoi4_agent_tools/core/condition-model.ts` (`ConditionScenario`,
//! `ConditionScopeBinding`, `ConditionProvenance`, `ConditionUnresolved`), commit `a21e67d8`.
//! Every wire type serialises with the TypeScript field names and omits an absent optional field.
//! Insertion order of a TypeScript `Record` is kept with [`Map`].

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use hoi4_engine::symbol_index::reader::Document;

use crate::pos::Positions;

/// A TypeScript `Record<string, V>`: keys keep their insertion order.
pub type Map<V> = IndexMap<String, V>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriState {
    True,
    False,
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScenarioScalar {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScenarioValue {
    List(Vec<ScenarioScalar>),
    Scalar(ScenarioScalar),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeType {
    Country,
    State,
    Character,
    UnitLeader,
    Operative,
    StrategicRegion,
    Province,
    Unknown,
}

/// A scope binding's weight: a number or the text of an expression.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NumberOrText {
    Number(f64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeBinding {
    pub id: String,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub scope_type: Option<ScopeType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    pub state: Map<ScenarioValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_targets: Option<Map<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<NumberOrText>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopePoolFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_clausewitz: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripted_trigger: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolSelection {
    Enumeration,
    Uniform,
    ProportionalCategorical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopePool {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_as: Option<String>,
    pub selection: PoolSelection,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<ScopePoolFilter>,
    pub candidates: Vec<ScopeBinding>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Distribution {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stddev: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<ScenarioScalar>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probabilities: Option<Vec<f64>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UncertainInput {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<Vec<ScenarioScalar>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distribution: Option<Distribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Correlation {
    pub left: String,
    pub right: String,
    pub coefficient: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleEntry {
    pub at_day: f64,
    pub set: Map<ScenarioValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_flags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_flags: Option<Vec<String>>,
}

/// `ProbabilityScenario` (which extends the shared `ConditionScenario`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scenario {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prevalence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls: Option<Map<String>>,
    pub state: Map<ScenarioValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_flags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_targets: Option<Map<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Map<ScopeBinding>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_pools: Option<Vec<ScopePool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_overrides: Option<Map<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertain_inputs: Option<Vec<UncertainInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlations: Option<Vec<Correlation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Vec<ScheduleEntry>>,
    /// Legacy probability scenarios declare a closed flag catalog by default (`ConditionScenario`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_flags: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provenance {
    pub path: String,
    pub root_kind: String,
    pub load_order: u64,
    pub source_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ast_path: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_chain: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unresolved {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<Value>>,
}

/// One parsed source file: the scanned file's identity, its decoded text, positions and AST. The
/// whole set of documents of a request is built first and lives as long as its candidates.
pub struct SourceDocument<'a> {
    pub path: &'a str,
    pub root_kind: String,
    pub load_order: u64,
    pub sha256: &'a str,
    pub positions: Positions<'a>,
    pub document: Document<'a>,
    /// The paths of the document's nodes, built on first use by `ast_path_for`.
    pub ast_index: std::sync::OnceLock<crate::condition::AstPathIndex>,
}
