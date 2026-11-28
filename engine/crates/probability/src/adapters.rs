//! The adapter catalogue: which weighted surfaces the tool models, with what rule and limits.
//!
//! Ported from `src/hoi4_agent_tools/probability/adapters.ts` (`sources`, `normalizationRule`,
//! `probabilityAdapter`, `probabilityAdapters`) and the `AdapterDescriptor`, `AdapterCapabilities`
//! types of `model.ts`, commit `a21e67d8`. The descriptors are built once and are read-only; their
//! keys serialise in the order the TypeScript object literal produced them.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::model::{AdapterId, PROBABILITY_ADAPTER_VERSION, SelectionRule, VERIFIED_GAME_VERSION};

const EVIDENCE_ROOT: &str = "docs/research/probability-adapter-evidence.md";

impl AdapterId {
    /// Every adapter in catalogue order (the order of `Object.values(descriptors)`).
    pub const ALL: [AdapterId; 11] = [
        AdapterId::EventMeanTimeToHappen,
        AdapterId::EventOptionAiChance,
        AdapterId::DecisionAiWillDo,
        AdapterId::MissionAiWillDo,
        AdapterId::NationalFocusAiWillDo,
        AdapterId::TechnologyAiWillDo,
        AdapterId::DoctrineAiWillDo,
        AdapterId::DirectRandom,
        AdapterId::RandomList,
        AdapterId::AiStrategyFactor,
        AdapterId::CustomWeightedPool,
    ];

    /// The wire name of the adapter, as the TypeScript `ProbabilityAdapterId` spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            AdapterId::EventMeanTimeToHappen => "event_mean_time_to_happen",
            AdapterId::EventOptionAiChance => "event_option_ai_chance",
            AdapterId::DecisionAiWillDo => "decision_ai_will_do",
            AdapterId::MissionAiWillDo => "mission_ai_will_do",
            AdapterId::NationalFocusAiWillDo => "national_focus_ai_will_do",
            AdapterId::TechnologyAiWillDo => "technology_ai_will_do",
            AdapterId::DoctrineAiWillDo => "doctrine_ai_will_do",
            AdapterId::DirectRandom => "direct_random",
            AdapterId::RandomList => "random_list",
            AdapterId::AiStrategyFactor => "ai_strategy_factor",
            AdapterId::CustomWeightedPool => "custom_weighted_pool",
        }
    }

    /// The adapter a wire name stands for.
    pub fn parse(name: &str) -> Option<AdapterId> {
        AdapterId::ALL.into_iter().find(|id| id.as_str() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterCapabilities {
    pub eligibility: bool,
    pub raw_score: bool,
    pub normalized_probability: bool,
    pub time_distribution: bool,
    pub sequence: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterConfidence {
    Documented,
    DocumentedWithRuntimeBoundary,
    ManifestDefined,
}

/// `AdapterDescriptor` of `model.ts`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterDescriptor {
    pub id: AdapterId,
    pub version: String,
    pub game_version: String,
    pub selection_rule: SelectionRule,
    pub capabilities: AdapterCapabilities,
    pub complete_pool_required: bool,
    pub confidence: AdapterConfidence,
    pub source_block_types: Vec<String>,
    pub evaluation_cadence: String,
    pub scope_expectations: Vec<String>,
    pub supported_expressions: Vec<String>,
    pub evidence: Vec<String>,
    pub limitations: Vec<String>,
    pub supported_game_versions: Vec<String>,
    pub candidate_discovery_rules: Vec<String>,
    pub eligibility_rules: Vec<String>,
    pub modifier_order: Vec<String>,
    pub pool_normalization_rules: Vec<String>,
    pub timing_conversion: Vec<String>,
    pub unsupported_constructs: Vec<String>,
    pub test_fixtures: Vec<String>,
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn caps(eligibility: bool, raw_score: bool, normalized_probability: bool, time_distribution: bool, sequence: bool) -> AdapterCapabilities {
    AdapterCapabilities { eligibility, raw_score, normalized_probability, time_distribution, sequence }
}

/// The hand-written part of a descriptor (`AdapterSource` of the TypeScript).
struct Source {
    id: AdapterId,
    selection_rule: SelectionRule,
    capabilities: AdapterCapabilities,
    complete_pool_required: bool,
    confidence: AdapterConfidence,
    source_block_types: &'static [&'static str],
    evaluation_cadence: &'static str,
    scope_expectations: &'static [&'static str],
    supported_expressions: &'static [&'static str],
    limitations: &'static [&'static str],
}

