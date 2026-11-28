//! Sweep, simulation, sequence and comparison summaries and the custom weighted-pool manifest.
//!
//! Ported from `src/hoi4_agent_tools/probability/model.ts` (types only), commit `a21e67d8`.
//! Re-exported from `model`.

use serde::{Deserialize, Serialize};

use crate::model::{LowHigh, Map, NumberOrText, SamplingMethod, ScenarioScalar, TimingQuantileIntervals, TimingQuantiles, TriState};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepPointCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_probability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepPoint {
    pub scenario_id: String,
    pub path: String,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Map<f64>>,
    pub candidates: Vec<SweepPointCandidate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankReversal {
    pub scenario_id: String,
    pub path: String,
    pub between: (f64, f64),
    pub before_leader: String,
    pub after_leader: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalElasticity {
    pub scenario_id: String,
    pub path: String,
    pub candidate_id: String,
    pub metric: String,
    pub between: (f64, f64),
    pub slope: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elasticity: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InteractionCell {
    pub left: (f64, f64),
    pub right: (f64, f64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairwiseInteraction {
    pub scenario_id: String,
    pub paths: (String, String),
    pub candidate_id: String,
    pub metric: String,
    pub cell: InteractionCell,
    pub mixed_difference: f64,
    pub mixed_difference_per_unit: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepResultBody {
    pub points: Vec<SweepPoint>,
    pub rank_reversals: Vec<RankReversal>,
    pub breakpoints: Vec<SweepPoint>,
    pub local_elasticities: Vec<LocalElasticity>,
    pub pairwise_interactions: Vec<PairwiseInteraction>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationConvergence {
    pub first_half_samples: f64,
    pub second_half_samples: f64,
    pub maximum_frequency_delta: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalImportance {
    pub path: String,
    pub candidate_id: String,
    pub metric: String,
    pub score: f64,
    pub method: String,
    pub observations: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_interval: Option<LowHigh>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_selections: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_mean: Option<f64>,
    pub eligibility_frequency: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_quantiles_days: Option<TimingQuantiles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_quantile_intervals: Option<TimingQuantileIntervals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_sample_count: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_evaluations: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_reservoir_capacity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_confidence_method: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationSummary {
    pub scenario_id: String,
    pub samples: f64,
    pub seed: f64,
    pub sampling_method: SamplingMethod,
    pub rng: String,
    pub stopping_rule: String,
    pub confidence_level: f64,
    pub confidence_method: String,
    pub effective_sample_size: f64,
    pub convergence: SimulationConvergence,
    pub global_importance: Vec<GlobalImportance>,
    pub candidates: Vec<SimulationCandidate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountProbability {
    pub count: f64,
    pub probability: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceCandidate {
    pub id: String,
    pub next_selection_probability: f64,
    pub expected_selections: f64,
    pub ever_selected_probability: f64,
    pub starvation_probability: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_first_selection_day: Option<f64>,
    pub count_distribution: Vec<CountProbability>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceCategory {
    pub id: String,
    pub next_selection_probability: f64,
    pub expected_selections: f64,
    pub ever_selected_probability: f64,
    pub starvation_probability: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_first_selection_day: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequencePath {
    pub candidate_ids: Vec<String>,
    pub probability: f64,
    pub terminal: bool,
    pub end_day: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceTimelineEntry {
    pub step: f64,
    pub day: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leading_candidate: Option<String>,
    pub terminal_probability: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceSummary {
    pub scenario_id: String,
    pub method: String,
    pub steps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rng: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopping_rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_level: Option<f64>,
    pub terminal_probability: f64,
    pub state_count: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_probability: Option<f64>,
    pub candidates: Vec<SequenceCandidate>,
    pub categories: Vec<SequenceCategory>,
    pub top_paths: Vec<SequencePath>,
    pub timeline: Vec<SequenceTimelineEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EligibilityChange {
    pub before: TriState,
    pub after: TriState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedAstPath {
    pub change: String,
    pub path: String,
    pub ast_path: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioChange {
    pub scenario_id: String,
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_delta: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability_delta: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_delta_days: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_chance_delta: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank_delta: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligibility_change: Option<EligibilityChange>,
    pub unresolved_delta: f64,
    pub attribution: Vec<String>,
    pub changed_ast_paths: Vec<ChangedAstPath>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Regression {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComparisonSummary {
    pub before_analysis_id: String,
    pub after_analysis_id: String,
    pub scenario_changes: Vec<ScenarioChange>,
    pub assumptions_changed: bool,
    pub adapter_changed: bool,
    pub regressions: Vec<Regression>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomPoolCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub weight: NumberOrText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<NumberOrText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligible_when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_time: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_days: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomPoolAction {
    pub operation: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::model::double_option")]
    pub value: Option<Option<ScenarioScalar>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomPoolSelection {
    pub mode: String,
    pub cadence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_min_days: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_max_days: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounding: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomPoolRecovery {
    pub cadence: String,
    pub target: String,
    pub amount: NumberOrText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<NumberOrText>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomPoolTransition {
    pub when: String,
    pub actions: Vec<CustomPoolAction>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomWeightedPoolManifest {
    pub schema_version: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub selection: CustomPoolSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Map<ScenarioScalar>>,
    pub candidates: Vec<CustomPoolCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Vec<CustomPoolRecovery>>,
    pub transitions: Vec<CustomPoolTransition>,
}
