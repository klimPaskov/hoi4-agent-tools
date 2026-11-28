//! Scenario inspections of one decision and their comparison across two revisions.
//!
//! Ported from `src/hoi4_agent_tools/decision/comparison.ts` (`inspectDecisionScenario`,
//! `differences`, `compareDecisionScenarios`), commit `a21e67d8`. A difference is a field whose
//! canonical hash differs between the two inspections, as in the TypeScript.

use std::collections::HashSet;

use hoi4_conditions::model::Scenario;
use hoi4_core::canonical::hash_canonical;
use serde::Serialize;
use serde_json::{Value, json, to_value};

use crate::cost::{CostInspection, inspect_decision_cost};
use crate::evaluation::{GateEvaluation, evaluate_decision_gates};
use crate::inventory::{TargetCatalog, decision_target_catalog};
use crate::lifecycle::{LifecycleInspection, inspect_decision_lifecycle};
use crate::refusal::Refusal;
use crate::snapshot::Snapshot;

/// `DecisionScenarioInspection`.
#[derive(Clone, Debug, Serialize)]
pub struct ScenarioInspection {
    pub targeting: TargetCatalog,
    pub gates: GateEvaluation,
    pub cost: CostInspection,
    pub lifecycle: LifecycleInspection,
}

/// `DecisionScenarioComparison`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioComparison {
    pub scenario_id: String,
    pub before: Option<ScenarioInspection>,
    pub after: Option<ScenarioInspection>,
    pub changed: Vec<String>,
}

/// `DecisionComparison`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub id: String,
    pub before_revision: String,
    pub after_revision: String,
    pub complete: bool,
    pub cases: Vec<ScenarioComparison>,
}

/// `inspectDecisionScenario`: `None` when the decision has no active definition.
pub fn inspect_decision_scenario(snapshot: &Snapshot<'_>, id: &str, scenario: &Scenario) -> Option<ScenarioInspection> {
    let source = snapshot.inventory.decisions.iter().find(|candidate| candidate.id == id)?;
    Some(ScenarioInspection {
        targeting: decision_target_catalog(source),
        gates: evaluate_decision_gates(snapshot, source, scenario),
        cost: inspect_decision_cost(snapshot, source, scenario),
        lifecycle: inspect_decision_lifecycle(snapshot, source, scenario),
    })
}

fn state_name<T: Serialize>(value: &T) -> Value {
    to_value(value).unwrap_or(Value::Null)
}

fn payments(inspection: &ScenarioInspection) -> Value {
    Value::Array(
        inspection
            .cost
            .payment_effects
            .iter()
            .map(|effect| json!({ "resource": effect.resource, "amount": effect.amount, "operation": effect.operation, "scope": effect.scope }))
            .collect(),
    )
}

/// `differences`: the names of the compared fields whose canonical hashes differ.
fn differences(before: Option<&ScenarioInspection>, after: Option<&ScenarioInspection>) -> Vec<String> {
    let (before, after) = match (before, after) {
        (Some(before), Some(after)) => (before, after),
        (None, None) => return Vec::new(),
        _ => return vec!["definition".to_string()],
    };
    let visible_state =
        |inspection: &ScenarioInspection| inspection.gates.decision_visible.as_ref().map_or(Value::Null, |evaluation| state_name(&evaluation.state));
    let fields: Vec<(&str, Value, Value)> = vec![
        ("targeting", state_name(&before.targeting), state_name(&after.targeting)),
        ("category_allowed", state_name(&before.gates.category_allowed.state), state_name(&after.gates.category_allowed.state)),
        ("decision_allowed", state_name(&before.gates.decision_allowed.state), state_name(&after.gates.decision_allowed.state)),
        ("category_visible", state_name(&before.gates.category_visible.state), state_name(&after.gates.category_visible.state)),
        ("decision_visible", visible_state(before), visible_state(after)),
        ("category_available", state_name(&before.gates.category_available.state), state_name(&after.gates.category_available.state)),
        ("decision_available", state_name(&before.gates.decision_available.state), state_name(&after.gates.decision_available.state)),
        ("eligible", state_name(&before.gates.eligible), state_name(&after.gates.eligible)),
        ("visible", state_name(&before.gates.visible), state_name(&after.gates.visible)),
        ("available", state_name(&before.gates.available), state_name(&after.gates.available)),
        ("target_selection", state_name(&before.gates.target_selection.state), state_name(&after.gates.target_selection.state)),
        ("target_trigger", state_name(&before.gates.target_trigger.state), state_name(&after.gates.target_trigger.state)),
        ("cost_kind", state_name(&before.cost.kind), state_name(&after.cost.kind)),
        ("cost_amount", state_name(&before.cost.amount), state_name(&after.cost.amount)),
        ("affordable", state_name(&before.cost.affordable), state_name(&after.cost.affordable)),
        ("payment_effects", payments(before), payments(after)),
        ("lifecycle", state_name(&before.lifecycle), state_name(&after.lifecycle)),
    ];
    fields.into_iter().filter(|(_, left, right)| hash_canonical(left) != hash_canonical(right)).map(|(field, _, _)| field.to_string()).collect()
}

/// Compares the declared scenarios of two revision-pinned snapshots.
pub fn compare_decision_scenarios(before: &Snapshot<'_>, after: &Snapshot<'_>, id: &str, scenarios: &[Scenario]) -> Result<Comparison, Refusal> {
    if scenarios.is_empty() || scenarios.len() > 64 {
        return Err(Refusal::new("DECISION_REQUEST_INVALID", "Decision comparison requires 1-64 scenarios"));
    }
    if id.is_empty() || id.encode_utf16().count() > 512 {
        return Err(Refusal::new("DECISION_REQUEST_INVALID", "Decision identifier is invalid"));
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut cases = Vec::with_capacity(scenarios.len());
    for scenario in scenarios {
        if !seen.insert(scenario.id.as_str()) {
            return Err(Refusal::new("DECISION_REQUEST_INVALID", format!("Duplicate decision scenario: {}", scenario.id)));
        }
        let baseline = inspect_decision_scenario(before, id, scenario);
        let proposed = inspect_decision_scenario(after, id, scenario);
        let changed = differences(baseline.as_ref(), proposed.as_ref());
        cases.push(ScenarioComparison { scenario_id: scenario.id.clone(), before: baseline, after: proposed, changed });
    }
    let complete = before.complete
        && after.complete
        && cases.iter().all(|case| {
            (case.before.is_some() || case.after.is_some())
                && case.before.as_ref().is_none_or(|inspection| inspection.gates.complete)
                && case.after.as_ref().is_none_or(|inspection| inspection.gates.complete)
                && case.before.as_ref().is_none_or(|inspection| inspection.cost.unresolved.is_empty())
                && case.after.as_ref().is_none_or(|inspection| inspection.cost.unresolved.is_empty())
                && case.before.as_ref().is_none_or(|inspection| inspection.lifecycle.unresolved.is_empty())
                && case.after.as_ref().is_none_or(|inspection| inspection.lifecycle.unresolved.is_empty())
        });
    Ok(Comparison { id: id.to_string(), before_revision: before.revision.clone(), after_revision: after.revision.clone(), complete, cases })
}
