//! Decision cost and direct payment evidence.
//!
//! Ported from `src/hoi4_agent_tools/decision/cost.ts` (`directPayments`, `inspectDecisionCost`),
//! commit `a21e67d8`. Cost and payment evidence is source-bounded; a custom cost is never treated
//! as an automatic payment.

use hoi4_conditions::condition::{TriggerEvaluation, node_location};
use hoi4_conditions::model::{Scenario, TriState, Unresolved};
use serde::Serialize;
use serde_json::Value;

use crate::inventory::{DecisionSource, Field, block_value, scalar};
use crate::shim::{evaluate_block, plain, provenance, resolve_number};
use crate::snapshot::Snapshot;

/// `DecisionPaymentEffect`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PaymentEffect {
    pub resource: String,
    pub amount: Option<f64>,
    pub operation: &'static str,
    pub scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostKind {
    None,
    EnginePoliticalPower,
    Custom,
    Invalid,
}

/// `DecisionCostInspection`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostInspection {
    pub kind: CostKind,
    pub expression: Option<String>,
    pub amount: Option<f64>,
    pub affordable: TriState,
    pub payment_effects: Vec<PaymentEffect>,
    pub conditional_or_helper_effects: Vec<String>,
    pub unresolved: Vec<Unresolved>,
}

fn finding(source: &DecisionSource<'_>, message: &str) -> Unresolved {
    Unresolved {
        code: "DECISION_COST_UNRESOLVED".into(),
        message: message.to_string(),
        path: None,
        candidate_id: Some(source.id.clone()),
        provenance: Some(provenance(source)),
        details: None,
    }
}

struct Payments {
    payment_effects: Vec<PaymentEffect>,
    conditional_or_helper_effects: Vec<String>,
}

fn direct_payments(snapshot: &Snapshot<'_>, source: &DecisionSource<'_>, scenario: &Scenario) -> Payments {
    let mut payment_effects: Vec<PaymentEffect> = Vec::new();
    let mut conditional_or_helper_effects: Vec<String> = Vec::new();
    for effect in source.fields.get(Field::CompleteEffect) {
        let Some(block) = block_value(Some(effect)) else {
            conditional_or_helper_effects.push("malformed complete_effect".into());
            continue;
        };
        for entry in block.assignments() {
            let key: &str = &entry.key.value;
            let mut resource: Option<String> = None;
            let mut operation: Option<&'static str> = None;
            let mut expression: Option<&str> = None;
            if key == "add_political_power" || key == "add_command_power" {
                resource = Some(key[4..].to_string());
                operation = Some("add");
                expression = scalar(Some(entry));
            } else if key == "add_to_variable" || key == "subtract_from_variable" {
                if let Some(inner) = block_value(Some(entry)) {
                    let values: Vec<_> = inner.assignments().filter(|field| field.key.value != "tooltip").collect();
                    if values.len() == 1 {
                        resource = Some(format!("variable.{}", values[0].key.value));
                        operation = Some(if key == "add_to_variable" { "add" } else { "subtract" });
                        expression = scalar(Some(values[0]));
                    }
                }
            }
            if let (Some(resource), Some(operation)) = (resource, operation) {
                let amount = expression.and_then(|expression| resolve_number(expression, scenario, &snapshot.definitions, &source.path));
                let normalized = match amount {
                    Some(amount) if amount < 0.0 => {
                        if operation == "add" {
                            "subtract"
                        } else {
                            "add"
                        }
                    }
                    _ => operation,
                };
                payment_effects.push(PaymentEffect {
                    resource,
                    amount: amount.map(f64::abs),
                    operation: normalized,
                    scope: "ROOT",
                    location: Some(node_location(source.document, entry.key.start, entry.end(), Some(key))),
                });
                if amount.is_none() {
                    conditional_or_helper_effects.push(format!("dynamic payment: {key}"));
                }
            } else if matches!(key, "add_political_power" | "add_command_power" | "add_to_variable" | "subtract_from_variable") {
                conditional_or_helper_effects.push(format!("unparsed payment: {key}"));
            } else if snapshot.scripted_effects.contains(key)
                || ["if", "else_if", "else", "random", "random_list", "ROOT", "FROM", "meta_effect"].contains(&key)
            {
                conditional_or_helper_effects.push(key.to_string());
            }
        }
    }
    Payments { payment_effects, conditional_or_helper_effects }
}

