//! Scope contexts and declared scenario state.
//!
//! Ported from `src/hoi4_agent_tools/core/scenario-state.ts` (`rootScopeContext`,
//! `resolveScopeContext`, `scopeStateValue`, `rootStateValue`, `scopeIdentity`,
//! `scopedExpressionValue`), `src/hoi4_agent_tools/probability/scenario-state.ts`
//! (`scenarioPathValue`, `withScenarioPathValue`) and `scenarioFromProbability` of
//! `src/hoi4_agent_tools/core/scenario-model.ts`, commit `a21e67d8`.
//!
//! Differences from the TypeScript, none of which changes an answer:
//! - A [`ScopeContext`] borrows the scenario instead of copying its state: the root binding views the
//!   scenario's own `state`, `flags` and `eventTargets`. Its parent chain is shared with an `Arc`.
//! - A TypeScript `unknown` state value is `Option<&ScenarioValue>`; `None` is `undefined` and
//!   `Some(Scalar(Null))` is `null`.
//! - `Object.entries` and `Object.values` list integer-like keys first and in ascending order; the
//!   [`js_entries`] helper reproduces that for the scope maps.
//! - `scenarioFromProbability` returns a [`Scenario`] holding only the shared fields. The
//!   `scopeCatalogs` of the TypeScript `SharedScenario` are used by the mechanic interpreter only and are
//!   not ported (see [`scope_catalog_members`]).
//! - `withScenarioPathValue` has an in-place variant, [`set_scenario_path_value`], for sweeps that
//!   change one input many times.

use std::borrow::Cow;
use std::sync::Arc;

use crate::model::{Map, NumberOrText, Scenario, ScenarioValue, ScopeBinding, ScopeType};

/// A scope binding seen by the evaluator: a declared [`ScopeBinding`], the scenario root or a
/// binding made up for an event target or a state id. `state: None` is an empty state.
#[derive(Clone, Debug)]
pub struct BindingView<'s> {
    pub id: Cow<'s, str>,
    pub scope_type: Option<ScopeType>,
    pub actor: Option<Cow<'s, str>>,
    pub state: Option<&'s Map<ScenarioValue>>,
    pub flags: Option<&'s [String]>,
    pub event_targets: Option<&'s Map<String>>,
    pub weight: Option<&'s NumberOrText>,
}

impl<'s> BindingView<'s> {
    pub fn from_binding(binding: &'s ScopeBinding) -> Self {
        BindingView {
            id: Cow::Borrowed(&binding.id),
            scope_type: binding.scope_type,
            actor: binding.actor.as_deref().map(Cow::Borrowed),
            state: Some(&binding.state),
            flags: binding.flags.as_deref(),
            event_targets: binding.event_targets.as_ref(),
            weight: binding.weight.as_ref(),
        }
    }

    /// `Object.hasOwn(binding.state, key)`.
    pub fn has_state(&self, key: &str) -> bool {
        self.state.is_some_and(|state| state.contains_key(key))
    }

    /// `binding.state[key]` for an own key.
    pub fn state_get(&self, key: &str) -> Option<&'s ScenarioValue> {
        self.state.and_then(|state| state.get(key))
    }
}

/// `ConditionScopeContext`: the scope expression that led here, its binding and the scope it was
/// reached from.
#[derive(Clone, Debug)]
pub struct ScopeContext<'s> {
    pub expression: String,
    pub binding: BindingView<'s>,
    pub parent: Option<Arc<ScopeContext<'s>>>,
}

/// The TypeScript `ProbabilityScopeContext` alias.
pub type ProbabilityScopeContext<'s> = ScopeContext<'s>;

impl<'s> ScopeContext<'s> {
    /// A context for a declared binding reached from `parent` through `expression`.
    pub fn bound(expression: &str, binding: &'s ScopeBinding, parent: Option<&ScopeContext<'s>>) -> Self {
        ScopeContext { expression: expression.to_string(), binding: BindingView::from_binding(binding), parent: parent.map(|p| Arc::new(p.clone())) }
    }