fn sources() -> Vec<Source> {
    use AdapterConfidence::{Documented, DocumentedWithRuntimeBoundary, ManifestDefined};
    vec![
        Source {
            id: AdapterId::EventMeanTimeToHappen,
            selection_rule: SelectionRule::MedianDailyHazard,
            capabilities: caps(true, true, false, true, false),
            complete_pool_required: false,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["event mean_time_to_happen"],
            evaluation_cadence: "daily while active; inactive triggers are polled every 20 days",
            scope_expectations: &["event root scope declared by the scenario"],
            supported_expressions: &["base/add/factor", "days/months/years", "modifiers", "script constants", "MTTH variables"],
            limitations: &[
                "The adapter models the verified daily median-hazard check only while the event trigger remains true.",
                "The inactive-trigger 20-day polling cadence is reported separately and is not invented from missing scheduled state.",
            ],
        },
        Source {
            id: AdapterId::EventOptionAiChance,
            selection_rule: SelectionRule::ProportionalCategorical,
            capabilities: caps(true, true, true, false, false),
            complete_pool_required: true,
            confidence: Documented,
            source_block_types: &["event option ai_chance"],
            evaluation_cadence: "when the event option pool is selected",
            scope_expectations: &["event option root scope declared by the scenario"],
            supported_expressions: &["base/add/factor", "modifiers", "script constants", "scripted triggers"],
            limitations: &["Runtime selection uses the engine d100 path; sub-one-percent outcomes are flagged."],
        },
        Source {
            id: AdapterId::DecisionAiWillDo,
            selection_rule: SelectionRule::ScoreOnly,
            capabilities: caps(true, true, false, false, false),
            complete_pool_required: false,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["decision ai_will_do"],
            evaluation_cadence: "decision AI evaluation cadence; selection probability is not modeled",
            scope_expectations: &["country and target scopes declared by the scenario"],
            supported_expressions: &["base/add/factor", "modifiers", "script constants", "scripted triggers"],
            limitations: &["Decision scores are not normalized without a documented complete selection rule."],
        },
        Source {
            id: AdapterId::MissionAiWillDo,
            selection_rule: SelectionRule::ScoreOnly,
            capabilities: caps(true, true, false, false, false),
            complete_pool_required: false,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["mission ai_will_do"],
            evaluation_cadence: "mission AI evaluation cadence; selection probability is not modeled",
            scope_expectations: &["country and target scopes declared by the scenario"],
            supported_expressions: &["base/add/factor", "modifiers", "script constants", "scripted triggers"],
            limitations: &["Mission scores are not normalized without a documented complete selection rule."],
        },
        Source {
            id: AdapterId::NationalFocusAiWillDo,
            selection_rule: SelectionRule::UniformScoreRace,
            capabilities: caps(true, true, true, false, false),
            complete_pool_required: true,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["national focus ai_will_do"],
            evaluation_cadence: "next-focus selection",
            scope_expectations: &["country scope and complete available-focus pool declared by the scenario"],
            supported_expressions: &["base/add/factor", "modifiers", "script constants", "scripted triggers", "declared focus strategy factors"],
            limitations: &[
                "Ordered AI strategy plans can override weighted focus selection.",
                "The prerequisite-completion multiplier and external focus factors require declared scenario inputs.",
            ],
        },
        Source {
            id: AdapterId::TechnologyAiWillDo,
            selection_rule: SelectionRule::UniformScoreRace,
            capabilities: caps(true, true, true, false, false),
            complete_pool_required: true,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["technology ai_will_do"],
            evaluation_cadence: "research-slot technology selection",
            scope_expectations: &["country scope and complete eligible technology pool declared by the scenario"],
            supported_expressions: &["base/add/factor", "modifiers", "script constants", "scripted triggers", "declared research strategy factors"],
            limitations: &[
                "Exact selection probability requires the complete eligible technology pool and every external research factor.",
                "Research duration is distinct from selection score.",
            ],
        },
        Source {
            id: AdapterId::DoctrineAiWillDo,
            selection_rule: SelectionRule::UniformScoreRace,
            capabilities: caps(true, true, true, false, false),
            complete_pool_required: true,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["doctrine ai_will_do"],
            evaluation_cadence: "research-slot doctrine selection",
            scope_expectations: &["country scope and complete eligible doctrine pool declared by the scenario"],
            supported_expressions: &["base/add/factor", "modifiers", "script constants", "scripted triggers", "declared research strategy factors"],
            limitations: &["Exact probability requires a declared complete eligible doctrine candidate pool."],
        },
        Source {
            id: AdapterId::DirectRandom,
            selection_rule: SelectionRule::IndependentChance,
            capabilities: caps(false, true, true, false, false),
            complete_pool_required: false,
            confidence: Documented,
            source_block_types: &["random chance"],
            evaluation_cadence: "when the enclosing random effect executes",
            scope_expectations: &["enclosing effect scope declared by the scenario when conditions require it"],
            supported_expressions: &["numeric chance", "script constants", "declared variables"],
            limitations: &["The chance is an independent percentage and is never normalized against nearby blocks."],
        },
        Source {
            id: AdapterId::RandomList,
            selection_rule: SelectionRule::ProportionalCategorical,
            capabilities: caps(true, true, true, false, false),
            complete_pool_required: true,
            confidence: Documented,
            source_block_types: &["random_list entry"],
            evaluation_cadence: "when the enclosing random_list executes",
            scope_expectations: &["enclosing effect scope declared by the scenario"],
            supported_expressions: &["entry weights", "weight modifiers", "script constants", "scripted triggers"],
            limitations: &["Dynamic entry keys and effect-derived weights remain unresolved unless declared."],
        },
        Source {
            id: AdapterId::AiStrategyFactor,
            selection_rule: SelectionRule::ScoreOnly,
            capabilities: caps(true, true, false, false, false),
            complete_pool_required: false,
            confidence: DocumentedWithRuntimeBoundary,
            source_block_types: &["ai_strategy factor"],
            evaluation_cadence: "when the downstream AI selection surface reads the strategy",
            scope_expectations: &["strategy target and owning country declared by the source or scenario"],
            supported_expressions: &["numeric strategy value", "script constants", "declared variables"],
            limitations: &["Supported strategy factors modify a target score; a strategy definition is not itself a categorical pool."],
        },
        Source {
            id: AdapterId::CustomWeightedPool,
            selection_rule: SelectionRule::CustomDeclared,
            capabilities: caps(true, true, true, true, true),
            complete_pool_required: true,
            confidence: ManifestDefined,
            source_block_types: &["custom weighted-pool manifest"],
            evaluation_cadence: "manifest-declared cadence",
            scope_expectations: &["manifest state only"],
            supported_expressions: &["declared arithmetic", "declared conditions", "declared transitions"],
            limitations: &["Only state and transitions explicitly declared by the manifest are modeled.", "No gameplay effects are executed or inferred."],
        },
    ]
}

