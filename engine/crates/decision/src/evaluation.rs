//! Decision gate evaluation: allowed, visible, available, targeting and activation.
//!
//! Ported from `src/hoi4_agent_tools/decision/evaluation.ts` (`evaluateDecisionField`,
//! `evaluateCategoryField`, `explicitTargets`, `evaluateDecisionGates`), commit `a21e67d8`. The
//! evaluator reads declared source and scenario facts only. A snapshot's inventory and
//! definitions are built once (see [`crate::snapshot::Snapshot`]); the TypeScript rebuilt the
//! inventory for each call and cached the definitions.

use hoi4_conditions::condition::TriggerEvaluation;
use hoi4_conditions::model::{Map, Scenario, ScenarioScalar, ScenarioValue, ScopeType, TriState, Unresolved};
use serde::Serialize;

use crate::inventory::{CategorySource, DecisionKind, DecisionSource, Field, SourceBase, bare_scalars, block_value, scalar};
use crate::shim::{evaluate_block, plain, serialize_evaluation, serialize_evaluation_option};
use crate::snapshot::Snapshot;

/// `DecisionGateEvaluation`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateEvaluation {
    pub source_revision: String,
    pub id: String,
    pub category: String,
    pub kind: DecisionKind,
    pub actor: Option<String>,
    pub target: Option<String>,
    #[serde(serialize_with = "serialize_evaluation")]
    pub category_allowed: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation")]
    pub decision_allowed: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation")]
    pub category_visible: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation_option")]
    pub decision_visible: Option<TriggerEvaluation>,
    #[serde(serialize_with = "serialize_evaluation")]
    pub category_available: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation")]
    pub decision_available: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation")]
    pub target_root: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation")]
    pub target_selection: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation")]
    pub target_trigger: TriggerEvaluation,
    #[serde(serialize_with = "serialize_evaluation_option")]
    pub activation: Option<TriggerEvaluation>,
    pub eligible: TriState,
    pub visible: Option<TriState>,
    pub available: TriState,
    pub complete: bool,
    pub unresolved: Vec<Unresolved>,
}

fn combine(values: &[TriState]) -> TriState {
    if values.contains(&TriState::False) {
        TriState::False
    } else if values.contains(&TriState::Unresolved) {
        TriState::Unresolved
    } else {
        TriState::True
    }
}

fn combine_any(values: &[TriState]) -> TriState {
    if values.contains(&TriState::True) {
        TriState::True
    } else if values.contains(&TriState::Unresolved) {
        TriState::Unresolved
    } else {
        TriState::False
    }
}

pub(crate) fn finding(message: impl Into<String>, candidate_id: &str) -> Unresolved {
    Unresolved {
        code: "DECISION_UNRESOLVED".into(),
        message: message.into(),
        path: None,
        candidate_id: Some(candidate_id.to_string()),
        provenance: None,
        details: None,
    }
}

fn unresolved(message: impl Into<String>, candidate_id: &str) -> TriggerEvaluation {
    plain(TriState::Unresolved, vec![finding(message, candidate_id)])
}

/// `evaluateDecisionField`.
pub fn evaluate_decision_field(source: &SourceBase<'_>, name: Field, scenario: &Scenario, snapshot: &Snapshot<'_>) -> TriggerEvaluation {
    let occurrences = source.fields.get(name);
    if occurrences.len() > 1 {
        return unresolved(format!("Multiple {} blocks in {}", name.name(), source.path), &source.id);
    }
    let assignment = occurrences.first().copied();
    if assignment.is_some() && block_value(assignment).is_none() {
        return unresolved(format!("{} is not a trigger block", name.name()), &source.id);
    }
    evaluate_block(block_value(assignment), scenario, source, &snapshot.definitions)
}

fn evaluate_category_field(
    categories: &[&CategorySource<'_>],
    name: Field,
    scenario: &Scenario,
    snapshot: &Snapshot<'_>,
    decision_id: &str,
) -> TriggerEvaluation {
    let with_field: Vec<&&CategorySource<'_>> = categories.iter().filter(|category| !category.fields.get(name).is_empty()).collect();
    if with_field.len() > 1 {
        return unresolved(format!("Multiple active category fragments define {}; merge semantics are unresolved", name.name()), decision_id);
    }
    match with_field.first() {
        None => plain(TriState::True, Vec::new()),
        Some(source) => evaluate_decision_field(&source.base, name, scenario, snapshot),
    }
}

/// `/^[a-z][a-z0-9_]*$/u`.
fn is_continent_name(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some('a'..='z')) && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

/// The declared string of a scope's state key (`typeof declared === 'string'`).
fn declared_text<'s>(state: &'s Map<ScenarioValue>, key: &str) -> Option<&'s str> {
    match state.get(key) {
        Some(ScenarioValue::Scalar(ScenarioScalar::Text(text))) => Some(text),
        _ => None,
    }
}