    /// The TypeScript `{ ...context, parent }`.
    pub fn with_parent(mut self, parent: &ScopeContext<'s>) -> Self {
        self.parent = Some(Arc::new(parent.clone()));
        self
    }
}

/// Own entries in the order `Object.entries` lists them: array-index keys ascending, then the others
/// in insertion order.
pub fn js_entries<V>(map: &Map<V>) -> Vec<(&String, &V)> {
    let mut indexed: Vec<(u32, &String, &V)> = Vec::new();
    let mut others: Vec<(&String, &V)> = Vec::new();
    for (key, value) in map {
        match array_index(key) {
            Some(index) => indexed.push((index, key, value)),
            None => others.push((key, value)),
        }
    }
    indexed.sort_by_key(|(index, _, _)| *index);
    indexed.into_iter().map(|(_, key, value)| (key, value)).chain(others).collect()
}

/// The value of a JavaScript array-index key (`"0"` to `"4294967294"`, no leading zero).
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u64 = key.parse().ok()?;
    (value < u64::from(u32::MAX)).then_some(value as u32)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text.slice(from)` in UTF-16 code units.
fn slice_from_units(text: &str, from: usize) -> String {
    if text.is_ascii() {
        return text.get(from..).unwrap_or("").to_string();
    }
    String::from_utf16_lossy(&text.encode_utf16().skip(from).collect::<Vec<_>>())
}

fn starts_with_insensitive(text: &str, prefix: &str) -> bool {
    text.to_lowercase().starts_with(&prefix.to_lowercase())
}

/// `caseInsensitiveEntry`: the exact key, else the first key equal after lower-casing.
fn case_insensitive_entry<'m, V>(record: Option<&'m Map<V>>, key: &str) -> Option<&'m V> {
    let record = record?;
    if let Some(value) = record.get(key) {
        return Some(value);
    }
    let normalized = key.to_lowercase();
    js_entries(record).into_iter().find(|(candidate, _)| candidate.to_lowercase() == normalized).map(|(_, value)| value)
}

/// `rootScopeContext`: the scenario's own state under the expression `ROOT`.
pub fn root_scope_context(scenario: &Scenario) -> ScopeContext<'_> {
    ScopeContext {
        expression: "ROOT".to_string(),
        binding: BindingView {
            id: Cow::Borrowed(scenario.actor.as_deref().unwrap_or("ROOT")),
            scope_type: None,
            actor: scenario.actor.as_deref().map(Cow::Borrowed),
            state: Some(&scenario.state),
            flags: scenario.flags.as_deref(),
            event_targets: scenario.event_targets.as_ref(),
            weight: None,
        },
        parent: None,
    }
}

fn explicit_scope<'s>(scenario: &'s Scenario, expression: &str, parent: &ScopeContext<'s>) -> Option<ScopeContext<'s>> {
    let binding = case_insensitive_entry(scenario.scopes.as_ref(), expression)?;
    Some(ScopeContext { expression: expression.to_string(), binding: BindingView::from_binding(binding), parent: Some(Arc::new(parent.clone())) })
}

/// `/^[1-9][0-9]*$/u`.
pub fn is_positive_integer_text(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'1'..=b'9')) && bytes.all(|b| b.is_ascii_digit())
}

/// The name of `/^(?:event_target|scope):(.+)$/iu`, when the expression matches it.
fn event_target_name(expression: &str) -> Option<&str> {
    let rest = ["event_target:", "scope:"].iter().find_map(|prefix| {
        let head = expression.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix).then(|| &expression[prefix.len()..])
    })?;
    (!rest.is_empty() && !rest.chars().any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))).then_some(rest)
}

/// `resolveScopeContext`: the context an expression such as `ROOT`, `PREV`, `FROM.owner`, a state id
/// or `event_target:name` leads to from `current`.
pub fn resolve_scope_context<'s>(scenario: &'s Scenario, expression: &str, current: &ScopeContext<'s>) -> Option<ScopeContext<'s>> {
    let upper = expression.to_uppercase();
    if upper == "ROOT" {
        return Some(if current.expression == "ROOT" { current.clone() } else { root_scope_context(scenario).with_parent(current) });
    }
    if upper == "THIS" {
        return Some(current.clone());
    }
    if upper == "PREV" {
        return match &current.parent {
            Some(parent) => Some((**parent).clone()),
            None => explicit_scope(scenario, expression, current),
        };
    }

    let chained =
        if current.expression == "ROOT" || current.expression == "THIS" { expression.to_string() } else { format!("{}.{}", current.expression, expression) };
    if let Some(found) = explicit_scope(scenario, &chained, current) {
        return Some(found);
    }
    if let Some(found) = explicit_scope(scenario, expression, current) {
        return Some(found);
    }
    if is_positive_integer_text(expression) && scenario.controls.as_ref().is_some_and(|controls| controls.contains_key(expression)) {
        return Some(ScopeContext {
            expression: expression.to_string(),
            binding: BindingView {
                id: Cow::Owned(expression.to_string()),
                scope_type: Some(ScopeType::State),
                actor: None,
                state: None,
                flags: None,
                event_targets: None,
                weight: None,
            },
            parent: Some(Arc::new(current.clone())),
        });
    }

    let name = event_target_name(expression)?;
    let target_id = case_insensitive_entry(current.binding.event_targets, name).or_else(|| case_insensitive_entry(scenario.event_targets.as_ref(), name))?;
    let declared = scenario.scopes.as_ref().and_then(|scopes| {
        js_entries(scopes)
            .into_iter()
            .map(|(_, binding)| binding)
            .find(|binding| binding.id == *target_id || binding.actor.as_deref() == Some(target_id.as_str()))
    });
    let binding = match declared {
        Some(binding) => BindingView::from_binding(binding),
        None => BindingView {
            id: Cow::Owned(target_id.clone()),
            scope_type: None,
            actor: Some(Cow::Owned(target_id.clone())),
            state: None,
            flags: None,
            event_targets: None,
            weight: None,
        },
    };
    Some(ScopeContext { expression: expression.to_string(), binding, parent: Some(Arc::new(current.clone())) })
}

/// A state map's own value for `key`, else for `trigger.<key>`.
fn state_with_trigger_prefix<'s>(state: &'s Map<ScenarioValue>, key: &str) -> Option<&'s ScenarioValue> {
    if let Some(value) = state.get(key) {
        return Some(value);
    }
    state.get(&format!("trigger.{key}"))
}

/// `scopeStateValue`: the declared value of `key` in the current scope (the scenario's state too at
/// the root).
pub fn scope_state_value<'s>(scenario: &'s Scenario, key: &str, current: &ScopeContext<'s>) -> Option<&'s ScenarioValue> {
    if let Some(state) = current.binding.state
        && let Some(value) = state_with_trigger_prefix(state, key)
    {
        return Some(value);
    }
    if current.expression != "ROOT" {
        return None;
    }
    state_with_trigger_prefix(&scenario.state, key)
}

/// `rootStateValue`.
pub fn root_state_value<'s>(scenario: &'s Scenario, key: &str) -> Option<&'s ScenarioValue> {
    state_with_trigger_prefix(&scenario.state, key)
}

/// `scopeIdentity`: the actor of the binding, else its id.
pub fn scope_identity<'a>(current: &'a ScopeContext<'_>) -> &'a str {
    current.binding.actor.as_deref().unwrap_or(&current.binding.id)
}

/// The scopes sorted by key length (UTF-16 units) descending; ties keep `Object.entries` order.
fn scopes_longest_first(scopes: &Map<ScopeBinding>) -> Vec<(&String, &ScopeBinding)> {
    let mut entries = js_entries(scopes);
    entries.sort_by_key(|(key, _)| std::cmp::Reverse(utf16_len(key)));
    entries
}

fn strip_state_prefix(key: String) -> String {
    key.strip_prefix("state.").map(str::to_string).unwrap_or(key)
}

/// `scopedExpressionValue`: the value a `<scope>.<key>`, `scope.<scope>.<key>` or
/// `scopes.<scope>.<key>` expression names in a declared scope binding.
pub fn scoped_expression_value<'s>(scenario: &'s Scenario, expression: &str) -> Option<&'s ScenarioValue> {
    let scopes = scopes_longest_first(scenario.scopes.as_ref()?);
    for (scope, binding) in scopes {
        for prefix in [format!("{scope}."), format!("scope.{scope}."), format!("scopes.{scope}.")] {
            if !starts_with_insensitive(expression, &prefix) {
                continue;
            }
            let key = strip_state_prefix(slice_from_units(expression, utf16_len(&prefix)));
            if let Some(value) = binding.state.get(&key) {
                return Some(value);
            }
            if let Some(value) = binding.state.get(&format!("variable.{key}")) {
                return Some(value);
            }
        }
    }
    None
}

/// `scenarioPathValue`: a declared value by path, from a scope binding, a scope pool candidate or
/// the root state.
pub fn scenario_path_value<'s>(scenario: &'s Scenario, path: &str) -> Option<&'s ScenarioValue> {
    if let Some(scoped) = scoped_expression_value(scenario, path) {
        return Some(scoped);
    }
    if path.starts_with("scopePools.") {
        for pool in scenario.scope_pools.iter().flatten() {
            let pool_prefix = format!("scopePools.{}.", pool.id);
            if !path.starts_with(&pool_prefix) {
                continue;
            }
            for candidate in &pool.candidates {
                let candidate_prefix = format!("{pool_prefix}{}.", candidate.id);
                if !path.starts_with(&candidate_prefix) {
                    continue;
                }
                let key = strip_state_prefix(path[candidate_prefix.len()..].to_string());
                if let Some(value) = candidate.state.get(&key) {
                    return Some(value);
                }
            }
        }
    }
    root_state_value(scenario, path)
}

fn update_scope_state(scenario: &mut Scenario, path: &str, value: &ScenarioValue) -> bool {
    let Some(scopes) = scenario.scopes.as_ref() else {
        return false;
    };
    let mut found: Option<(String, String)> = None;
    'search: for (scope, _) in scopes_longest_first(scopes) {
        for prefix in [format!("scope.{scope}."), format!("scopes.{scope}.")] {
            if !starts_with_insensitive(path, &prefix) {
                continue;
            }
            found = Some((scope.clone(), strip_state_prefix(slice_from_units(path, utf16_len(&prefix)))));
            break 'search;
        }
    }
    let Some((scope, key)) = found else {
        return false;
    };
    if let Some(binding) = scenario.scopes.as_mut().and_then(|scopes| scopes.get_mut(&scope)) {
        binding.state.insert(key, value.clone());
    }
    true
}

fn update_pool_candidate_state(scenario: &mut Scenario, path: &str, value: &ScenarioValue) -> bool {
    if !path.starts_with("scopePools.") {
        return false;
    }
    let Some(pools) = scenario.scope_pools.as_mut() else {
        return false;
    };
    for pool in pools.iter_mut() {
        let pool_prefix = format!("scopePools.{}.", pool.id);
        if !path.starts_with(&pool_prefix) {
            continue;
        }
        for candidate in pool.candidates.iter_mut() {
            let candidate_prefix = format!("{pool_prefix}{}.", candidate.id);
            if !path.starts_with(&candidate_prefix) {
                continue;
            }
            let key = strip_state_prefix(path[candidate_prefix.len()..].to_string());
            candidate.state.insert(key, value.clone());
            return true;
        }
    }
    false
}

/// `withScenarioPathValue`, in place: a scope binding's state, else a scope pool candidate's state,
/// else the root state receives `value` at `path`.
pub fn set_scenario_path_value(scenario: &mut Scenario, path: &str, value: &ScenarioValue) {
    if update_scope_state(scenario, path, value) || update_pool_candidate_state(scenario, path, value) {
        return;
    }
    scenario.state.insert(path.to_string(), value.clone());
}

/// `withScenarioPathValue`: a copy of the scenario with one declared value changed.
pub fn with_scenario_path_value(scenario: &Scenario, path: &str, value: &ScenarioValue) -> Scenario {
    let mut copy = scenario.clone();
    set_scenario_path_value(&mut copy, path, value);
    copy
}

/// `scenarioFromProbability`: the shared condition fields of a probability scenario, with the closed
/// flag catalog probability scenarios always declare. Pools, uncertainty, correlations and the
/// schedule stay with the probability analyzer.
pub fn scenario_from_probability(base: &Scenario) -> Scenario {
    Scenario {
        id: base.id.clone(),
        label: None,
        prevalence: None,
        actor: base.actor.clone(),
        date: base.date.clone(),
        controls: base.controls.clone(),
        state: base.state.clone(),
        flags: base.flags.clone(),
        global_flags: None,
        event_targets: base.event_targets.clone(),
        scopes: base.scopes.clone(),
        scope_pools: None,
        candidate_overrides: base.candidate_overrides.clone(),
        uncertain_inputs: None,
        correlations: None,
        schedule: None,
        closed_flags: Some(true),
    }
}

/// The `scopeCatalogs` member lists `scenarioFromProbability` derives from the scope pools: pool id,
/// whether the pool is complete and its candidate ids.
pub fn scope_catalog_members(base: &Scenario) -> Vec<(String, bool, Vec<String>)> {
    base.scope_pools
        .iter()
        .flatten()
        .map(|pool| (pool.id.clone(), pool.complete, pool.candidates.iter().map(|candidate| candidate.id.clone()).collect()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PoolSelection, ScenarioScalar, ScopePool};

    fn number(value: f64) -> ScenarioValue {
        ScenarioValue::Scalar(ScenarioScalar::Number(value))
    }

    fn text(value: &str) -> ScenarioValue {
        ScenarioValue::Scalar(ScenarioScalar::Text(value.to_string()))
    }

    fn binding(id: &str, state: &[(&str, ScenarioValue)]) -> ScopeBinding {
        ScopeBinding {
            id: id.to_string(),
            scope_type: None,
            actor: None,
            state: state.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            flags: None,
            event_targets: None,
            weight: None,
        }
    }

    fn scenario(state: &[(&str, ScenarioValue)]) -> Scenario {
        Scenario {
            id: "case".into(),
            label: Some("label".into()),
            prevalence: Some(0.5),
            actor: None,
            date: None,
            controls: None,
            state: state.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            flags: None,
            global_flags: Some(vec!["g".into()]),
            event_targets: None,
            scopes: None,
            scope_pools: None,
            candidate_overrides: None,
            uncertain_inputs: None,
            correlations: None,
            schedule: None,
            closed_flags: None,
        }
    }

    fn with_scopes(mut base: Scenario, scopes: Vec<(&str, ScopeBinding)>) -> Scenario {
        base.scopes = Some(scopes.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
        base
    }

    #[test]
    fn root_context_views_the_scenario_and_names_the_actor() {
        let mut base = scenario(&[("a", number(1.0))]);
        assert_eq!(root_scope_context(&base).binding.id, "ROOT");
        base.actor = Some("GER".into());
        let root = root_scope_context(&base);
        assert_eq!((root.expression.as_str(), root.binding.id.as_ref(), scope_identity(&root)), ("ROOT", "GER", "GER"));
        assert_eq!(scope_state_value(&base, "a", &root), Some(&number(1.0)));
    }

    #[test]
    fn state_lookup_falls_back_to_trigger_prefix_and_is_scoped() {
        let base = with_scopes(
            scenario(&[("trigger.t", number(4.0)), ("a", number(1.0))]),
            vec![("FROM", binding("target", &[("a", number(2.0)), ("trigger.u", number(7.0))]))],
        );
        let root = root_scope_context(&base);
        assert_eq!(scope_state_value(&base, "t", &root), Some(&number(4.0)));
        assert_eq!(root_state_value(&base, "t"), Some(&number(4.0)));
        let from = resolve_scope_context(&base, "FROM", &root).unwrap();
        assert_eq!(scope_state_value(&base, "a", &from), Some(&number(2.0)));
        assert_eq!(scope_state_value(&base, "u", &from), Some(&number(7.0)));
        // A non-root scope never borrows the scenario's own values.
        assert_eq!(scope_state_value(&base, "t", &from), None);
    }

    #[test]
    fn root_this_and_prev_follow_the_chain() {
        let base = with_scopes(scenario(&[("a", number(1.0))]), vec![("FROM", binding("target", &[("a", number(2.0))]))]);
        let root = root_scope_context(&base);
        let from = resolve_scope_context(&base, "FROM", &root).unwrap();
        assert_eq!(resolve_scope_context(&base, "this", &from).unwrap().expression, "FROM");
        assert_eq!(resolve_scope_context(&base, "prev", &from).unwrap().expression, "ROOT");
        assert_eq!(resolve_scope_context(&base, "root", &from).unwrap().expression, "ROOT");
        assert_eq!(resolve_scope_context(&base, "ROOT", &root).unwrap().expression, "ROOT");
        // PREV from the root has no parent and no declared scope of that name.
        assert!(resolve_scope_context(&base, "PREV", &root).is_none());
        let back = resolve_scope_context(&base, "ROOT", &from).unwrap();
        assert_eq!(back.parent.as_ref().unwrap().expression, "FROM");
    }

    #[test]
    fn named_scopes_chain_from_the_current_scope_and_match_case_insensitively() {
        let base = with_scopes(
            scenario(&[]),
            vec![("FROM", binding("target", &[])), ("FROM.owner", binding("owner", &[("a", number(3.0))])), ("Owner", binding("direct", &[]))],
        );
        let root = root_scope_context(&base);
        let from = resolve_scope_context(&base, "from", &root).unwrap();
        assert_eq!(from.binding.id, "target");
        let owner = resolve_scope_context(&base, "owner", &from).unwrap();
        assert_eq!(owner.binding.id, "owner");
        assert_eq!(resolve_scope_context(&base, "owner", &root).unwrap().binding.id, "direct");
        assert!(resolve_scope_context(&base, "nobody", &root).is_none());
    }

    #[test]
    fn state_ids_with_a_declared_controller_become_state_scopes() {
        let mut base = scenario(&[]);
        base.controls = Some([("87".to_string(), "GER".to_string())].into_iter().collect());
        let root = root_scope_context(&base);
        let state = resolve_scope_context(&base, "87", &root).unwrap();
        assert_eq!((state.binding.id.as_ref(), state.binding.scope_type), ("87", Some(ScopeType::State)));
        assert!(resolve_scope_context(&base, "88", &root).is_none());
        assert!(resolve_scope_context(&base, "087", &root).is_none());
    }

    #[test]
    fn event_targets_resolve_to_declared_or_made_up_bindings() {
        let mut base = with_scopes(scenario(&[]), vec![("neighbour", ScopeBinding { actor: Some("POL".into()), ..binding("n", &[("a", number(5.0))]) })]);
        base.event_targets = Some([("chosen".to_string(), "POL".to_string()), ("other".to_string(), "FRA".to_string())].into_iter().collect());
        let root = root_scope_context(&base);
        let declared = resolve_scope_context(&base, "event_target:Chosen", &root).unwrap();
        assert_eq!((declared.binding.id.as_ref(), declared.expression.as_str()), ("n", "event_target:Chosen"));
        let made_up = resolve_scope_context(&base, "SCOPE:other", &root).unwrap();
        assert_eq!((made_up.binding.id.as_ref(), scope_identity(&made_up)), ("FRA", "FRA"));
        assert!(resolve_scope_context(&base, "event_target:missing", &root).is_none());
        assert!(resolve_scope_context(&base, "event_target:", &root).is_none());
    }

    #[test]
    fn scoped_expressions_prefer_the_longest_scope_and_read_variables() {
        let base = with_scopes(
            scenario(&[]),
            vec![("FROM", binding("t", &[("x", number(1.0))])), ("FROM.owner", binding("o", &[("x", number(2.0)), ("variable.y", number(9.0))]))],
        );
        assert_eq!(scoped_expression_value(&base, "FROM.owner.x"), Some(&number(2.0)));
        assert_eq!(scoped_expression_value(&base, "from.x"), Some(&number(1.0)));
        assert_eq!(scoped_expression_value(&base, "scope.FROM.owner.state.x"), Some(&number(2.0)));
        assert_eq!(scoped_expression_value(&base, "scopes.FROM.owner.y"), Some(&number(9.0)));
        assert_eq!(scoped_expression_value(&base, "FROM.missing"), None);
        assert_eq!(scoped_expression_value(&base, "other.x"), None);
    }

    #[test]
    fn integer_like_scope_keys_list_first_as_object_entries_does() {
        let map: Map<u8> = [("b", 1), ("10", 2), ("a", 3), ("2", 4), ("01", 5)].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let keys: Vec<&str> = js_entries(&map).into_iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["2", "10", "b", "a", "01"]);
    }

    fn pooled() -> Scenario {
        let mut base = scenario(&[("value", number(3.0))]);
        base.scope_pools = Some(vec![ScopePool {
            id: "countries".into(),
            bind_as: None,
            selection: PoolSelection::Enumeration,
            complete: true,
            filter: None,
            candidates: vec![binding("A", &[]), binding("B", &[])],
        }]);
        base
    }

    #[test]
    fn path_values_read_scopes_pool_candidates_and_the_root() {
        let mut base = with_scopes(pooled(), vec![("FROM", binding("t", &[("x", number(1.0))]))]);
        base.scope_pools.as_mut().unwrap()[0].candidates[1].state.insert("rank".into(), number(8.0));
        assert_eq!(scenario_path_value(&base, "FROM.x"), Some(&number(1.0)));
        assert_eq!(scenario_path_value(&base, "scopePools.countries.B.state.rank"), Some(&number(8.0)));
        assert_eq!(scenario_path_value(&base, "scopePools.countries.B.rank"), Some(&number(8.0)));
        assert_eq!(scenario_path_value(&base, "scopePools.countries.A.rank"), None);
        assert_eq!(scenario_path_value(&base, "value"), Some(&number(3.0)));
    }

    #[test]
    fn writing_a_path_value_changes_a_copy_in_the_place_the_path_names() {
        let base = with_scopes(pooled(), vec![("FROM", binding("t", &[("x", number(1.0))]))]);
        let scoped = with_scenario_path_value(&base, "scope.from.state.x", &number(5.0));
        assert_eq!(scoped.scopes.as_ref().unwrap()["FROM"].state["x"], number(5.0));
        let pooled_write = with_scenario_path_value(&base, "scopePools.countries.A.state.rank", &text("high"));
        assert_eq!(pooled_write.scope_pools.as_ref().unwrap()[0].candidates[0].state["rank"], text("high"));
        let root = with_scenario_path_value(&base, "value", &number(9.0));
        assert_eq!(root.state["value"], number(9.0));
        // An unknown pool or scope path is written to the root state under the whole path.
        let unknown = with_scenario_path_value(&base, "scopePools.countries.Z.rank", &number(1.0));
        assert_eq!(unknown.state["scopePools.countries.Z.rank"], number(1.0));
        // The source is untouched.
        assert_eq!(base.state["value"], number(3.0));
        assert_eq!(base.scopes.as_ref().unwrap()["FROM"].state["x"], number(1.0));
        assert!(base.scope_pools.as_ref().unwrap()[0].candidates[0].state.is_empty());
    }

    #[test]
    fn projecting_a_probability_scenario_keeps_shared_fields_only() {
        let mut source = pooled();
        source.actor = Some("GER".into());
        let projected = scenario_from_probability(&source);
        assert_eq!(projected.closed_flags, Some(true));
        assert_eq!((&projected.label, &projected.prevalence, &projected.global_flags, &projected.scope_pools), (&None, &None, &None, &None));
        assert_eq!(projected.actor.as_deref(), Some("GER"));
        assert_eq!(scope_catalog_members(&source), vec![("countries".to_string(), true, vec!["A".to_string(), "B".to_string()])]);
        let mut changed = projected;
        changed.state.insert("value".into(), number(9.0));
        assert_eq!(source.state["value"], number(3.0));
    }
}
