//! The probability data model: scenarios, weighted candidates and surfaces, analysis results.
//!
//! Ported from `src/hoi4_agent_tools/probability/model.ts` (types only; the adapter catalogue is in
//! `adapters.rs`) and `src/hoi4_agent_tools/core/condition-model.ts`, commit `a21e67d8`. Every
//! wire type serialises with the TypeScript field names and omits an absent optional field, so a
//! value round-trips through the TypeScript schemas unchanged. Insertion order of a TypeScript
//! `Record` is kept with [`Map`].

use hoi4_engine::symbol_index::reader::Block;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use hoi4_conditions::model::*;
use crate::rational::Rational;

pub const PROBABILITY_SCHEMA_VERSION: u32 = 1;
pub const PROBABILITY_ADAPTER_VERSION: &str = "hoi4-1.19.5.0.v1";
pub const VERIFIED_GAME_VERSION: &str = "Operation Postern 1.19.5.0 (c184)";


#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterId {
    EventMeanTimeToHappen,
    EventOptionAiChance,
    DecisionAiWillDo,
    MissionAiWillDo,
    NationalFocusAiWillDo,
    TechnologyAiWillDo,
    DoctrineAiWillDo,
    DirectRandom,
    RandomList,
    AiStrategyFactor,
    CustomWeightedPool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionRule {
    ProportionalCategorical,
    UniformScoreRace,
    IndependentChance,
    MedianDailyHazard,
    ScoreOnly,
    CustomDeclared,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportLevel {
    Exact,
    Bounded,
    Sampled,
    ScoreOnly,
    External,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbabilityMetric {
    ConditionalProbability,
    RawValue,
    CumulativeChance,
    EffectiveMtthDays,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplingMethod {
    LatinHypercube,
    PseudoRandom,
}


#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioSet {
    pub schema_version: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_hint: Option<AdapterId>,
    pub scenarios: Vec<Scenario>,
}

/// Where a candidate came from: the TypeScript `ProbabilitySourceProvenance`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceOperation {
    Base,
    Add,
    Factor,
    Eligibility,
    ExternalFactor,
    Normalization,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValueTraceStep {
    pub operation: TraceOperation,
    pub expression: String,
    pub applied: TriState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}



/// `WeightedCandidate`: the AST blocks borrow from the request's [`SourceDocument`]s.
pub struct WeightedCandidate<'a> {
    pub id: String,
    pub adapter_id: AdapterId,
    pub source_kind: String,
    pub default_value: String,
    pub value_expression: Option<String>,
    pub weight_block: Option<&'a Block<'a>>,
    pub eligibility_block: Option<&'a Block<'a>>,
    pub document: Option<&'a SourceDocument<'a>>,
    pub provenance: Vec<Provenance>,
    pub metadata: Map<Value>,
    pub parent_random_pools: Option<Vec<ParentRandomPool<'a>>>,
}

pub struct ParentRandomPool<'a> {
    pub id: String,
    pub selected_entry_index: usize,
    pub candidates: Vec<WeightedCandidate<'a>>,
}

pub struct WeightedSurface<'a> {
    pub id: String,
    pub adapter: crate::adapters::AdapterDescriptor,
    pub candidates: Vec<WeightedCandidate<'a>>,
    pub pool_complete: bool,
    pub source_revision: String,
    pub source_hash: String,
    pub files_scanned: Vec<String>,
    pub unsupported: Vec<Unresolved>,
}

/// An interval of doubles (`{ min, max }`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MinMax {
    pub min: f64,
    pub max: f64,
}

/// An interval of doubles (`{ low, high }`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LowHigh {
    pub low: f64,
    pub high: f64,
}

/// The rational JSON object (`RationalJson`) is carried as a [`Rational`] and written with
/// [`Rational::to_json`]; use this wrapper in serialised structs.
#[derive(Clone, Debug, PartialEq)]
pub struct RationalJson(pub Rational);

impl Serialize for RationalJson {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RationalJson {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            numerator: String,
            denominator: String,
        }
        let wire = Wire::deserialize(deserializer)?;
        let numerator = wire.numerator.parse().map_err(serde::de::Error::custom)?;
        let denominator = wire.denominator.parse().map_err(serde::de::Error::custom)?;
        Rational::new(numerator, denominator).map(RationalJson).ok_or_else(|| serde::de::Error::custom("zero denominator"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimingQuantiles {
    pub p10: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimingQuantileIntervals {
    pub p10: LowHigh,
    pub p50: LowHigh,
    pub p90: LowHigh,
    pub p95: LowHigh,
}

/// `CandidateAnalysis`. `raw_value` is `Some(None)` for a TypeScript `null` and `None` for an
/// absent field; the same holds for the probabilities that may be `null`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateAnalysis {
    pub id: String,
    pub eligibility: TriState,
    pub support_level: SupportLevel,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub raw_value: Option<Option<RationalJson>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_interval: Option<MinMax>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub conditional_probability: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_conditional_probability: Option<RationalJson>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub path_probability: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_path_probability: Option<RationalJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_probability_interval: Option<LowHigh>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_probability_interval: Option<LowHigh>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_interval: Option<LowHigh>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_frequency: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_mtth_days: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_model: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_chance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_chance_interval: Option<LowHigh>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    pub rank: Option<Option<f64>>,
    pub trace: Vec<ValueTraceStep>,
    pub provenance: Vec<Provenance>,
    pub unresolved: Vec<Unresolved>,
}

/// Serde for a field that is absent, `null` or a value (TypeScript `x?: T | null`).
pub mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(value: &Option<Option<T>>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => inner.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<T>>, D::Error> {
        Ok(Some(Option::<T>::deserialize(deserializer)?))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimingInterval {
    pub start_day: f64,
    pub end_day: f64,
    pub eligibility: TriState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_mtth_days: Option<f64>,
    pub minimum_hazard_contribution: f64,
    pub maximum_hazard_contribution: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopePoolCandidateAnalysis {
    pub id: String,
    pub eligibility: TriState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<RationalJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional_probability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_conditional_probability: Option<RationalJson>,
    pub trace: Vec<ValueTraceStep>,
    pub unresolved: Vec<Unresolved>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopePoolAnalysis {
    pub id: String,
    pub bind_as: String,
    pub selection: PoolSelection,
    pub pool_complete: bool,
    pub candidates: Vec<ScopePoolCandidateAnalysis>,
    pub eligible_candidate_ids: Vec<String>,
    pub unresolved_candidate_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_total: Option<RationalJson>,
    pub unresolved: Vec<Unresolved>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RankReversalGap {
    pub candidates: (String, String),
    pub gap: f64,
    pub metric: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioSummary {
    pub top_outcomes: Vec<String>,
    pub bottom_eligible_outcomes: Vec<String>,
    pub impossible_outcomes: Vec<String>,
    pub unresolved_outcomes: Vec<String>,
    pub dominant_factors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closest_rank_reversal: Option<RankReversalGap>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioAnalysis {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prevalence: Option<f64>,
    pub pool_complete: bool,
    pub support_level: SupportLevel,
    pub candidates: Vec<CandidateAnalysis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_total: Option<RationalJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horizon_days: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survival_chance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survival_chance_interval: Option<LowHigh>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_intervals: Option<Vec<TimingInterval>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_pools: Option<Vec<ScopePoolAnalysis>>,
    pub summary: ScenarioSummary,
    pub unresolved: Vec<Unresolved>,
}

pub use crate::summaries::*;
