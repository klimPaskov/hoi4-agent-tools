//! Dynamic scope pools: a declared catalogue of scope bindings filtered by a trigger and
//! enumerated or normalised exactly.
//!
//! Ported from `src/hoi4_agent_tools/probability/scope-pools.ts` (`evaluateScopePools`,
//! `parseFilter`, `filterSource`, `scopedScenario`, `candidateFor`, `poolWeight`,
//! `evaluatePool`), commit `a21e67d8`.
//!
//! The TypeScript copied the whole scenario once per pool candidate. The condition evaluator
//! never reads the pools, the uncertain inputs, the correlations or the schedule, so the copy
//! made here leaves them out and a pool of thousands of candidates stays linear.
//!
//! KNOWN DEFECT (kept for parity): the normalised probability of a pool candidate divides the
//! weight read back from its 18-place decimal text (`Rational.parse(weight.decimal)`), so a weight
//! such as 1/3 is truncated before the division.

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_engine::symbol_index::reader::{is_js_space, parse_clausewitz_detailed};
use serde_json::json;

use crate::definitions::Definitions;
use crate::model::{
    NumberOrText, PoolSelection, Provenance, RationalJson, Scenario, ScenarioScalar, ScenarioValue, ScopeBinding, ScopePool, ScopePoolAnalysis,
    ScopePoolCandidateAnalysis, SourceDocument, TriState, Unresolved,
};
use crate::pos::Positions;
use crate::rational::{Rational, sum_rationals};
use crate::scenario_state::{ScopeContext, root_scope_context, scoped_expression_value};
use crate::value_eval::{ValueSubject, evaluate_condition, numeric_scenario_value, unresolved};

/// `filterSource`: the text of the pool's `filter = { ... }` block.
fn filter_source(pool: &ScopePool) -> Option<String> {
    if let Some(trigger) = pool.filter.as_ref().and_then(|filter| filter.scripted_trigger.as_ref()) {
        return Some(format!("filter = {{ {trigger} = yes }}"));
    }
    let inline = pool.filter.as_ref()?.inline_clausewitz.as_ref()?.trim_matches(is_js_space);
    if starts_with_filter_assignment(inline) {
        return Some(inline.to_string());
    }
    Some(if inline.starts_with('{') { format!("filter = {inline}") } else { format!("filter = {{ {inline} }}") })
}

/// `/^filter\s*=/iu`.
fn starts_with_filter_assignment(text: &str) -> bool {
    let Some(head) = text.get(..6) else { return false };
    if !head.eq_ignore_ascii_case("filter") {
        return false;
    }
    text[6..].trim_start_matches(is_js_space).starts_with('=')
}

/// `scopedScenario`: the scenario a pool candidate is evaluated in. Its scope context is the
/// scenario root when the pool binds `ROOT`, else `THIS` under the original scenario's root.
fn scoped_scenario(base: &Scenario, pool: &ScopePool, binding: &ScopeBinding) -> Scenario {
    let bind_as = pool.bind_as.as_deref().unwrap_or("THIS");
    let mut selected = base.clone();
    if bind_as == "ROOT" {
        selected.actor = Some(binding.actor.clone().unwrap_or_else(|| binding.id.clone()));
        selected.state = binding.state.clone();
        if binding.flags.is_some() {
            selected.flags = binding.flags.clone();
        }
        if binding.event_targets.is_some() {
            selected.event_targets = binding.event_targets.clone();
        }
        let scopes = selected.scopes.get_or_insert_with(Default::default);
        scopes.insert("ROOT".to_string(), binding.clone());
        scopes.insert("THIS".to_string(), binding.clone());
        return selected;
    }
    let scopes = selected.scopes.get_or_insert_with(Default::default);
    scopes.insert("THIS".to_string(), binding.clone());
    scopes.insert(bind_as.to_string(), binding.clone());
    selected
}

/// A reference to a declared value that is present and not `null` (`??` skips both).
fn present(value: Option<&ScenarioValue>) -> Option<&ScenarioValue> {
    value.filter(|value| !matches!(value, ScenarioValue::Scalar(ScenarioScalar::Null)))
}

