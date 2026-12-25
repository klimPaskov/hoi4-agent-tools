//! Decision lifecycle: cooldowns, removal, mission timeouts and cancellation paths.
//!
//! Ported from `src/hoi4_agent_tools/decision/lifecycle.ts` (`inspectDecisionLifecycle`), commit
//! `a21e67d8`. Static lifecycle paths and durations, with no claim that a campaign reached them.

use hoi4_conditions::condition::TriggerEvaluation;
use hoi4_conditions::model::{Scenario, TriState};
use serde::Serialize;

use crate::evaluation::{evaluate_decision_field, guarded};
use crate::inventory::{DecisionKind, DecisionSource, Field, scalar};
use crate::shim::{resolve_number, serialize_evaluation_option};
use crate::snapshot::Snapshot;

/// `DecisionDuration`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Duration {
    pub expression: Option<String>,
    pub days: Option<f64>,
}

/// `DecisionLifecycleInspection`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleInspection {
    pub kind: DecisionKind,
    pub fire_only_once: Option<bool>,
    pub selectable_mission: Option<bool>,
    pub cooldown: Option<Duration>,
    pub removal: Option<Duration>,
    pub mission_timeout: Option<Duration>,
    pub has_activation: bool,
    pub has_completion_effect: bool,
    pub has_removal_trigger: bool,
    pub has_removal_effect: bool,
    pub has_cancellation_trigger: bool,
    pub has_cancellation_effect: bool,
    pub has_timeout_effect: bool,
    pub ignored_mission_visible: bool,
    #[serde(serialize_with = "serialize_evaluation_option")]
    pub removal_trigger: Option<TriggerEvaluation>,
    #[serde(serialize_with = "serialize_evaluation_option")]
    pub cancellation_trigger: Option<TriggerEvaluation>,
    pub cancel_if_not_visible: Option<bool>,
    pub visibility_cancellation: Option<TriState>,
    pub cancellation_trigger_state: TriState,
    pub unresolved: Vec<String>,
}

fn boolean(value: Option<&str>) -> Option<bool> {
    match value {
        Some("yes") => Some(true),
        Some("no") => Some(false),
        _ => None,
    }
}

/// `Number.isInteger`.
fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// JavaScript truthiness of an optional string: present and not empty.
fn truthy(value: Option<&str>) -> bool {
    value.is_some_and(|text| !text.is_empty())
}

fn duration(snapshot: &Snapshot<'_>, source: &DecisionSource<'_>, scenario: &Scenario, field: Field, unresolved: &mut Vec<String>) -> Option<Duration> {
    let entries = source.fields.get(field);
    if entries.is_empty() {
        return None;
    }
    if entries.len() > 1 {
        unresolved.push(format!("Multiple {} values in {}", field.name(), source.path));
    }
    let expression = scalar(entries.first().copied());
    let days = expression.and_then(|expression| resolve_number(expression, scenario, &snapshot.definitions, &source.path));
    let supported = days.is_some_and(|days| is_integer(days) && !(if field == Field::DaysRemove { days < -1.0 } else { days < 0.0 }));
    if !supported {
        unresolved.push(format!("{} is not a supported day count", field.name()));
    }
    Some(Duration { expression: expression.map(String::from), days })
}

