//! The calls into the shared condition crate, in one place.
//!
//! New in the port. The decision analyzer calls `evaluateTriggerBlock`, `resolveConditionNumber`
//! and `rootScopeContext` of the TypeScript core (`core/condition-evaluator.ts`,
//! `core/scenario-state.ts`); this module is the only one that names their Rust ports in
//! `hoi4-conditions`, and it gives their results the wire shape the TypeScript objects had
//! (`TriggerEvaluation` is not serialisable in the conditions crate).

use hoi4_conditions::condition::{ConditionSubject, TriggerEvaluation, evaluate_trigger_block, resolve_condition_number};
use hoi4_conditions::definitions::Definitions;
use hoi4_conditions::model::{Provenance, Scenario, TriState, Unresolved};
use hoi4_conditions::scenario_state::root_scope_context;
use hoi4_engine::symbol_index::reader::Block;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::inventory::SourceBase;

/// The provenance of a decision or category source (`subject()` of `evaluation.ts`).
pub(crate) fn provenance(source: &SourceBase<'_>) -> Provenance {
    Provenance {
        path: source.path.clone(),
        root_kind: root_kind_name(source.root_kind).into(),
        load_order: u64::from(source.load_order),
        source_hash: source.source_hash.clone(),
        location: source.location.clone(),
        ast_path: None,
        symbol: Some(source.id.clone()),
        helper_chain: None,
    }
}

/// The lower-case name `RootKind` has on the wire.
pub(crate) fn root_kind_name(kind: hoi4_core::files::RootKind) -> &'static str {
    use hoi4_core::files::RootKind;
    match kind {
        RootKind::Mod => "mod",
        RootKind::Game => "game",
        RootKind::Dlc => "dlc",
        RootKind::Dependency => "dependency",
        RootKind::Artifact => "artifact",
        RootKind::Cache => "cache",
        RootKind::Fixture => "fixture",
    }
}

/// `evaluateTriggerBlock` of a decision or category source's field block.
pub(crate) fn evaluate_block<'a>(
    block: Option<&Block<'_>>,
    scenario: &Scenario,
    source: &'a SourceBase<'a>,
    definitions: &Definitions<'_>,
) -> TriggerEvaluation {
    let subject = ConditionSubject::owned(&source.id, Some(source.document), vec![provenance(source)]);
    evaluate_trigger_block(block, scenario, &subject, definitions, &[], None)
}

/// `resolveConditionNumber(expression, scenario, rootScopeContext(scenario), definitions, path)`.
pub(crate) fn resolve_number(expression: &str, scenario: &Scenario, definitions: &Definitions<'_>, path: &str) -> Option<f64> {
    let context = root_scope_context(scenario);
    resolve_condition_number(expression, scenario, &context, definitions, Some(path))
}

/// A trigger result with no children, as the analyzer builds one for a field it cannot read.
pub(crate) fn plain(state: TriState, unresolved: Vec<Unresolved>) -> TriggerEvaluation {
    TriggerEvaluation { state, unresolved, helper_provenance: None, trace: None }
}

/// The TypeScript `TriggerEvaluation` object: `helperProvenance` and `trace` only when present.
pub(crate) fn evaluation_json(evaluation: &TriggerEvaluation) -> Value {
    let mut object = Map::new();
    object.insert("state".into(), json!(evaluation.state));
    object.insert("unresolved".into(), json!(evaluation.unresolved));
    if let Some(helpers) = &evaluation.helper_provenance {
        object.insert("helperProvenance".into(), json!(helpers));
    }
    if let Some(trace) = &evaluation.trace {
        object.insert("trace".into(), json!(trace));
    }
    Value::Object(object)
}

/// `serialize_with` for a `TriggerEvaluation` field.
pub(crate) fn serialize_evaluation<S: Serializer>(evaluation: &TriggerEvaluation, serializer: S) -> Result<S::Ok, S::Error> {
    evaluation_json(evaluation).serialize(serializer)
}

/// `serialize_with` for an optional `TriggerEvaluation` field (`null` when absent).
pub(crate) fn serialize_evaluation_option<S: Serializer>(evaluation: &Option<TriggerEvaluation>, serializer: S) -> Result<S::Ok, S::Error> {
    match evaluation {
        Some(evaluation) => evaluation_json(evaluation).serialize(serializer),
        None => serializer.serialize_none(),
    }
}