/// `poolWeight`: the weight of a binding, `None` when it cannot be resolved or is negative.
fn pool_weight(pool: &ScopePool, binding: &ScopeBinding, scenario: &Scenario) -> Option<Rational> {
    if pool.selection == PoolSelection::Uniform {
        return Some(Rational::one());
    }
    let default = NumberOrText::Number(1.0);
    let expression = binding.weight.as_ref().unwrap_or(&default);
    let direct = match expression {
        NumberOrText::Number(number) => Rational::from_f64(*number),
        NumberOrText::Text(text) => Rational::parse(text),
    };
    if let Some(direct) = direct {
        return if direct.is_negative() { None } else { Some(direct) };
    }
    let NumberOrText::Text(expression) = expression else { return None };
    let variable = format!("variable.{expression}");
    let value = present(binding.state.get(expression.as_str()))
        .or_else(|| present(binding.state.get(&variable)))
        .or_else(|| present(scoped_expression_value(scenario, expression)))
        .or_else(|| present(scenario.state.get(expression.as_str())))
        .or_else(|| present(scenario.state.get(&variable)));
    numeric_scenario_value(value).filter(|parsed| !parsed.is_negative())
}

/// The weight as the TypeScript read it back, from its 18-place decimal text.
fn weight_from_decimal(weight: &RationalJson) -> Rational {
    Rational::parse(&weight.0.to_decimal(18)).unwrap_or_else(|| weight.0.clone())
}