/// `inspectDecisionLifecycle`.
pub fn inspect_decision_lifecycle(snapshot: &Snapshot<'_>, source: &DecisionSource<'_>, scenario: &Scenario) -> LifecycleInspection {
    let mut unresolved: Vec<String> = Vec::new();
    let fields = &source.fields;
    let fire_only_once_expression = scalar(fields.get(Field::FireOnlyOnce).first().copied());
    let selectable_expression = scalar(fields.get(Field::SelectableMission).first().copied());
    let fire_only_once = if fire_only_once_expression.is_none() { Some(false) } else { boolean(fire_only_once_expression) };
    let selectable_mission = if selectable_expression.is_none() { Some(false) } else { boolean(selectable_expression) };
    if fields.get(Field::FireOnlyOnce).len() > 1 || (truthy(fire_only_once_expression) && fire_only_once.is_none()) {
        unresolved.push("fire_only_once is repeated or not a recognized Boolean".into());
    }
    if fields.get(Field::SelectableMission).len() > 1 || (truthy(selectable_expression) && selectable_mission.is_none()) {
        unresolved.push("selectable_mission is repeated or not a recognized Boolean".into());
    }
    let cooldown = duration(snapshot, source, scenario, Field::DaysReEnable, &mut unresolved);
    let removal = duration(snapshot, source, scenario, Field::DaysRemove, &mut unresolved);
    let mission_timeout = duration(snapshot, source, scenario, Field::DaysMissionTimeout, &mut unresolved);
    let is_mission = source.kind == DecisionKind::Mission;
    if is_mission && mission_timeout.is_none() {
        unresolved.push("Mission classification has no timeout".into());
    }
    if !is_mission && !fields.get(Field::TimeoutEffect).is_empty() {
        unresolved.push("A non-mission declares timeout_effect".into());
    }
    let guarded_scenario = guarded(scenario);
    let removal_trigger = if fields.get(Field::RemoveTrigger).is_empty() {
        None
    } else {
        Some(evaluate_decision_field(&source.base, Field::RemoveTrigger, &guarded_scenario, snapshot))
    };
    let cancellation_trigger = if fields.get(Field::CancelTrigger).is_empty() {
        None
    } else {
        Some(evaluate_decision_field(&source.base, Field::CancelTrigger, &guarded_scenario, snapshot))
    };
    for result in [&removal_trigger, &cancellation_trigger].into_iter().flatten() {
        unresolved.extend(result.unresolved.iter().map(|finding| finding.message.clone()));
    }
    let cancel_expression = scalar(fields.get(Field::CancelIfNotVisible).first().copied());
    let cancel_if_not_visible = if cancel_expression.is_none() { Some(false) } else { boolean(cancel_expression) };
    if fields.get(Field::CancelIfNotVisible).len() > 1 || (cancel_expression.is_some() && cancel_if_not_visible.is_none()) {
        unresolved.push("cancel_if_not_visible is repeated or not a recognized Boolean".into());
    }
    if cancel_if_not_visible == Some(true) && is_mission {
        unresolved.push("cancel_if_not_visible on a mission has unsupported visibility semantics".into());
    }
    let visible = if cancel_if_not_visible == Some(true) && !is_mission {
        Some(evaluate_decision_field(&source.base, Field::Visible, &guarded_scenario, snapshot))
    } else {
        None
    };
    if let Some(visible) = &visible {
        unresolved.extend(visible.unresolved.iter().map(|finding| finding.message.clone()));
    }
    let visibility_cancellation = visible.as_ref().map(|visible| match visible.state {
        TriState::True => TriState::False,
        TriState::False => TriState::True,
        TriState::Unresolved => TriState::Unresolved,
    });
    let cancellation_states =
        [cancellation_trigger.as_ref().map_or(TriState::False, |trigger| trigger.state), visibility_cancellation.unwrap_or(TriState::False)];
    let cancellation_trigger_state = if cancellation_states.contains(&TriState::True) {
        TriState::True
    } else if cancellation_states.contains(&TriState::Unresolved) {
        TriState::Unresolved
    } else {
        TriState::False
    };
    LifecycleInspection {
        kind: source.kind,
        fire_only_once,
        selectable_mission: if is_mission { selectable_mission } else { None },
        cooldown,
        removal,
        mission_timeout,
        has_activation: !fields.get(Field::Activation).is_empty(),
        has_completion_effect: !fields.get(Field::CompleteEffect).is_empty(),
        has_removal_trigger: !fields.get(Field::RemoveTrigger).is_empty(),
        has_removal_effect: !fields.get(Field::RemoveEffect).is_empty(),
        has_cancellation_trigger: !fields.get(Field::CancelTrigger).is_empty(),
        has_cancellation_effect: !fields.get(Field::CancelEffect).is_empty(),
        has_timeout_effect: !fields.get(Field::TimeoutEffect).is_empty(),
        ignored_mission_visible: is_mission && !fields.get(Field::Visible).is_empty(),
        removal_trigger,
        cancellation_trigger,
        cancel_if_not_visible,
        visibility_cancellation,
        cancellation_trigger_state,
        unresolved,
    }
}
