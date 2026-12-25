//! The bounded mechanic source interpreter: declared state transitions, never a campaign tick or
//! an implicit on action. Unsupported operations taint the state.
//!
//! Ported from `src/hoi4_agent_tools/mechanic/interpreter.ts` (`MechanicInterpreter`,
//! `substitute`), `core/scenario-model.ts` (`copyScenario`, `scenarioValue`, `setScenarioValue`)
//! and the `ScenarioState` type, commit `ef3d2215`. The scenario is the shared typed
//! `hoi4_conditions` scenario, with the two fields of the shared scenario it lacks (the schema
//! version and the scope catalogs) beside it.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use hoi4_conditions::condition::{ConditionSubject, evaluate_trigger_block, js_to_number};
use hoi4_conditions::definitions::Definitions;
use hoi4_conditions::model::{Map, Provenance, Scenario, ScenarioScalar, ScenarioValue, TriState};
use hoi4_conditions::scenario_state::{resolve_scope_context, root_scope_context};
use hoi4_core::canonical::canonical_json;
use hoi4_engine::symbol_index::reader::{Assignment, Block, Entry, Scalar, Value as Node, is_js_space};
use indexmap::IndexMap;
use serde_json::{Value, json};

pub const MAX_OPERATIONS: usize = 20_000;
pub const MAX_DEPTH: usize = 32;
pub const MAX_ITERATION: usize = 2_048;

#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    pub complete: bool,
    pub members: Vec<String>,
}

/// `ScenarioState`.
#[derive(Clone, Debug)]
pub struct State {
    pub scenario: Scenario,
    pub schema_version: String,
    pub scope_catalogs: Option<IndexMap<String, Catalog>>,
    pub unknown: BTreeSet<String>,
    pub day: i64,
}

impl State {
    /// `copyScenario` of a `SharedScenario` given as JSON.
    pub fn from_json(value: &Value) -> Result<State, String> {
        let scenario: Scenario = serde_json::from_value(value.clone()).map_err(|error| format!("invalid scenario: {error}"))?;
        let scope_catalogs = value.get("scopeCatalogs").and_then(Value::as_object).map(|catalogs| {
            catalogs
                .iter()
                .map(|(key, catalog)| {
                    let members = catalog
                        .get("members")
                        .and_then(Value::as_array)
                        .map(|list| list.iter().filter_map(|member| member.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    (key.clone(), Catalog { complete: catalog.get("complete").and_then(Value::as_bool).unwrap_or(false), members })
                })
                .collect()
        });
        Ok(State {
            scenario,
            schema_version: value.get("schemaVersion").and_then(Value::as_str).unwrap_or("1.0").to_string(),
            scope_catalogs,
            unknown: BTreeSet::new(),
            day: 0,
        })
    }

    /// The scenario as the TypeScript object `JSON.stringify` writes.
    pub fn scenario_json(&self) -> Value {
        let mut value = serde_json::to_value(&self.scenario).unwrap_or(Value::Null);
        if let Some(object) = value.as_object_mut() {
            object.insert("schemaVersion".into(), json!(self.schema_version));
            if let Some(catalogs) = &self.scope_catalogs {
                let mut map = serde_json::Map::new();
                for (key, catalog) in catalogs {
                    map.insert(key.clone(), json!({ "complete": catalog.complete, "members": catalog.members }));
                }
                object.insert("scopeCatalogs".into(), Value::Object(map));
            }
        }
        value
    }

    /// `scenarioValue`.
    pub fn value(&self, key: &str, scope: &str) -> Option<&ScenarioValue> {
        if self.unknown.contains("*") || self.unknown.contains(&format!("{scope}.{key}")) {
            return None;
        }
        if scope == "ROOT" || scope == "THIS" {
            return self.scenario.state.get(key);
        }
        self.scenario.scopes.as_ref()?.get(scope)?.state.get(key)
    }

    /// `setScenarioValue`.
    pub fn set_value(&mut self, key: &str, value: Option<ScenarioValue>, scope: &str) {
        let identity = format!("{scope}.{key}");
        match value {
            None => {
                self.unknown.insert(identity);
            }
            Some(value) => {
                self.unknown.remove(&identity);
                if scope == "ROOT" || scope == "THIS" {
                    self.scenario.state.insert(key.to_string(), value);
                } else if let Some(binding) = self.scenario.scopes.as_mut().and_then(|scopes| scopes.get_mut(scope)) {
                    binding.state.insert(key.to_string(), value);
                }
            }
        }
    }
}

/// `MechanicTrace`.
#[derive(Clone, Debug)]
pub struct Trace {
    pub effect: String,
    pub path: String,
    pub scope: String,
    pub target: Option<String>,
    pub status: &'static str,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub reason: Option<String>,
}

impl Trace {
    pub fn to_value(&self) -> Value {
        let mut value = serde_json::Map::new();
        value.insert("effect".into(), json!(self.effect));
        value.insert("path".into(), json!(self.path));
        value.insert("scope".into(), json!(self.scope));
        value.insert("status".into(), json!(self.status));
        if let Some(before) = &self.before {
            value.insert("before".into(), before.clone());
        }
        if let Some(after) = &self.after {
            value.insert("after".into(), after.clone());
        }
        if let Some(reason) = &self.reason {
            value.insert("reason".into(), json!(reason));
        }
        if let Some(target) = &self.target {
            value.insert("target".into(), json!(target));
        }
        Value::Object(value)
    }
}

/// A source block: borrowed from a parsed document, or a copy made for the selection.
pub enum Held<'t> {
    Borrowed(&'t Block<'t>),
    Owned(Block<'t>),
}

impl<'t> Held<'t> {
    pub fn get(&self) -> &Block<'t> {
        match self {
            Held::Borrowed(block) => block,
            Held::Owned(block) => block,
        }
    }
}

/// `MechanicSource`.
pub struct Source<'t> {
    pub path: String,
    pub block: Held<'t>,
}