fn evaluate_pool(base: &Scenario, scenario: &Scenario, pool: &ScopePool, definitions: &Definitions<'_>) -> ScopePoolAnalysis {
    // parseFilter
    let source = filter_source(pool);
    let source_hash = hash_canonical(&match &source {
        Some(source) => json!({ "scenarioId": scenario.id, "poolId": pool.id, "source": source }),
        None => json!({ "scenarioId": scenario.id, "poolId": pool.id }),
    });
    let path = format!("scenario:{}/scope-pool:{}", scenario.id, pool.id);
    let mut filter_unresolved: Vec<Unresolved> = Vec::new();
    let filter_document = source.as_deref().map(|text| SourceDocument {
        path: &path,
        root_kind: "scenario".to_string(),
        load_order: 0,
        sha256: &source_hash,
        positions: Positions::new(text),
        document: parse_clausewitz_detailed(text, text.len(), None),
        ast_index: Default::default(),
    });
    let filter_block = filter_document.as_ref().and_then(|document| document.document.root.child_blocks("filter").next());
    if source.is_some() && filter_block.is_none() {
        let mut item = unresolved("SCOPE_POOL_FILTER_INVALID", format!("Scope pool {} filter does not contain a trigger block", pool.id));
        item.path = Some(pool.id.clone());
        filter_unresolved.push(item);
    }

    let mut bindings: Vec<&ScopeBinding> = pool.candidates.iter().collect();
    bindings.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    let mut candidates: Vec<ScopePoolCandidateAnalysis> = bindings
        .into_iter()
        .map(|binding| {
            let selected = scoped_scenario(base, pool, binding);
            let provenance = vec![Provenance {
                path: path.clone(),
                root_kind: "scenario".to_string(),
                load_order: 0,
                source_hash: source_hash.clone(),
                location: None,
                ast_path: None,
                symbol: Some(binding.id.clone()),
                helper_chain: None,
            }];
            let (state, mut candidate_unresolved, trace) = if filter_unresolved.is_empty() {
                let subject = ValueSubject { id: &binding.id, document: filter_document.as_ref(), provenance: &provenance };
                let evaluated = if pool.bind_as.as_deref() == Some("ROOT") {
                    evaluate_condition(filter_block, &selected, &subject, definitions, Some(&root_scope_context(&selected)))
                } else {
                    let root = root_scope_context(scenario);
                    evaluate_condition(filter_block, &selected, &subject, definitions, Some(&ScopeContext::bound("THIS", binding, Some(&root))))
                };
                (evaluated.state, evaluated.unresolved, evaluated.trace)
            } else {
                (TriState::Unresolved, filter_unresolved.clone(), Vec::new())
            };
            let weight = if pool.selection == PoolSelection::Enumeration { None } else { pool_weight(pool, binding, &selected) };
            if pool.selection != PoolSelection::Enumeration && weight.is_none() {
                let mut item = unresolved("SCOPE_POOL_WEIGHT_UNRESOLVED", format!("Scope pool {} candidate {} has an unresolved weight", pool.id, binding.id));
                item.path = Some(pool.id.clone());
                item.candidate_id = Some(binding.id.clone());
                let declared = match &binding.weight {
                    Some(NumberOrText::Number(number)) => crate::rational::json_number(*number),
                    Some(NumberOrText::Text(text)) => serde_json::Value::from(text.as_str()),
                    None => serde_json::Value::from(1),
                };
                let mut details = crate::model::Map::new();
                details.insert("weight".to_string(), declared);
                item.details = Some(details);
                candidate_unresolved.push(item);
            }
            ScopePoolCandidateAnalysis {
                id: binding.id.clone(),
                eligibility: state,
                weight: weight.map(RationalJson),
                conditional_probability: None,
                exact_conditional_probability: None,
                trace,
                unresolved: candidate_unresolved,
            }
        })
        .collect();

    let mut pool_unresolved: Vec<Unresolved> = filter_unresolved;
    pool_unresolved.extend(candidates.iter().flat_map(|candidate| candidate.unresolved.iter().cloned()));
    if pool.selection != PoolSelection::Enumeration && !pool.complete {
        let mut item = unresolved(
            "SCOPE_POOL_INCOMPLETE",
            format!("Scope pool {} can be enumerated, but normalized probabilities require a complete candidate catalog", pool.id),
        );
        item.path = Some(pool.id.clone());
        pool_unresolved.push(item);
    }
    let resolved = candidates
        .iter()
        .all(|candidate| candidate.eligibility != TriState::Unresolved && (pool.selection == PoolSelection::Enumeration || candidate.weight.is_some()));
    let eligible_weights: Vec<Rational> = candidates
        .iter()
        .filter(|candidate| candidate.eligibility == TriState::True)
        .filter_map(|candidate| candidate.weight.as_ref().map(weight_from_decimal))
        .collect();
    let total = sum_rationals(&eligible_weights);
    if pool.selection != PoolSelection::Enumeration && pool.complete && resolved && total.compare(&Rational::zero()).is_gt() {
        for candidate in &mut candidates {
            let probability = match (&candidate.eligibility, &candidate.weight) {
                (TriState::True, Some(weight)) => weight_from_decimal(weight).divide(&total).unwrap_or_else(Rational::zero),
                _ => Rational::zero(),
            };
            candidate.conditional_probability = Some(probability.to_number());
            candidate.exact_conditional_probability = Some(RationalJson(probability));
        }
    } else if pool.selection != PoolSelection::Enumeration && pool.complete && resolved && total.is_zero() {
        let mut item = unresolved("SCOPE_POOL_ZERO_TOTAL", format!("Scope pool {} has no positive eligible weight", pool.id));
        item.path = Some(pool.id.clone());
        pool_unresolved.push(item);
    }

    ScopePoolAnalysis {
        id: pool.id.clone(),
        bind_as: pool.bind_as.clone().unwrap_or_else(|| "THIS".to_string()),
        selection: pool.selection,
        pool_complete: pool.complete,
        eligible_candidate_ids: candidates.iter().filter(|candidate| candidate.eligibility == TriState::True).map(|candidate| candidate.id.clone()).collect(),
        unresolved_candidate_ids: candidates
            .iter()
            .filter(|candidate| candidate.eligibility == TriState::Unresolved || !candidate.unresolved.is_empty())
            .map(|candidate| candidate.id.clone())
            .collect(),
        pool_total: (pool.selection != PoolSelection::Enumeration && resolved).then_some(RationalJson(total)),
        candidates,
        unresolved: pool_unresolved,
    }
}

/// `evaluateScopePools`: every declared pool of the scenario, ordered by id.
pub fn evaluate_scope_pools(scenario: &Scenario, definitions: &Definitions<'_>) -> Vec<ScopePoolAnalysis> {
    let Some(pools) = scenario.scope_pools.as_ref() else { return Vec::new() };
    if pools.is_empty() {
        return Vec::new();
    }
    let mut base = scenario.clone();
    base.scope_pools = None;
    base.uncertain_inputs = None;
    base.correlations = None;
    base.schedule = None;
    let mut ordered: Vec<&ScopePool> = pools.iter().collect();
    ordered.sort_by(|left, right| compare_code_units(&left.id, &right.id));
    ordered.into_iter().map(|pool| evaluate_pool(&base, scenario, pool, definitions)).collect()
}