fn explicit_targets(source: &DecisionSource<'_>, scenario: &Scenario) -> TriggerEvaluation {
    let targets = source.fields.get(Field::Targets);
    let arrays = source.fields.get(Field::TargetArray);
    let state_filters = source.fields.get(Field::StateTrigger);
    let active_state_filters: Vec<_> = state_filters.iter().copied().filter(|assignment| scalar(Some(assignment)) != Some("no")).collect();
    let targeted = targets.len()
        + arrays.len()
        + active_state_filters.len()
        + source.fields.get(Field::TargetRootTrigger).len()
        + source.fields.get(Field::TargetTrigger).len();
    if targeted == 0 {
        return plain(TriState::True, Vec::new());
    }
    let Some(target) = scenario.scopes.as_ref().and_then(|scopes| scopes.get("FROM")) else {
        return unresolved("Targeted decision requires an explicit FROM scope binding", &source.id);
    };
    let target_id: &str = target.actor.as_deref().unwrap_or(&target.id);
    if targets.len() + arrays.len() + state_filters.len() == 0 {
        return plain(TriState::True, Vec::new());
    }
    let mut candidate_checks: Vec<TriState> = Vec::new();
    let mut state_checks: Vec<TriState> = Vec::new();
    let mut findings: Vec<Unresolved> = Vec::new();
    let from_bool = |value: bool| if value { TriState::True } else { TriState::False };
    for assignment in targets {
        let Some(block) = block_value(Some(assignment)) else {
            findings.push(finding("targets must be a block", &source.id));
            candidate_checks.push(TriState::Unresolved);
            continue;
        };
        let mut listed = bare_scalars(block);
        let first_state = block.assignments().find(|entry| entry.key.value == "state");
        if let Some(state) = scalar(first_state) {
            listed.push(state.to_string());
        }
        candidate_checks.push(from_bool(listed.iter().any(|name| name == target_id)));
    }
    for assignment in arrays {
        let name = scalar(Some(assignment));
        let value = name.and_then(|name| scenario.state.get(&format!("array.{name}")));
        match value {
            Some(ScenarioValue::List(items)) => {
                candidate_checks.push(from_bool(items.iter().any(|item| matches!(item, ScenarioScalar::Text(text) if text == target_id))));
            }
            _ => {
                findings.push(finding(format!("Scenario does not declare target array {}", name.unwrap_or("<unknown>")), &source.id));
                candidate_checks.push(TriState::Unresolved);
            }
        }
    }
    for assignment in &active_state_filters {
        let filter = scalar(Some(assignment));
        if matches!(target.scope_type, None | Some(ScopeType::Unknown)) {
            findings.push(finding("Scenario does not declare the target scope type", &source.id));
            state_checks.push(TriState::Unresolved);
            continue;
        }
        if target.scope_type != Some(ScopeType::State) {
            state_checks.push(TriState::False);
            continue;
        }
        if filter == Some("yes") || filter == Some("any") {
            state_checks.push(TriState::True);
            continue;
        }
        if filter == Some("any_owned_state") || filter == Some("any_controlled_state") {
            let filter = filter.unwrap_or_default();
            let key = if filter == "any_owned_state" { "owner" } else { "controller" };
            match (declared_text(&target.state, key), scenario.actor.as_deref()) {
                (Some(declared), Some(actor)) => state_checks.push(from_bool(declared == actor)),
                _ => {
                    findings.push(finding(format!("State target needs declared {key} and actor for {filter}"), &source.id));
                    state_checks.push(TriState::Unresolved);
                }
            }
            continue;
        }
        if let Some(filter) = filter.filter(|filter| is_continent_name(filter)) {
            match declared_text(&target.state, "continent") {
                Some(continent) => state_checks.push(from_bool(continent == filter)),
                None => {
                    findings.push(finding(format!("State target needs a declared continent for {filter}"), &source.id));
                    state_checks.push(TriState::Unresolved);
                }
            }
            continue;
        }
        findings.push(finding(format!("State target filter {} is unsupported", filter.unwrap_or("<dynamic>")), &source.id));
        state_checks.push(TriState::Unresolved);
    }
    let mut parts: Vec<TriState> = Vec::new();
    if !candidate_checks.is_empty() {
        parts.push(combine_any(&candidate_checks));
    }
    parts.extend(state_checks);
    plain(combine(&parts), findings)
}