/// `inspectDecisionCost`.
pub fn inspect_decision_cost(snapshot: &Snapshot<'_>, source: &DecisionSource<'_>, scenario: &Scenario) -> CostInspection {
    let base = direct_payments(snapshot, source, scenario);
    let cost = source.fields.get(Field::Cost);
    let custom = source.fields.get(Field::CustomCostTrigger);
    let mut findings: Vec<Unresolved> = Vec::new();
    let mut seen_deductions: Vec<&str> = Vec::new();
    for deduction in base.payment_effects.iter().filter(|effect| effect.operation == "subtract") {
        if seen_deductions.contains(&deduction.resource.as_str()) {
            findings.push(finding(source, &format!("Multiple direct payments deduct {}", deduction.resource)));
        }
        seen_deductions.push(&deduction.resource);
    }
    let result =
        |kind: CostKind, expression: Option<String>, amount: Option<f64>, affordable: TriState, unresolved: Vec<Unresolved>, base: Payments| CostInspection {
            kind,
            expression,
            amount,
            affordable,
            payment_effects: base.payment_effects,
            conditional_or_helper_effects: base.conditional_or_helper_effects,
            unresolved,
        };
    if cost.len() > 1 || custom.len() > 1 || (!cost.is_empty() && !custom.is_empty()) {
        findings.push(finding(source, "Conflicting or repeated decision cost declarations"));
        return result(CostKind::Invalid, None, None, TriState::Unresolved, findings, base);
    }
    if cost.len() == 1 {
        if base.payment_effects.iter().any(|effect| effect.operation == "subtract" && effect.resource == "political_power") {
            findings.push(finding(source, "Engine political-power cost also has an explicit political-power deduction"));
        }
        let expression = scalar(Some(cost[0]));
        let amount = expression.and_then(|expression| resolve_number(expression, scenario, &snapshot.definitions, &source.path));
        let political_power = resolve_number("political_power", scenario, &snapshot.definitions, &source.path);
        if amount.is_none_or(|amount| amount < 0.0) {
            findings.push(finding(source, "Engine political-power cost is not a resolved nonnegative number"));
        }
        if political_power.is_none() {
            findings.push(finding(source, "Scenario does not declare current political power"));
        }
        let affordable = match (amount, political_power) {
            (Some(amount), Some(power)) if amount >= 0.0 => {
                if power >= amount {
                    TriState::True
                } else {
                    TriState::False
                }
            }
            _ => TriState::Unresolved,
        };
        return result(CostKind::EnginePoliticalPower, expression.map(String::from), amount, affordable, findings, base);
    }
    if custom.len() == 1 {
        let evaluated: TriggerEvaluation = match block_value(Some(custom[0])) {
            Some(trigger) => {
                let mut guarded = scenario.clone();
                guarded.closed_flags = Some(scenario.closed_flags.unwrap_or(false));
                evaluate_block(Some(trigger), &guarded, source, &snapshot.definitions)
            }
            None => plain(TriState::Unresolved, vec![finding(source, "custom_cost_trigger is not a block")]),
        };
        findings.extend(evaluated.unresolved.iter().cloned());
        if !base.conditional_or_helper_effects.is_empty() {
            findings.push(finding(source, "Custom payment crosses a conditional, helper, dynamic, or unparsed effect path"));
        }
        if base.payment_effects.is_empty() && base.conditional_or_helper_effects.is_empty() {
            findings.push(finding(source, "Custom cost has no recognized direct payment effect; other effect semantics remain unverified"));
        }
        let expression = scalar(source.fields.get(Field::CustomCostText).first().copied()).map(String::from);
        return result(CostKind::Custom, expression, None, evaluated.state, findings, base);
    }
    result(CostKind::None, None, Some(0.0), TriState::True, findings, base)
}