/// `numeric(value)` of a scalar.
fn numeric_scalar(value: &ScenarioScalar) -> Option<f64> {
    match value {
        ScenarioScalar::Number(number) if number.is_finite() => Some(*number),
        ScenarioScalar::Text(text) => numeric_text(text),
        _ => None,
    }
}

pub fn numeric_text(text: &str) -> Option<f64> {
    if text.trim_matches(is_js_space).is_empty() {
        return None;
    }
    let number = js_to_number(text);
    number.is_finite().then_some(number)
}

/// `numeric(value)`.
pub fn numeric(value: Option<&ScenarioValue>) -> Option<f64> {
    match value? {
        ScenarioValue::Scalar(scalar) => numeric_scalar(scalar),
        ScenarioValue::List(_) => None,
    }
}

fn number_value(number: f64) -> ScenarioValue {
    ScenarioValue::Scalar(ScenarioScalar::Number(number))
}

pub fn to_json(value: &ScenarioValue) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// A JavaScript number as `String(number)` writes it.
fn js_number_string(number: f64) -> String {
    match serde_json::Number::from_f64(number) {
        Some(number) => canonical_json(&Value::Number(number)),
        None => "NaN".to_string(),
    }
}

/// `Math.round`.
fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

fn copy_scalar<'t>(source: &Scalar<'_>, map: &dyn Fn(&str) -> String) -> Scalar<'t> {
    Scalar { value: Cow::Owned(map(&source.value)), line: source.line, start: source.start, end: source.end, quoted: source.quoted }
}

fn copy_entry<'t>(source: &Entry<'_>, map: &dyn Fn(&str) -> String) -> Entry<'t> {
    match source {
        Entry::Scalar(value) => Entry::Scalar(copy_scalar(value, map)),
        Entry::Block(block) => Entry::Block(copy_block(block, map, &[])),
        Entry::Assignment(assignment) => Entry::Assignment(Assignment {
            key: copy_scalar(&assignment.key, map),
            value: match &assignment.value {
                Node::Scalar(value) => Node::Scalar(copy_scalar(value, map)),
                Node::Block(block) => Node::Block(copy_block(block, map, &[])),
            },
            operator: assignment.operator,
        }),
    }
}

/// A deep copy of a block with each scalar mapped and the top-level assignments named in `skip`
/// removed.
pub fn copy_block<'t>(block: &Block<'_>, map: &dyn Fn(&str) -> String, skip: &[&str]) -> Block<'t> {
    Block {
        entries: block
            .entries
            .iter()
            .filter(|item| !matches!(item, Entry::Assignment(assignment) if skip.contains(&&*assignment.key.value)))
            .map(|item| copy_entry(item, map))
            .collect(),
        start: block.start,
        start_line: block.start_line,
        end_line: block.end_line,
        end: block.end,
    }
}

/// Replaces each `open` + `[A-Za-z0-9_]+` + `close` token that `lookup` answers; the others stay as
/// written.
pub fn replace_tokens(value: &str, open: char, close: char, lookup: &mut dyn FnMut(&str) -> Option<String>) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut output = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == open {
            let mut end = index + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            if end > index + 1 && chars.get(end) == Some(&close) {
                let name: String = chars[index + 1..end].iter().collect();
                match lookup(&name) {
                    Some(replacement) => output.push_str(&replacement),
                    None => output.extend(&chars[index..=end]),
                }
                index = end + 1;
                continue;
            }
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

fn has_missing_token(block: &Block<'_>, open: char, close: char, parameters: &HashMap<String, String>) -> bool {
    let check = |text: &str| {
        let mut missing = false;
        replace_tokens(text, open, close, &mut |token| {
            if parameters.contains_key(token) {
                Some(String::new())
            } else {
                missing = true;
                None
            }
        });
        missing
    };
    block.entries.iter().any(|item| match item {
        Entry::Scalar(scalar) => check(&scalar.value),
        Entry::Block(inner) => has_missing_token(inner, open, close, parameters),
        Entry::Assignment(assignment) => {
            check(&assignment.key.value)
                || match &assignment.value {
                    Node::Scalar(scalar) => check(&scalar.value),
                    Node::Block(inner) => has_missing_token(inner, open, close, parameters),
                }
        }
    })
}

fn expand(block: &Block<'_>, open: char, close: char, parameters: &HashMap<String, String>) -> Option<Block<'static>> {
    if has_missing_token(block, open, close, parameters) {
        return None;
    }
    Some(copy_block(block, &|text: &str| replace_tokens(text, open, close, &mut |token| parameters.get(token).cloned()), &[]))
}

fn entries_only<'b, 't>(block: &'b Block<'t>, exclude: &[&str]) -> Option<Vec<&'b Assignment<'t>>> {
    let mut result = Vec::new();
    for entry in &block.entries {
        match entry {
            Entry::Assignment(assignment) => {
                if !exclude.contains(&&*assignment.key.value) {
                    result.push(assignment);
                }
            }
            _ => return None,
        }
    }
    Some(result)
}

fn as_text<'b>(value: &'b Node<'_>) -> Option<&'b str> {
    match value {
        Node::Scalar(scalar) => Some(&scalar.value),
        Node::Block(_) => None,
    }
}

fn child_of<'b, 't>(value: &'b Node<'t>) -> Option<&'b Block<'t>> {
    match value {
        Node::Block(block) => Some(block),
        Node::Scalar(_) => None,
    }
}

/// `/^(ROOT|THIS|FROM|PREV)\.(.+)$/iu`.
fn dotted(expression: &str) -> Option<(String, &str)> {
    let dot = expression.find('.')?;
    let head = &expression[..dot];
    if !["ROOT", "THIS", "FROM", "PREV"].iter().any(|word| head.eq_ignore_ascii_case(word)) {
        return None;
    }
    let rest = &expression[dot + 1..];
    (!rest.is_empty() && !rest.chars().any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))).then(|| (head.to_uppercase(), rest))
}