/// A copy of the scenario with the closed flag catalog the analyzer always declares.
pub(crate) fn guarded(scenario: &Scenario) -> Scenario {
    let mut copy = scenario.clone();
    copy.closed_flags = Some(scenario.closed_flags.unwrap_or(false));
    copy
}

/// Evaluates only declared source and scenario facts; it does not execute a decision.
pub fn evaluate_decision_gates(snapshot: &Snapshot<'_>, source: &DecisionSource<'_>, scenario: &Scenario) -> GateEvaluation {
    let id = source.id.as_str();
    let guarded_scenario = guarded(scenario);
    let mut actor_only = guarded_scenario.clone();
    let mut scopes = guarded_scenario.scopes.clone().unwrap_or_default();
    scopes.shift_remove("FROM");
    actor_only.scopes = Some(scopes);
    let categories: Vec<&CategorySource<'_>> = snapshot.inventory.categories.iter().filter(|category| category.id == source.category).collect();
    let category_allowed = evaluate_category_field(&categories, Field::Allowed, &actor_only, snapshot, id);
    let category_visible = evaluate_category_field(&categories, Field::Visible, &guarded_scenario, snapshot, id);
    let category_available = evaluate_category_field(&categories, Field::Available, &guarded_scenario, snapshot, id);
    let decision_allowed = evaluate_decision_field(&source.base, Field::Allowed, &actor_only, snapshot);
    let decision_available = evaluate_decision_field(&source.base, Field::Available, &guarded_scenario, snapshot);
    let decision_visible =
        if source.kind == DecisionKind::Mission { None } else { Some(evaluate_decision_field(&source.base, Field::Visible, &guarded_scenario, snapshot)) };
    let target_root = evaluate_decision_field(&source.base, Field::TargetRootTrigger, &actor_only, snapshot);
    let target_selection = explicit_targets(source, &guarded_scenario);
    let target_trigger = evaluate_decision_field(&source.base, Field::TargetTrigger, &guarded_scenario, snapshot);
    let activation =
        if source.kind == DecisionKind::Mission { Some(evaluate_decision_field(&source.base, Field::Activation, &guarded_scenario, snapshot)) } else { None };
    let mut eligible_parts = vec![category_allowed.state, decision_allowed.state, target_root.state, target_selection.state, target_trigger.state];
    if let Some(activation) = &activation {
        eligible_parts.push(activation.state);
    }
    let eligible = combine(&eligible_parts);
    let visible = decision_visible.as_ref().map(|decision_visible| combine(&[eligible, category_visible.state, decision_visible.state]));
    let available = combine(&[eligible, category_available.state, decision_available.state]);
    let mut gates: Vec<&TriggerEvaluation> =
        vec![&category_allowed, &decision_allowed, &category_available, &decision_available, &target_root, &target_selection, &target_trigger];
    if let Some(decision_visible) = &decision_visible {
        gates.push(decision_visible);
        gates.push(&category_visible);
    }
    if let Some(activation) = &activation {
        gates.push(activation);
    }
    let complete = snapshot.inventory.complete && gates.iter().all(|gate| gate.state != TriState::Unresolved);
    let findings: Vec<Unresolved> = gates.iter().flat_map(|gate| gate.unresolved.iter().cloned()).collect();
    let target = scenario.scopes.as_ref().and_then(|scopes| scopes.get("FROM")).map(|from| from.actor.clone().unwrap_or_else(|| from.id.clone()));
    GateEvaluation {
        source_revision: snapshot.revision.clone(),
        id: source.id.clone(),
        category: source.category.clone(),
        kind: source.kind,
        actor: scenario.actor.clone(),
        target,
        category_allowed,
        decision_allowed,
        category_visible,
        decision_visible,
        category_available,
        decision_available,
        target_root,
        target_selection,
        target_trigger,
        activation,
        eligible,
        visible,
        available,
        complete,
        unresolved: findings,
    }
}