/// `normalizationRule`.
fn normalization_rule(rule: SelectionRule) -> Vec<String> {
    strings(match rule {
        SelectionRule::ProportionalCategorical => &["Normalize non-negative eligible values only when the local candidate pool is complete."],
        SelectionRule::UniformScoreRace => &["Use the independent-uniform maximum-score race only for a complete eligible pool."],
        SelectionRule::IndependentChance => &["Clamp the resolved percentage to [0,100] and never normalize against neighbors."],
        SelectionRule::MedianDailyHazard => &["Do not normalize; convert timing only through the verified median-hazard model."],
        SelectionRule::ScoreOnly => &["Return scores and ranks without inventing a categorical denominator."],
        SelectionRule::CustomDeclared => &["Use only the normalization event and selection mode declared by the manifest."],
    })
}

fn descriptor(source: Source) -> AdapterDescriptor {
    let mut supported_expressions = strings(source.supported_expressions);
    supported_expressions.push("scenario-bound ROOT/THIS/PREV/FROM scope chains, saved scopes, and event targets".to_string());
    supported_expressions.push("declared dynamic scope-pool filters with uniform or proportional selection".to_string());
    AdapterDescriptor {
        id: source.id,
        version: PROBABILITY_ADAPTER_VERSION.to_string(),
        game_version: VERIFIED_GAME_VERSION.to_string(),
        selection_rule: source.selection_rule,
        capabilities: source.capabilities,
        complete_pool_required: source.complete_pool_required,
        confidence: source.confidence,
        source_block_types: strings(source.source_block_types),
        evaluation_cadence: source.evaluation_cadence.to_string(),
        scope_expectations: strings(source.scope_expectations),
        supported_expressions,
        evidence: vec![EVIDENCE_ROOT.to_string()],
        limitations: strings(source.limitations),
        supported_game_versions: vec![VERIFIED_GAME_VERSION.to_string()],
        candidate_discovery_rules: source
            .source_block_types
            .iter()
            .map(|block_type| format!("Discover active, unshadowed {block_type} definitions through the shared index."))
            .collect(),
        eligibility_rules: strings(if source.capabilities.eligibility {
            &["Evaluate source eligibility and declared candidate overrides with three-valued logic."]
        } else {
            &["The surface is independently evaluated and has no candidate-pool eligibility step."]
        }),
        modifier_order: strings(&[
            "Evaluate the base expression, then source add/factor operations and modifiers in source order.",
            "Apply declared external factors only after source-local operations.",
        ]),
        pool_normalization_rules: normalization_rule(source.selection_rule),
        timing_conversion: if source.selection_rule == SelectionRule::MedianDailyHazard {
            strings(&[
                "Treat the effective duration as the median of verified daily checks while active.",
                "Bound activation through the verified 20-day inactive polling phase when its phase is undeclared.",
            ])
        } else {
            strings(&["No time-distribution conversion is claimed for this adapter."])
        },
        unsupported_constructs: strings(source.limitations),
        test_fixtures: vec!["fixtures/probability".to_string(), EVIDENCE_ROOT.to_string()],
    }
}