fn numeric_effect(key: &str) -> Option<(&'static str, bool, Option<f64>, Option<f64>)> {
    Some(match key {
        "add_political_power" => ("political_power", true, None, None),
        "set_political_power" => ("political_power", false, None, None),
        "add_manpower" => ("manpower", true, None, None),
        "add_stability" => ("stability", true, Some(0.0), Some(1.0)),
        "add_war_support" => ("war_support", true, Some(0.0), Some(1.0)),
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum VariableMode {
    Set,
    Add,
    Subtract,
    Multiply,
    Divide,
    Clamp,
    Round,
}

fn variable_effect(key: &str) -> Option<VariableMode> {
    Some(match key {
        "set_variable" | "set_temp_variable" => VariableMode::Set,
        "add_to_variable" | "add_to_temp_variable" => VariableMode::Add,
        "subtract_from_variable" | "subtract_from_temp_variable" => VariableMode::Subtract,
        "multiply_variable" | "multiply_temp_variable" => VariableMode::Multiply,
        "divide_variable" | "divide_temp_variable" => VariableMode::Divide,
        "clamp_variable" | "clamp_temp_variable" => VariableMode::Clamp,
        "round_variable" | "round_temp_variable" => VariableMode::Round,
        _ => return None,
    })
}

pub struct Execution<'a> {
    pub state: &'a State,
    pub trace: &'a [Trace],
    pub unresolved: &'a [String],
    pub complete: bool,
}

/// `MechanicInterpreter`.
pub struct Interpreter<'h, 't> {
    state: State,
    trace: Vec<Trace>,
    unresolved: Vec<String>,
    expiry: IndexMap<String, i64>,
    local_targets: Vec<String>,
    operations: usize,
    definitions: &'h Definitions<'h>,
    helpers: &'h HashMap<String, Source<'t>>,
}

impl<'h, 't> Interpreter<'h, 't> {
    pub fn new(scenario: &Value, definitions: &'h Definitions<'h>, helpers: &'h HashMap<String, Source<'t>>) -> Result<Self, String> {
        Ok(Interpreter {
            state: State::from_json(scenario)?,
            trace: Vec::new(),
            unresolved: Vec::new(),
            expiry: IndexMap::new(),
            local_targets: Vec::new(),
            operations: 0,
            definitions,
            helpers,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn result(&self) -> Execution<'_> {
        Execution { state: &self.state, trace: &self.trace, unresolved: &self.unresolved, complete: self.unresolved.is_empty() }
    }

    pub fn advance_days(&mut self, days: i64) -> Result<(), String> {
        if !(0..=36_500).contains(&days) {
            return Err("Explicit time advance must be between zero and 36500 days".into());
        }
        self.state.day += days;
        let day = self.state.day;
        let due: Vec<String> = self.expiry.iter().filter(|(_, expiry)| **expiry <= day).map(|(key, _)| key.clone()).collect();
        for key in due {
            let mut parts = key.split('|');
            let (scope, flag) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if let Some(flags) = self.flags(scope)
                && let Some(position) = flags.iter().position(|item| item == flag)
            {
                flags.remove(position);
            }
            self.expiry.shift_remove(&key);
        }
        Ok(())
    }

    pub fn execute(&mut self, source: &Source<'t>, scope: &str) {
        self.block(source.block.get(), &[], &source.path, scope, &[], 0);
        let targets = std::mem::take(&mut self.local_targets);
        for target in targets {
            if let Some(event_targets) = self.state.scenario.event_targets.as_mut() {
                event_targets.shift_remove(&target);
            }
        }
    }

    pub fn pay_decision_cost(&mut self, amount: f64, path: &str) {
        let before = numeric(self.state.value("political_power", "ROOT"));
        let Some(before) = before.filter(|_| amount.is_finite() && amount >= 0.0) else {
            self.unknown("decision_cost", path, "ROOT", "Decision cost or balance is unknown");
            return;
        };
        if before < amount {
            self.note(
                "decision_cost",
                path,
                "ROOT",
                "skipped",
                Some(json!(before)),
                Some(json!(before)),
                Some("Political power is below the declared engine cost"),
                None,
            );
            return;
        }
        let after = before - amount;
        self.state.set_value("political_power", Some(number_value(after)), "ROOT");
        self.note("decision_cost", path, "ROOT", "applied", Some(json!(before)), Some(json!(after)), None, Some("political_power"));
    }

    pub fn skip_decision(&mut self, path: &str, reason: &str) {
        self.note("decision", path, "ROOT", "skipped", None, None, Some(reason), None);
    }

    pub fn unresolved_decision(&mut self, path: &str, reason: &str) {
        self.unknown("decision", path, "ROOT", reason);
    }

    fn flags(&mut self, scope: &str) -> Option<&mut Vec<String>> {
        if scope == "GLOBAL" {
            return Some(self.state.scenario.global_flags.get_or_insert_with(Vec::new));
        }
        if scope == "ROOT" {
            return Some(self.state.scenario.flags.get_or_insert_with(Vec::new));
        }
        let binding = self.state.scenario.scopes.as_mut()?.get_mut(scope)?;
        Some(binding.flags.get_or_insert_with(Vec::new))
    }

    #[allow(clippy::too_many_arguments)]
    fn note(
        &mut self,
        effect: &str,
        path: &str,
        scope: &str,
        status: &'static str,
        before: Option<Value>,
        after: Option<Value>,
        reason: Option<&str>,
        target: Option<&str>,
    ) {
        self.trace.push(Trace {
            effect: effect.to_string(),
            path: path.to_string(),
            scope: scope.to_string(),
            target: target.map(str::to_string),
            status,
            before,
            after,
            reason: reason.map(str::to_string),
        });
        if status == "unresolved" {
            self.unresolved.push(format!("{path}: {effect}: {}", reason.unwrap_or("unresolved")));
        }
    }

    fn unknown(&mut self, effect: &str, path: &str, scope: &str, reason: &str) {
        self.state.unknown.insert("*".to_string());
        self.note(effect, path, scope, "unresolved", None, None, Some(reason), None);
    }

    fn number(&self, expression: &str, path: &str, scope: &str, seen: &mut Vec<String>) -> Option<f64> {
        if let Some(literal) = numeric_text(expression) {
            return Some(literal);
        }
        if seen.iter().any(|item| item == expression) {
            return None;
        }
        seen.push(expression.to_string());
        if let Some(name) = expression.strip_prefix("constant:") {
            let definition = self.definitions.script_constants.get(name)?;
            return self.number(&definition.value, &definition.file.display_path, scope, seen);
        }
        if expression.starts_with('@') {
            let definition = self.definitions.local_constants.get(path)?.get(expression)?;
            return self.number(&definition.value, &definition.file.display_path, scope, seen);
        }
        let (target_scope, key) = match dotted(expression) {
            Some((head, rest)) => (if head == "THIS" { scope.to_string() } else { head }, rest),
            None => (scope.to_string(), expression),
        };
        numeric(self.state.value(key, &target_scope)).or_else(|| numeric(self.state.value(&format!("variable.{key}"), &target_scope)))
    }

    fn num(&self, expression: &str, path: &str, scope: &str) -> Option<f64> {
        self.number(expression, path, scope, &mut Vec::new())
    }

    fn scope_reference(&self, expression: &str, scope: &str, stack: &[String]) -> Option<String> {
        let scenario = &self.state.scenario;
        let actor = || scenario.actor.clone().unwrap_or_else(|| "ROOT".to_string());
        let scope_id = |name: &str| -> Option<String> {
            match name {
                "ROOT" => Some(actor()),
                "THIS" => {
                    if scope == "ROOT" {
                        Some(actor())
                    } else {
                        scenario.scopes.as_ref()?.get(scope).map(|binding| binding.id.clone())
                    }
                }
                "PREV" => {
                    let previous = stack.iter().rev().find_map(|item| item.strip_prefix("scope:"))?;
                    if previous == "ROOT" { Some(actor()) } else { scenario.scopes.as_ref()?.get(previous).map(|binding| binding.id.clone()) }
                }
                other => scenario.scopes.as_ref()?.get(other).map(|binding| binding.id.clone()),
            }
        };
        if let Some(name) = expression.strip_prefix("event_target:") {
            return scenario.event_targets.as_ref()?.get(name).cloned();
        }
        let word = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':');
        let identifier = if word(expression) {
            expression
        } else {
            let head = expression.strip_suffix(".id")?;
            if !word(head) {
                return None;
            }
            head
        };
        scope_id(&identifier.to_uppercase())
    }

    fn value(&self, expression: &str, path: &str, scope: &str, stack: &[String]) -> Option<ScenarioValue> {
        if let Some(number) = self.num(expression, path, scope) {
            return Some(number_value(number));
        }
        let (target_scope, key) = match dotted(expression) {
            Some((head, rest)) => (if head == "THIS" { scope.to_string() } else { head }, rest),
            None => (scope.to_string(), expression),
        };
        let present = |value: Option<&ScenarioValue>| value.filter(|found| !matches!(found, ScenarioValue::Scalar(ScenarioScalar::Null))).cloned();
        present(self.state.value(key, &target_scope))
            .or_else(|| present(self.state.value(&format!("variable.{key}"), &target_scope)))
            .or_else(|| self.scope_reference(expression, scope, stack).map(|text| ScenarioValue::Scalar(ScenarioScalar::Text(text))))
    }

    fn math_expression(&self, block: &Block<'_>, path: &str, scope: &str) -> Option<f64> {
        let entries = entries_only(block, &[])?;
        if entries.first()?.key.value != "value" {
            return None;
        }
        let mut accumulator = as_text(&entries[0].value).and_then(|text| self.num(text, path, scope));
        for entry in &entries[1..] {
            let current = accumulator?;
            let operator: &str = &entry.key.value;
            if operator == "round" && as_text(&entry.value) == Some("yes") {
                accumulator = Some(js_round(current));
                continue;
            }
            if operator == "clamp"
                && let Some(block) = child_of(&entry.value)
            {
                let min = block.first_scalar("min").and_then(|scalar| self.num(&scalar.value, path, scope));
                let max = block.first_scalar("max").and_then(|scalar| self.num(&scalar.value, path, scope));
                accumulator = match (min, max) {
                    (Some(min), Some(max)) => Some(min.max(current.min(max))),
                    _ => None,
                };
                continue;
            }
            let operand = as_text(&entry.value).and_then(|text| self.num(text, path, scope))?;
            accumulator = match operator {
                "add" => Some(current + operand),
                "subtract" => Some(current - operand),
                "multiply" => Some(current * operand),
                "divide" => {
                    if operand == 0.0 {
                        None
                    } else {
                        Some(current / operand)
                    }
                }
                "min" => Some(current.min(operand)),
                "max" => Some(current.max(operand)),
                _ => return None,
            };
        }
        accumulator
    }

    fn condition(&self, block: &Block<'_>, path: &str, scope: &str, stack: &[String]) -> TriState {
        let scenario = &self.state.scenario;
        let provenance = vec![Provenance {
            path: path.to_string(),
            root_kind: "mod".into(),
            load_order: 0,
            source_hash: String::new(),
            location: None,
            ast_path: None,
            symbol: None,
            helper_chain: None,
        }];
        let subject = ConditionSubject::owned("mechanic", None, provenance);
        let mut context = root_scope_context(scenario);
        for previous in stack.iter().filter_map(|item| item.strip_prefix("scope:")) {
            context = resolve_scope_context(scenario, previous, &context).unwrap_or(context);
        }
        context = resolve_scope_context(scenario, scope, &context).unwrap_or(context);
        evaluate_trigger_block(Some(block), scenario, &subject, self.definitions, &[], Some(&context)).state
    }

    /// `block`: the assignments of `block` except those named in `exclude`.
    fn block(&mut self, block: &Block<'_>, exclude: &[&str], path: &str, scope: &str, stack: &[String], depth: usize) {
        if depth > MAX_DEPTH {
            self.unknown("depth", path, scope, "Helper or scope depth limit reached");
            return;
        }
        let Some(entries) = entries_only(block, exclude) else {
            self.unknown("block", path, scope, "Effect block has bare values or malformed entries");
            return;
        };
        let mut preceding: Option<TriState> = None;
        for entry in entries {
            self.operations += 1;
            if self.operations > MAX_OPERATIONS {
                self.unknown("work", path, scope, "Operation budget exceeded");
                return;
            }
            let key: &str = &entry.key.value;
            let child = child_of(&entry.value);
            if key == "else_if" || key == "else" {
                match preceding {
                    None => {
                        self.unknown(key, path, scope, "Branch has no preceding if");
                        continue;
                    }
                    Some(TriState::True) => {
                        self.note(key, path, scope, "skipped", None, None, None, None);
                        continue;
                    }
                    Some(TriState::Unresolved) => {
                        self.unknown(key, path, scope, "Earlier branch eligibility is unresolved");
                        continue;
                    }
                    Some(TriState::False) => {}
                }
            } else {
                preceding = None;
            }
            if key == "if" || key == "else_if" || key == "else" {
                let Some(child) = child else {
                    self.unknown(key, path, scope, "Branch requires an effect block");
                    continue;
                };
                let gate = child.assignments().find(|assignment| assignment.key.value == "limit").map(|assignment| &assignment.value);
                let eligible = if key == "else" {
                    TriState::True
                } else {
                    match gate {
                        Some(Node::Block(gate)) => self.condition(gate, path, scope, stack),
                        _ => TriState::Unresolved,
                    }
                };
                preceding = Some(eligible);
                match eligible {
                    TriState::True => self.block(child, &["limit"], path, scope, stack, depth + 1),
                    TriState::False => self.note(key, path, scope, "skipped", None, None, None, None),
                    TriState::Unresolved => self.unknown(key, path, scope, "Branch eligibility is unresolved"),
                }
                continue;
            }
            self.effect(entry, path, scope, stack, depth);
        }
    }

    fn scope_stack(stack: &[String], scope: &str) -> Vec<String> {
        let mut next = stack.to_vec();
        next.push(format!("scope:{scope}"));
        next
    }

    fn effect(&mut self, entry: &Assignment<'_>, path: &str, scope: &str, stack: &[String], depth: usize) {
        let key: &str = &entry.key.value;
        let child = child_of(&entry.value);
        if key == "hidden_effect"
            && let Some(child) = child
        {
            self.block(child, &[], path, scope, stack, depth + 1);
            return;
        }
        if key == "meta_effect" {
            self.meta_effect(entry, path, scope, stack, depth);
            return;
        }
        if key == "ROOT" || key == "THIS" || key == "FROM" || key == "PREV" || key.starts_with("event_target:") {
            let scenario = &self.state.scenario;
            let target: Option<String> = if key == "THIS" {
                Some(scope.to_string())
            } else if key == "PREV" {
                stack.iter().rev().find_map(|item| item.strip_prefix("scope:")).map(str::to_string)
            } else if let Some(name) = key.strip_prefix("event_target:") {
                let saved = scenario.event_targets.as_ref().and_then(|targets| targets.get(name));
                if saved.map(String::as_str) == scenario.actor.as_deref() {
                    Some("ROOT".to_string())
                } else {
                    scenario.scopes.as_ref().and_then(|scopes| scopes.iter().find(|(_, binding)| Some(&binding.id) == saved)).map(|(name, _)| name.clone())
                }
            } else {
                Some(key.to_string())
            };
            let found = target.as_deref() == Some("ROOT")
                || target.as_deref().is_some_and(|name| scenario.scopes.as_ref().is_some_and(|scopes| scopes.contains_key(name)));
            match (child, target) {
                (Some(child), Some(target)) if found => {
                    let next = Self::scope_stack(stack, scope);
                    self.block(child, &[], path, &target, &next, depth + 1);
                }
                _ => self.unknown(key, path, scope, "Scope is not declared"),
            }
            return;
        }
        if key == "for_each_scope_loop" || key == "every_country" {
            let Some(child) = child else {
                self.unknown(key, path, scope, "Iterator requires a block");
                return;
            };
            let catalog_id =
                if key == "every_country" { Some("countries".to_string()) } else { child.first_scalar("array").map(|scalar| scalar.value.to_string()) };
            let catalog = catalog_id.and_then(|id| self.state.scope_catalogs.as_ref().and_then(|catalogs| catalogs.get(&id)).cloned());
            let Some(catalog) = catalog.filter(|catalog| catalog.complete && catalog.members.len() <= MAX_ITERATION) else {
                self.unknown(key, path, scope, "Finite complete scope catalog is required");
                return;
            };
            for member in &catalog.members {
                let binding =
                    self.state.scenario.scopes.as_ref().and_then(|scopes| scopes.iter().find(|(_, value)| &value.id == member)).map(|(name, _)| name.clone());
                let Some(binding) = binding else {
                    self.unknown(key, path, scope, &format!("Scope catalog member {member} has no binding"));
                    break;
                };
                let next = Self::scope_stack(stack, scope);
                self.block(child, &["array", "break", "tooltip"], path, &binding, &next, depth + 1);
            }
            return;
        }
        if let Some(mode) = variable_effect(key) {
            self.variable_effect(entry, mode, path, scope, stack);
            return;
        }
        if matches!(key, "set_country_flag" | "clr_country_flag" | "set_state_flag" | "clr_state_flag" | "set_global_flag" | "clr_global_flag") {
            let flag =
                as_text(&entry.value).map(str::to_string).or_else(|| child.and_then(|child| child.first_scalar("flag")).map(|scalar| scalar.value.to_string()));
            let flag_scope = if key.contains("global_flag") { "GLOBAL" } else { scope };
            let exists = self.flags(flag_scope).is_some();
            let Some(flag) = flag.filter(|_| exists) else {
                self.unknown(key, path, scope, "Flag or scope is unresolved");
                return;
            };
            let flags = self.flags(flag_scope).expect("flag scope checked");
            let before = flags.contains(&flag);
            if key.starts_with("set_") && !before {
                flags.push(flag.clone());
            }
            if key.starts_with("clr_")
                && before
                && let Some(position) = flags.iter().position(|item| item == &flag)
            {
                flags.remove(position);
            }
            let after = flags.contains(&flag);
            if let Some(days) = child.and_then(|child| child.first_scalar("days")) {
                match self.num(&days.value, path, scope) {
                    None => self.unknown(key, path, scope, "Flag duration is unknown"),
                    Some(duration) => {
                        self.expiry.insert(format!("{flag_scope}|{flag}"), (self.state.day as f64 + duration) as i64);
                    }
                }
            }
            self.note(key, path, scope, "applied", Some(json!(before)), Some(json!(after)), None, None);
            return;
        }
        if key == "save_event_target_as" || key == "save_global_event_target_as" {
            let Some(target) = as_text(&entry.value) else {
                self.unknown(key, path, scope, "Target name is unresolved");
                return;
            };
            let scenario = &mut self.state.scenario;
            let saved = if scope == "ROOT" {
                scenario.actor.clone().unwrap_or_else(|| "ROOT".to_string())
            } else {
                scenario.scopes.as_ref().and_then(|scopes| scopes.get(scope)).map(|binding| binding.id.clone()).unwrap_or_else(|| scope.to_string())
            };
            scenario.event_targets.get_or_insert_with(Map::new).insert(target.to_string(), saved.clone());
            if key == "save_event_target_as" {
                if !self.local_targets.iter().any(|item| item == target) {
                    self.local_targets.push(target.to_string());
                }
            } else {
                self.local_targets.retain(|item| item != target);
            }
            self.note(key, path, scope, "applied", None, Some(json!(saved)), None, None);
            return;
        }
        if key == "clear_global_event_target" {
            let Some(target) = as_text(&entry.value) else {
                self.unknown(key, path, scope, "Target name is unresolved");
                return;
            };
            if let Some(targets) = self.state.scenario.event_targets.as_mut() {
                targets.shift_remove(target);
            }
            self.note(key, path, scope, "applied", None, None, None, None);
            return;
        }
        if key == "add_to_array" || key == "remove_from_array" || key == "clear_array" {
            self.array_effect(entry, path, scope);
            return;
        }
        if let Some((balance, add, min, max)) = numeric_effect(key) {
            let value = as_text(&entry.value).and_then(|expression| self.num(expression, path, scope));
            let before = numeric(self.state.value(balance, scope));
            let after = match value {
                None => None,
                Some(value) if add => before.map(|before| before + value),
                Some(value) => Some(value),
            };
            let bounded = after.map(|after| min.unwrap_or(f64::NEG_INFINITY).max(max.unwrap_or(f64::INFINITY).min(after)));
            self.state.set_value(balance, bounded.map(number_value), scope);
            self.note(
                key,
                path,
                scope,
                if bounded.is_none() { "unresolved" } else { "applied" },
                before.map(|value| json!(value)),
                bounded.map(|value| json!(value)),
                bounded.is_none().then_some("Balance input is unknown"),
                Some(balance),
            );
            return;
        }
        let helpers = self.helpers;
        if let Some(helper) = helpers.get(key)
            && (child.is_some() || as_text(&entry.value) == Some("yes"))
        {
            let marker = format!("helper:{key}");
            if stack.contains(&marker) {
                self.unknown(key, path, scope, "Scripted helper cycle");
                return;
            }
            let mut parameters: HashMap<String, String> = HashMap::new();
            if let Some(child) = child {
                for item in child.assignments() {
                    let Some(value) = as_text(&item.value) else {
                        self.unknown(key, path, scope, "Scripted helper argument is not scalar");
                        return;
                    };
                    parameters.insert(item.key.value.to_string(), value.to_string());
                }
            }
            match expand(helper.block.get(), '$', '$', &parameters) {
                None => self.unknown(key, path, scope, "Scripted helper parameter is missing"),
                Some(expanded) => {
                    let mut next = stack.to_vec();
                    next.push(marker);
                    self.block(&expanded, &[], &helper.path, scope, &next, depth + 1);
                }
            }
            return;
        }
        if matches!(key, "hidden_effect" | "custom_effect_tooltip" | "log" | "tooltip") {
            self.note(key, path, scope, "skipped", None, None, None, None);
            return;
        }
        self.unknown(key, path, scope, "Effect is outside the documented interpreter subset");
    }

    fn meta_effect(&mut self, entry: &Assignment<'_>, path: &str, scope: &str, stack: &[String], depth: usize) {
        let key: &str = &entry.key.value;
        let child = child_of(&entry.value);
        let template =
            child.and_then(|child| child.assignments().find(|assignment| assignment.key.value == "text")).and_then(|assignment| child_of(&assignment.value));
        let (Some(child), Some(template)) = (child, template) else {
            self.unknown(key, path, scope, "Meta effect has no text block");
            return;
        };
        let mut parameters: HashMap<String, String> = HashMap::new();
        for item in child.assignments() {
            if item.key.value == "text" || item.key.value == "debug" {
                continue;
            }
            let Some(raw) = as_text(&item.value) else {
                self.unknown(key, path, scope, "Meta parameter must be scalar");
                return;
            };
            let variable = raw
                .strip_prefix("[?")
                .and_then(|rest| rest.strip_suffix(']'))
                .map(|inner| inner.strip_suffix("|.0").unwrap_or(inner))
                .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.'));
            let resolved = match variable {
                None => Some(raw.to_string()),
                Some(name) => self.num(name, path, scope).map(js_number_string),
            };
            let safe = resolved
                .as_ref()
                .is_some_and(|text| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '+' | '-')));
            if !safe {
                self.unknown(key, path, scope, "Meta parameter is unknown or not a safe token");
                return;
            }
            parameters.insert(item.key.value.to_string(), resolved.unwrap_or_default());
        }
        match expand(template, '[', ']', &parameters) {
            None => self.unknown(key, path, scope, "Meta parameter is missing"),
            Some(expanded) => self.block(&expanded, &[], path, scope, stack, depth + 1),
        }
    }

    fn variable_effect(&mut self, entry: &Assignment<'_>, mode: VariableMode, path: &str, scope: &str, stack: &[String]) {
        let key: &str = &entry.key.value;
        let child = child_of(&entry.value);
        let variable_scope = if key.contains("temp_variable") { "ROOT" } else { scope };
        if mode == VariableMode::Round {
            let variable =
                as_text(&entry.value).map(str::to_string).or_else(|| child.and_then(|child| child.first_scalar("var")).map(|scalar| scalar.value.to_string()));
            let before = variable.as_ref().and_then(|variable| numeric(self.state.value(variable, variable_scope)));
            let after = before.map(js_round);
            let Some(variable) = variable else {
                self.unknown(key, path, scope, "Variable must resolve");
                return;
            };
            self.state.set_value(&variable, after.map(number_value), variable_scope);
            self.note(
                key,
                path,
                scope,
                if after.is_none() { "unresolved" } else { "applied" },
                before.map(|value| json!(value)),
                after.map(|value| json!(value)),
                after.is_none().then_some("Variable value is not numeric"),
                Some(&variable),
            );
            return;
        }
        let Some(child) = child else {
            self.unknown(key, path, scope, "Variable effect requires a block");
            return;
        };
        let short = child.assignments().find(|item| !["var", "value", "min", "max", "tooltip"].contains(&&*item.key.value));
        let variable = child.first_scalar("var").map(|scalar| scalar.value.to_string()).or_else(|| short.map(|item| item.key.value.to_string()));
        let Some(variable) = variable else {
            self.unknown(key, path, scope, "Variable must resolve");
            return;
        };
        let expression =
            child.first_scalar("value").map(|scalar| scalar.value.to_string()).or_else(|| short.and_then(|item| as_text(&item.value)).map(str::to_string));
        let operand: Option<ScenarioValue> = match &expression {
            None => {
                if mode == VariableMode::Set {
                    short.and_then(|item| child_of(&item.value)).and_then(|block| self.math_expression(block, path, scope)).map(number_value)
                } else {
                    None
                }
            }
            Some(expression) => self.value(expression, path, scope, stack),
        };
        let previous = self.state.value(&variable, variable_scope).cloned();
        let before = numeric(previous.as_ref()).unwrap_or(0.0);
        let mut after: Option<ScenarioValue> = if mode == VariableMode::Set { operand } else { numeric(operand.as_ref()).map(number_value) };
        let as_number = match &after {
            Some(ScenarioValue::Scalar(ScenarioScalar::Number(number))) => Some(*number),
            _ => None,
        };
        if let Some(value) = as_number {
            match mode {
                VariableMode::Add => after = Some(number_value(before + value)),
                VariableMode::Subtract => after = Some(number_value(before - value)),
                VariableMode::Multiply => after = Some(number_value(before * value)),
                VariableMode::Divide => after = if value == 0.0 { None } else { Some(number_value(before / value)) },
                _ => {}
            }
        }
        if mode == VariableMode::Clamp {
            let min = match child.first_scalar("min") {
                None => Some(f64::NEG_INFINITY),
                Some(scalar) => self.num(&scalar.value, path, scope),
            };
            let max = match child.first_scalar("max") {
                None => Some(f64::INFINITY),
                Some(scalar) => self.num(&scalar.value, path, scope),
            };
            after = match (min, max) {
                (Some(min), Some(max)) => Some(number_value(min.max(before.min(max)))),
                _ => None,
            };
        }
        self.state.set_value(&variable, after.clone(), variable_scope);
        self.note(
            key,
            path,
            scope,
            if after.is_none() { "unresolved" } else { "applied" },
            previous.as_ref().map(to_json),
            after.as_ref().map(to_json),
            after.is_none().then_some("Numeric operand is unknown or division by zero"),
            Some(&variable),
        );
    }

    fn array_effect(&mut self, entry: &Assignment<'_>, path: &str, scope: &str) {
        let key: &str = &entry.key.value;
        let child = child_of(&entry.value);
        let short = child.and_then(|child| child.assignments().find(|item| !["array", "value", "index"].contains(&&*item.key.value)));
        let array = as_text(&entry.value).map(str::to_string).or_else(|| {
            child.and_then(|child| child.first_scalar("array").map(|scalar| scalar.value.to_string()).or_else(|| short.map(|item| item.key.value.to_string())))
        });
        let expression = child.and_then(|child| {
            child.first_scalar("value").map(|scalar| scalar.value.to_string()).or_else(|| short.and_then(|item| as_text(&item.value)).map(str::to_string))
        });
        let current = array.as_ref().and_then(|array| self.state.value(array, scope)).cloned();
        let list_ok = !matches!(current, Some(ScenarioValue::Scalar(_)));
        let Some(array) = array.filter(|_| list_ok) else {
            self.unknown(key, path, scope, "Array name or current array is unresolved");
            return;
        };
        let mut next: Vec<ScenarioScalar> = match &current {
            Some(ScenarioValue::List(items)) => items.clone(),
            _ => Vec::new(),
        };
        if key == "clear_array" {
            next.clear();
        } else {
            let element = expression.as_ref().map(|expression| match self.num(expression, path, scope) {
                Some(number) => ScenarioScalar::Number(number),
                None => ScenarioScalar::Text(expression.clone()),
            });
            let Some(element) = element else {
                self.unknown(key, path, scope, "Array element is unresolved");
                return;
            };
            if key == "add_to_array" {
                let position = match child.and_then(|child| child.first_scalar("index")) {
                    None => Some(next.len() as f64),
                    Some(index) => self.num(&index.value, path, scope),
                };
                match position.filter(|position| position.fract() == 0.0 && *position >= 0.0 && *position <= next.len() as f64) {
                    None => {
                        self.unknown(key, path, scope, "Array index is unresolved");
                        return;
                    }
                    Some(position) => next.insert(position as usize, element),
                }
            } else if let Some(position) = next.iter().position(|item| item == &element) {
                next.remove(position);
            }
        }
        let after = ScenarioValue::List(next);
        self.state.set_value(&array, Some(after.clone()), scope);
        self.note(key, path, scope, "applied", current.as_ref().map(to_json), Some(to_json(&after)), None, None);
    }
}