fn descriptors() -> &'static [AdapterDescriptor] {
    static DESCRIPTORS: OnceLock<Vec<AdapterDescriptor>> = OnceLock::new();
    DESCRIPTORS.get_or_init(|| sources().into_iter().map(descriptor).collect())
}

/// `probabilityAdapter`: the descriptor of one adapter.
pub fn probability_adapter(id: AdapterId) -> &'static AdapterDescriptor {
    let all = descriptors();
    all.iter().find(|descriptor| descriptor.id == id).unwrap_or(&all[0])
}

/// `probabilityAdapters`: every descriptor in catalogue order.
pub fn probability_adapters() -> &'static [AdapterDescriptor] {
    descriptors()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_distinct_capabilities_for_categorical_score_only_random_and_timing_surfaces() {
        assert_eq!(probability_adapter(AdapterId::EventOptionAiChance).selection_rule, SelectionRule::ProportionalCategorical);
        assert_eq!(probability_adapter(AdapterId::NationalFocusAiWillDo).selection_rule, SelectionRule::UniformScoreRace);
        assert_eq!(probability_adapter(AdapterId::DecisionAiWillDo).selection_rule, SelectionRule::ScoreOnly);
        assert_eq!(probability_adapter(AdapterId::DirectRandom).selection_rule, SelectionRule::IndependentChance);
        assert!(probability_adapter(AdapterId::EventMeanTimeToHappen).capabilities.time_distribution);
        assert!(!probability_adapter(AdapterId::EventOptionAiChance).capabilities.time_distribution);
        let mtth = probability_adapter(AdapterId::EventMeanTimeToHappen);
        assert_eq!(mtth.supported_game_versions, vec!["Operation Postern 1.19.5.0 (c184)".to_string()]);
        assert!(!mtth.candidate_discovery_rules.is_empty());
        assert!(mtth.test_fixtures.contains(&"fixtures/probability".to_string()));
    }

    #[test]
    fn lists_every_adapter_once_in_catalogue_order() {
        let ids: Vec<AdapterId> = probability_adapters().iter().map(|descriptor| descriptor.id).collect();
        assert_eq!(ids, AdapterId::ALL.to_vec());
        for id in AdapterId::ALL {
            assert_eq!(AdapterId::parse(id.as_str()), Some(id));
            assert_eq!(serde_json::to_value(id).unwrap(), serde_json::Value::from(id.as_str()));
        }
        assert_eq!(AdapterId::parse("unknown"), None);
    }

    #[test]
    fn derives_the_computed_fields_like_the_typescript_catalogue() {
        let mtth = probability_adapter(AdapterId::EventMeanTimeToHappen);
        assert_eq!(mtth.timing_conversion.len(), 2);
        assert_eq!(mtth.unsupported_constructs, mtth.limitations);
        assert_eq!(mtth.supported_expressions.len(), 7);
        assert_eq!(mtth.supported_expressions[5], "scenario-bound ROOT/THIS/PREV/FROM scope chains, saved scopes, and event targets");
        assert_eq!(mtth.candidate_discovery_rules[0], "Discover active, unshadowed event mean_time_to_happen definitions through the shared index.");
        let direct = probability_adapter(AdapterId::DirectRandom);
        assert_eq!(direct.eligibility_rules, vec!["The surface is independently evaluated and has no candidate-pool eligibility step.".to_string()]);
        assert_eq!(direct.timing_conversion, vec!["No time-distribution conversion is claimed for this adapter.".to_string()]);
        assert_eq!(direct.pool_normalization_rules, vec!["Clamp the resolved percentage to [0,100] and never normalize against neighbors.".to_string()]);
        let custom = probability_adapter(AdapterId::CustomWeightedPool);
        assert_eq!(custom.confidence, AdapterConfidence::ManifestDefined);
        assert!(custom.capabilities.sequence);
    }

    #[test]
    fn serialises_with_the_typescript_field_names() {
        let value = serde_json::to_value(probability_adapter(AdapterId::RandomList)).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object["id"], "random_list");
        assert_eq!(object["version"], PROBABILITY_ADAPTER_VERSION);
        assert_eq!(object["gameVersion"], VERIFIED_GAME_VERSION);
        assert_eq!(object["selectionRule"], "proportional_categorical");
        assert_eq!(object["confidence"], "documented");
        assert_eq!(object["completePoolRequired"], true);
        assert_eq!(object["capabilities"]["normalizedProbability"], true);
        assert_eq!(object["capabilities"]["rawScore"], true);
        for key in [
            "sourceBlockTypes",
            "evaluationCadence",
            "scopeExpectations",
            "supportedExpressions",
            "evidence",
            "limitations",
            "supportedGameVersions",
            "candidateDiscoveryRules",
            "eligibilityRules",
            "modifierOrder",
            "poolNormalizationRules",
            "timingConversion",
            "unsupportedConstructs",
            "testFixtures",
        ] {
            assert!(object.contains_key(key), "{key}");
        }
        assert_eq!(object.len(), 21);
        let back: AdapterDescriptor = serde_json::from_value(value).unwrap();
        assert_eq!(&back, probability_adapter(AdapterId::RandomList));
    }
}
