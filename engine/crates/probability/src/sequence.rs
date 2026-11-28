//! The custom weighted-pool sequence model: an exact state distribution, a bounded beam and a
//! seeded Monte Carlo run, and the point evaluation of a declared pool.
//!
//! Ported from `src/hoi4_agent_tools/probability/sequence.ts` (`analyzeSequence`,
//! `evaluateCustomPoolPoint`, `CustomPoolPointEvaluation` and the private state, expression,
//! condition, action, recovery, selection, `advance`, `initialState`, `exactSequence` and
//! `monteCarloSequence` functions), commit `a21e67d8`.
//!
//! Same answers as the TypeScript: the expression tokenizer, the arithmetic parser and the
//! `condition` regular expressions are translated as plain string code with the same
//! precedence, the same whitespace and line-terminator rules and the same `??` handling of a
//! `null` state value. Floating point sums are added in the TypeScript order, `Math.round`,
//! `Math.min` and `Math.max` keep their JavaScript meaning for `NaN` and ties, and a sort
//! comparator that returns `NaN` counts as equal (`js_sort_by`).
//!
//! Deliberate differences, none of which changes a result the TypeScript produced:
//! - `signal.throwIfAborted()` is the `cancelled` callback, answered with `ABORT_ERROR`.
//! - The TypeScript threw a plain `TypeError` when a state held a non-finite number
//!   (`canonicalJson`) or `RangeError` for an array of 2^32 timer days or more. Both are
//!   [`SequenceError`] values here (`TYPE_ERROR`, `RANGE_ERROR`), and a timer range is never
//!   materialised, only counted.
//! - A condition or an arithmetic expression nested deeper than `MAX_NESTING` is unresolved
//!   instead of overflowing the stack (the TypeScript threw a `RangeError` near 10,000 levels).
//! - Names that `state.<name>` would find on `Object.prototype` in JavaScript (`constructor`,
//!   `toString`, `__proto__`) are plain missing keys here.
//! - An action `value` is `Option<Option<..>>`, so a JSON `null` and a missing value stay apart:
//!   the `String(action.value)` of a refusal message reads `null` or `undefined` as the TS does.

use std::cmp::Ordering;
use std::collections::HashSet;

use hoi4_core::canonical::{canonical_json, compare_code_units};
use hoi4_engine::symbol_index::reader::is_js_space;
use indexmap::IndexMap;
use serde_json::{Number, Value};

use crate::evaluation::js_sort_by;
use crate::model::{
    CountProbability, CustomPoolAction, CustomWeightedPoolManifest, Map, NumberOrText, Scenario, ScenarioScalar, ScenarioValue, SequenceCandidate,
    SequenceCategory, SequencePath, SequenceSummary, SequenceTimelineEntry, Unresolved,
};
use crate::simulation::DeterministicRandom;

const EXACT_STATE_LIMIT: usize = 5_000;
const BEAM_STATE_LIMIT: usize = 5_000;
const MAX_NESTING: usize = 1_000;
/// `Array.from({ length })` refuses a length of 2^32 or more.
const MAX_ARRAY_LENGTH: f64 = 4_294_967_296.0;

/// A refusal with the stable code of the TypeScript `ServiceError` (or of the error it threw).
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceError {
    pub code: &'static str,
    pub message: String,
    pub details: Value,
}

impl SequenceError {
    fn new(code: &'static str, message: &str, details: Value) -> SequenceError {
        SequenceError { code, message: message.to_string(), details }
    }
}

impl std::fmt::Display for SequenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SequenceError {}

fn aborted() -> SequenceError {
    SequenceError::new("ABORT_ERROR", "This operation was aborted", Value::Null)
}

// ---------------------------------------------------------------------------------------------
// JavaScript number semantics
// ---------------------------------------------------------------------------------------------

/// `Math.min(a, b)`: `NaN` wins and `-0` is below `+0`.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    if a < b { a } else { b }
}

/// `Math.max(a, b)`: `NaN` wins and `+0` is above `-0`.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { b } else { a };
    }
    if a > b { a } else { b }
}

/// `Math.round`: ties go toward positive infinity.
fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// The order a JavaScript sort comparator result stands for: `NaN` and zero are equal.
fn diff_order(difference: f64) -> Ordering {
    if difference < 0.0 {
        Ordering::Less
    } else if difference > 0.0 {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// `String(number)` for the numbers a message can hold.
pub(crate) fn js_number_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    Number::from_f64(value).map(|number| canonical_json(&Value::Number(number))).unwrap_or_else(|| "NaN".to_string())
}

fn rounded(value: f64, mode: Option<&str>) -> f64 {
    match mode {
        Some("floor") => value.floor(),
        Some("ceil") => value.ceil(),
        Some("nearest") => js_round(value),
        _ => value,
    }
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn trim_js(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CandidateState {
    id: String,
    category: Option<String>,
    weight: f64,
    cap: Option<f64>,
    active: bool,
    one_time: bool,
    cooldown_days: f64,
    cooldown_until: f64,
}

#[derive(Clone, Debug)]
struct SequenceState {
    day: f64,
    step: f64,
    values: Map<ScenarioValue>,
    candidates: Vec<CandidateState>,
    timer_min_days: f64,
    timer_max_days: f64,
    terminal: bool,
    selected_ids: Vec<String>,
    selection_days: IndexMap<String, Vec<f64>>,
}

struct WeightedState {
    state: SequenceState,
    probability: f64,
}

struct Aggregate {
    selections: Vec<f64>,
    ever: Vec<f64>,
    terminal: f64,
    timeline: Vec<SequenceTimelineEntry>,
}

impl Aggregate {
    fn new(manifest: &CustomWeightedPoolManifest) -> Aggregate {
        Aggregate { selections: vec![0.0; manifest.candidates.len()], ever: vec![0.0; manifest.candidates.len()], terminal: 0.0, timeline: Vec::new() }
    }
}

fn record_issue(unresolved: &mut Vec<Unresolved>, issue: Unresolved) {
    if unresolved.iter().any(|existing| {
        existing.code == issue.code && existing.path == issue.path && existing.candidate_id == issue.candidate_id && existing.message == issue.message
    }) {
        return;
    }
    unresolved.push(issue);
}

fn issue(code: &str, message: String, path: Option<&str>, candidate_id: Option<&str>) -> Unresolved {
    Unresolved {
        code: code.to_string(),
        message,
        path: path.map(str::to_string),
        candidate_id: candidate_id.map(str::to_string),
        provenance: None,
        details: None,
    }
}

// ---------------------------------------------------------------------------------------------
// Path values and expressions
// ---------------------------------------------------------------------------------------------

/// A value an expression read: a state value by reference (an array keeps its identity, which
/// `===` compares) or a computed scalar.
#[derive(Clone, Debug)]
enum Operand<'a> {
    Ref(&'a ScenarioValue),
    Owned(ScenarioScalar),
}

impl Operand<'_> {
    fn scalar(&self) -> Option<&ScenarioScalar> {
        match self {
            Operand::Owned(scalar) | Operand::Ref(ScenarioValue::Scalar(scalar)) => Some(scalar),
            Operand::Ref(ScenarioValue::List(_)) => None,
        }
    }

    /// `null` (an array is not nullish).
    fn is_null(&self) -> bool {
        matches!(self.scalar(), Some(ScenarioScalar::Null))
    }
}

fn scalar_equal(left: &ScenarioScalar, right: &ScenarioScalar) -> bool {
    match (left, right) {
        (ScenarioScalar::Null, ScenarioScalar::Null) => true,
        (ScenarioScalar::Bool(a), ScenarioScalar::Bool(b)) => a == b,
        (ScenarioScalar::Number(a), ScenarioScalar::Number(b)) => a == b,
        (ScenarioScalar::Text(a), ScenarioScalar::Text(b)) => a == b,
        _ => false,
    }
}

/// `left === right`: two arrays are equal only when they are the same array.
fn strict_equal(left: &Operand<'_>, right: &Operand<'_>) -> bool {
    match (left.scalar(), right.scalar()) {
        (Some(a), Some(b)) => scalar_equal(a, b),
        (None, None) => match (left, right) {
            (Operand::Ref(a), Operand::Ref(b)) => std::ptr::eq(*a, *b),
            _ => false,
        },
        _ => false,
    }
}

fn number_operand(value: f64) -> Operand<'static> {
    Operand::Owned(ScenarioScalar::Number(value))
}

fn selected_candidate(state: &SequenceState, selected: Option<usize>) -> Option<&CandidateState> {
    selected.and_then(|index| state.candidates.get(index))
}

/// `pathValue`: `None` is JavaScript `undefined`.
fn path_value<'a>(state: &'a SequenceState, path: &str, selected: Option<usize>) -> Option<Operand<'a>> {
    if path == "true" {
        return Some(Operand::Owned(ScenarioScalar::Bool(true)));
    }
    if path == "false" {
        return Some(Operand::Owned(ScenarioScalar::Bool(false)));
    }
    let chosen = selected_candidate(state, selected);
    if path == "selected.id" {
        return chosen.map(|candidate| Operand::Owned(ScenarioScalar::Text(candidate.id.clone())));
    }
    if path == "selected.category" {
        return chosen.and_then(|candidate| candidate.category.clone()).map(|category| Operand::Owned(ScenarioScalar::Text(category)));
    }
    if path == "selected.one_time" {
        return chosen.map(|candidate| Operand::Owned(ScenarioScalar::Bool(candidate.one_time)));
    }
    if path.starts_with("selected.") {
        return None;
    }
    if let Some(key) = path.strip_prefix("state.") {
        return state.values.get(key).map(Operand::Ref);
    }
    if path.starts_with("candidate.") {
        let parts: Vec<&str> = path.split('.').collect();
        let candidate = state.candidates.iter().find(|candidate| Some(candidate.id.as_str()) == parts.get(1).copied())?;
        match parts.get(2).copied() {
            Some("weight") => return Some(number_operand(candidate.weight)),
            Some("cap") => return candidate.cap.map(number_operand),
            Some("active") => return Some(Operand::Owned(ScenarioScalar::Bool(candidate.active))),
            _ => {}
        }
    }
    if path == "selection.timer_min_days" {
        return Some(number_operand(state.timer_min_days));
    }
    if path == "selection.timer_max_days" {
        return Some(number_operand(state.timer_max_days));
    }
    state.values.get(path).map(Operand::Ref)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Number,
    Identifier,
    Operator,
    Left,
    Right,
}

struct Token {
    kind: TokenKind,
    text: String,
}

/// `/^-?\d+(?:\.\d+)?/u` at the start of `rest`.
fn number_prefix(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let mut index = usize::from(bytes.first() == Some(&b'-'));
    let digits_start = index;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    if index == digits_start {
        return None;
    }
    if bytes.get(index) == Some(&b'.') && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) {
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
    }
    Some(index)
}

/// `/^[A-Za-z_][A-Za-z0-9_.]*/u` at the start of `rest`.
fn identifier_prefix(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut index = 1;
    while bytes.get(index).is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'.') {
        index += 1;
    }
    Some(index)
}

/// `/^(?:==|!=|<=|>=|[+*/<>-])/u` at the start of `rest`.
fn operator_prefix(rest: &str) -> Option<usize> {
    if ["==", "!=", "<=", ">="].iter().any(|operator| rest.starts_with(operator)) {
        return Some(2);
    }
    rest.chars().next().filter(|c| matches!(c, '+' | '*' | '/' | '<' | '>' | '-')).map(|_| 1)
}

fn tokenize(expression: &str) -> Option<Vec<Token>> {
    let mut output = Vec::new();
    let mut index = 0usize;
    while index < expression.len() {
        let rest = &expression[index..];
        let first = rest.chars().next()?;
        if is_js_space(first) {
            index += first.len_utf8();
            continue;
        }
        if let Some(length) = number_prefix(rest) {
            output.push(Token { kind: TokenKind::Number, text: rest[..length].to_string() });
            index += length;
            continue;
        }
        if let Some(length) = identifier_prefix(rest) {
            output.push(Token { kind: TokenKind::Identifier, text: rest[..length].to_string() });
            index += length;
            continue;
        }
        if let Some(length) = operator_prefix(rest) {
            output.push(Token { kind: TokenKind::Operator, text: rest[..length].to_string() });
            index += length;
            continue;
        }
        if first == '(' || first == ')' {
            output.push(Token { kind: if first == '(' { TokenKind::Left } else { TokenKind::Right }, text: first.to_string() });
            index += 1;
            continue;
        }
        return None;
    }
    Some(output)
}

struct ArithmeticParser<'s> {
    tokens: Vec<Token>,
    index: usize,
    state: &'s SequenceState,
    selected: Option<usize>,
    depth: usize,
}

impl ArithmeticParser<'_> {
    fn parse(&mut self) -> Option<f64> {
        let result = self.sum();
        if self.index == self.tokens.len() { result } else { None }
    }

    fn current_text(&self) -> Option<&str> {
        self.tokens.get(self.index).map(|token| token.text.as_str())
    }

    fn sum(&mut self) -> Option<f64> {
        if self.depth >= MAX_NESTING {
            return None;
        }
        self.depth += 1;
        let result = self.sum_inner();
        self.depth -= 1;
        result
    }

    fn sum_inner(&mut self) -> Option<f64> {
        let mut left = self.product();
        while left.is_some() && matches!(self.current_text(), Some("+" | "-")) {
            let operation = self.tokens[self.index].text.clone();
            self.index += 1;
            let right = self.product()?;
            let current = left?;
            left = Some(if operation == "+" { current + right } else { current - right });
        }
        left
    }

    fn product(&mut self) -> Option<f64> {
        let mut left = self.primary();
        while left.is_some() && matches!(self.current_text(), Some("*" | "/")) {
            let operation = self.tokens[self.index].text.clone();
            self.index += 1;
            let right = self.primary()?;
            if operation == "/" && right == 0.0 {
                return None;
            }
            let current = left?;
            left = Some(if operation == "*" { current * right } else { current / right });
        }
        left
    }

    fn take_kind(&mut self) -> Option<TokenKind> {
        let kind = self.tokens.get(self.index).map(|token| token.kind);
        self.index += 1;
        kind
    }

    fn primary(&mut self) -> Option<f64> {
        let token = self.tokens.get(self.index)?;
        let (kind, text) = (token.kind, token.text.clone());
        match kind {
            TokenKind::Number => {
                self.index += 1;
                text.parse::<f64>().ok()
            }
            TokenKind::Identifier if matches!(text.as_str(), "floor" | "ceil" | "round") => {
                self.index += 1;
                if self.take_kind() != Some(TokenKind::Left) {
                    return None;
                }
                let value = self.sum();
                if self.take_kind() != Some(TokenKind::Right) {
                    return None;
                }
                let value = value?;
                Some(match text.as_str() {
                    "floor" => value.floor(),
                    "ceil" => value.ceil(),
                    _ => js_round(value),
                })
            }
            TokenKind::Identifier => {
                self.index += 1;
                match path_value(self.state, &text, self.selected)?.scalar() {
                    Some(ScenarioScalar::Number(value)) => Some(*value),
                    _ => None,
                }
            }
            TokenKind::Left => {
                self.index += 1;
                let value = self.sum();
                if self.take_kind() != Some(TokenKind::Right) {
                    return None;
                }
                value
            }
            _ => None,
        }
    }
}

/// `numberExpression` of a text.
fn number_expression_text(expression: &str, state: &SequenceState, selected: Option<usize>) -> Option<f64> {
    let tokens = tokenize(expression)?;
    ArithmeticParser { tokens, index: 0, state, selected, depth: 0 }.parse()
}

/// `numberExpression` of a number, text, boolean, `null` or missing value.
fn number_expression_scalar(value: Option<&ScenarioScalar>, state: &SequenceState, selected: Option<usize>) -> Option<f64> {
    match value? {
        ScenarioScalar::Number(number) => Some(*number),
        ScenarioScalar::Text(text) => number_expression_text(text, state, selected),
        _ => None,
    }
}

fn number_expression_weight(value: &NumberOrText, state: &SequenceState, selected: Option<usize>) -> Option<f64> {
    match value {
        NumberOrText::Number(number) => Some(*number),
        NumberOrText::Text(text) => number_expression_text(text, state, selected),
    }
}

/// `/^(.*?)\s+(and|or)\s+(.*)$/u`: the text before the first `and` or `or` that stands between
/// white space, the operator and the rest. `.` never matches a line terminator.
fn split_boolean(source: &str) -> Option<(&str, &str, &str)> {
    let mut offset = 0usize;
    loop {
        let rest = &source[offset..];
        let after_space = rest.trim_start_matches(is_js_space);
        if after_space.len() < rest.len() {
            let operator = if after_space.starts_with("and") {
                Some("and")
            } else if after_space.starts_with("or") {
                Some("or")
            } else {
                None
            };
            if let Some(operator) = operator {
                let after_operator = &after_space[operator.len()..];
                let tail = after_operator.trim_start_matches(is_js_space);
                if tail.len() < after_operator.len() && !tail.chars().any(is_line_terminator) {
                    return Some((&source[..offset], operator, tail));
                }
            }
        }
        let next = rest.chars().next()?;
        if is_line_terminator(next) {
            return None;
        }
        offset += next.len_utf8();
    }
}

/// `/^(.*?)\s*(==|!=|<=|>=|<|>)\s*(.*?)$/u`.
fn split_comparison(source: &str) -> Option<(&str, &'static str, &str)> {
    let mut offset = 0usize;
    loop {
        let rest = &source[offset..];
        let after_space = rest.trim_start_matches(is_js_space);
        for operator in ["==", "!=", "<=", ">=", "<", ">"] {
            if let Some(after_operator) = after_space.strip_prefix(operator) {
                let tail = after_operator.trim_start_matches(is_js_space);
                if !tail.chars().any(is_line_terminator) {
                    return Some((&source[..offset], operator, tail));
                }
            }
        }
        let next = rest.chars().next()?;
        if is_line_terminator(next) {
            return None;
        }
        offset += next.len_utf8();
    }
}

/// `/^selected\.[A-Za-z0-9_]+$/u`: the part after `selected.`.
fn selected_name(source: &str) -> Option<&str> {
    let name = source.strip_prefix("selected.")?;
    (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')).then_some(name)
}

/// `condition`: `None` is JavaScript `undefined`.
fn condition(expression: &str, state: &SequenceState, selected: Option<usize>) -> Option<bool> {
    condition_at(expression, state, selected, 0)
}

fn condition_at(expression: &str, state: &SequenceState, selected: Option<usize>, depth: usize) -> Option<bool> {
    if depth >= MAX_NESTING {
        return None;
    }
    let source = trim_js(expression);
    if source == "true" {
        return Some(true);
    }
    if source == "false" {
        return Some(false);
    }
    if let Some(rest) = source.strip_prefix("not ") {
        return condition_at(rest, state, selected, depth + 1).map(|value| !value);
    }
    if let Some((left_text, operator, right_text)) = split_boolean(source) {
        let left = condition_at(left_text, state, selected, depth + 1);
        let right = condition_at(right_text, state, selected, depth + 1);
        let (left, right) = (left?, right?);
        return Some(if operator == "and" { left && right } else { left || right });
    }
    if let Some(name) = selected_name(source) {
        if let Some(Operand::Owned(ScenarioScalar::Bool(value))) = path_value(state, source, selected) {
            return Some(value);
        }
        return Some(state.selected_ids.iter().any(|id| id == name));
    }
    if let Some((left_text, operator, right_text)) = split_comparison(source) {
        let left_path = trim_js(left_text);
        let right_source = trim_js(right_text);
        let left = path_value(state, left_path, selected)
            .filter(|value| !value.is_null())
            .or_else(|| number_expression_text(left_path, state, selected).map(number_operand))?;
        let right = path_value(state, right_source, selected)
            .filter(|value| !value.is_null())
            .or_else(|| number_expression_text(right_source, state, selected).map(number_operand))
            .unwrap_or_else(|| Operand::Owned(ScenarioScalar::Text(right_source.to_string())));
        if operator == "==" {
            return Some(strict_equal(&left, &right));
        }
        if operator == "!=" {
            return Some(!strict_equal(&left, &right));
        }
        let (Some(ScenarioScalar::Number(a)), Some(ScenarioScalar::Number(b))) = (left.scalar(), right.scalar()) else {
            return None;
        };
        return Some(match operator {
            "<" => a < b,
            ">" => a > b,
            "<=" => a <= b,
            _ => a >= b,
        });
    }
    match path_value(state, source, selected)?.scalar() {
        Some(ScenarioScalar::Bool(value)) => Some(*value),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Transitions
// ---------------------------------------------------------------------------------------------

fn target_candidate(state: &SequenceState, target: &str, selected: Option<usize>) -> Option<usize> {
    if target == "selected.candidate" {
        return selected;
    }
    if !target.starts_with("candidate.") {
        return None;
    }
    let id = target.split('.').nth(1);
    state.candidates.iter().position(|candidate| Some(candidate.id.as_str()) == id)
}

/// The value of an action: `None` for a missing or `null` value (both `undefined` to the arithmetic).
fn action_value(action: &CustomPoolAction) -> Option<&ScenarioScalar> {
    action.value.as_ref().and_then(Option::as_ref)
}

/// `String(action.value)`: a missing value is `undefined`, a JSON `null` is `null`.
fn action_value_text(action: &CustomPoolAction) -> String {
    match &action.value {
        None => "undefined".to_string(),
        Some(None) | Some(Some(ScenarioScalar::Null)) => "null".to_string(),
        Some(Some(ScenarioScalar::Bool(value))) => value.to_string(),
        Some(Some(ScenarioScalar::Number(value))) => js_number_text(*value),
        Some(Some(ScenarioScalar::Text(text))) => text.clone(),
    }
}

fn combine(operation: &str, current: f64, value: f64) -> f64 {
    match operation {
        "set" => value,
        "add" => current + value,
        "multiply" => current * value,
        _ => js_min(current, value),
    }
}

fn apply_action(
    state: &mut SequenceState,
    manifest: &CustomWeightedPoolManifest,
    action: &CustomPoolAction,
    selected: Option<usize>,
    unresolved: &mut Vec<Unresolved>,
) {
    let rounding = manifest.selection.rounding.as_deref();
    let value = number_expression_scalar(action_value(action), state, selected);
    let operation = action.operation.as_str();
    let target = action.target.as_str();
    if operation == "terminate" {
        state.terminal = true;
        return;
    }
    if operation == "remove" {
        match target_candidate(state, target, selected) {
            Some(index) => state.candidates[index].active = false,
            None => record_issue(unresolved, issue("SEQUENCE_TARGET_UNRESOLVED", format!("Cannot remove {target}"), Some(target), None)),
        }
        return;
    }
    if operation == "reset_category" {
        let category = target.strip_prefix("category.").unwrap_or(target);
        let weight = rounded(value.unwrap_or(0.0), rounding);
        for candidate in state.candidates.iter_mut().filter(|candidate| candidate.category.as_deref() == Some(category)) {
            candidate.weight = weight;
        }
        return;
    }
    if operation == "reset_timer" {
        state.timer_min_days = manifest.selection.timer_min_days.unwrap_or(0.0);
        state.timer_max_days = manifest.selection.timer_max_days.unwrap_or(state.timer_min_days);
        return;
    }
    if operation == "compress_timer" {
        let Some(value) = value else {
            record_issue(unresolved, issue("SEQUENCE_VALUE_UNRESOLVED", format!("Cannot resolve {}", action_value_text(action)), Some(target), None));
            return;
        };
        state.timer_max_days = rounded(js_max(state.timer_min_days, state.timer_max_days - value), rounding);
        return;
    }
    let candidate = target_candidate(state, target, selected);
    let field = target.split('.').next_back().unwrap_or("");
    if operation == "cooldown" {
        match (candidate, value) {
            (Some(index), Some(value)) => state.candidates[index].cooldown_until = state.day + value,
            _ => record_issue(unresolved, issue("SEQUENCE_VALUE_UNRESOLVED", format!("Cannot apply cooldown {target}"), Some(target), None)),
        }
        return;
    }
    let Some(value) = value else {
        record_issue(unresolved, issue("SEQUENCE_VALUE_UNRESOLVED", format!("Cannot resolve {}", action_value_text(action)), Some(target), None));
        return;
    };
    if let Some(key) = target.strip_prefix("state.") {
        let current = match state.values.get(key) {
            Some(ScenarioValue::Scalar(ScenarioScalar::Number(number))) => *number,
            _ => 0.0,
        };
        state.values.insert(key.to_string(), ScenarioValue::Scalar(ScenarioScalar::Number(combine(operation, current, value))));
        return;
    }
    if let Some(index) = candidate.filter(|_| field == "weight" || field == "cap") {
        let candidate = &mut state.candidates[index];
        let current = if field == "weight" { candidate.weight } else { candidate.cap.unwrap_or(f64::INFINITY) };
        let next = combine(operation, current, value);
        if field == "weight" {
            candidate.weight = rounded(next, rounding);
        } else {
            candidate.cap = Some(rounded(next, rounding));
        }
        return;
    }
    record_issue(unresolved, issue("SEQUENCE_TARGET_UNRESOLVED", format!("Cannot update {target}"), Some(target), None));
}

/// The days one selection step can take: a fixed number or a range of whole days.
enum Cadence {
    Fixed(f64),
    Range { min: f64, length: f64 },
}

impl Cadence {
    fn length(&self) -> f64 {
        match self {
            Cadence::Fixed(_) => 1.0,
            Cadence::Range { length, .. } => *length,
        }
    }

    /// `days[index]`; `undefined` (here `NaN`) outside the array.
    fn at(&self, index: f64) -> f64 {
        match self {
            Cadence::Fixed(days) => {
                if index == 0.0 {
                    *days
                } else {
                    f64::NAN
                }
            }
            Cadence::Range { min, length } => {
                if index >= 0.0 && index < *length {
                    min + index
                } else {
                    f64::NAN
                }
            }
        }
    }
}

fn cadence_days(manifest: &CustomWeightedPoolManifest, state: &SequenceState) -> Result<Cadence, SequenceError> {
    match manifest.selection.cadence.as_str() {
        "daily" => return Ok(Cadence::Fixed(1.0)),
        "weekly" => return Ok(Cadence::Fixed(7.0)),
        "monthly" => return Ok(Cadence::Fixed(30.0)),
        _ => {}
    }
    let min = state.timer_min_days.ceil();
    let max = state.timer_max_days.floor();
    if max < min {
        return Ok(Cadence::Fixed(js_max(0.0, state.timer_min_days)));
    }
    let length = max - min + 1.0;
    if length.is_nan() {
        return Ok(Cadence::Range { min, length: 0.0 });
    }
    if length >= MAX_ARRAY_LENGTH {
        return Err(SequenceError::new("RANGE_ERROR", "Invalid array length", Value::Null));
    }
    Ok(Cadence::Range { min, length })
}

fn apply_recovery(state: &mut SequenceState, manifest: &CustomWeightedPoolManifest, elapsed: f64, unresolved: &mut Vec<Unresolved>) {
    let rounding = manifest.selection.rounding.as_deref();
    for recovery in manifest.recovery.iter().flatten() {
        let period = match recovery.cadence.as_str() {
            "daily" => 1.0,
            "weekly" => 7.0,
            _ => 30.0,
        };
        let occurrences = (elapsed / period).floor();
        if occurrences <= 0.0 {
            continue;
        }
        let candidate = target_candidate(state, &recovery.target, None);
        let amount = number_expression_weight(&recovery.amount, state, None);
        let (Some(index), Some(amount)) = (candidate, amount) else {
            record_issue(
                unresolved,
                issue("SEQUENCE_RECOVERY_UNRESOLVED", format!("Cannot resolve recovery {}", recovery.target), Some(&recovery.target), None),
            );
            continue;
        };
        let cap = match &recovery.cap {
            None => state.candidates[index].cap,
            Some(cap) => number_expression_weight(cap, state, None),
        };
        let candidate = &mut state.candidates[index];
        candidate.weight += amount * occurrences;
        if let Some(cap) = cap {
            candidate.weight = js_min(candidate.weight, cap);
        }
        candidate.weight = rounded(candidate.weight, rounding);
    }
}

/// `eligibleCandidates`: the indexes of the candidates that can be drawn now.
fn eligible_candidates(state: &SequenceState, manifest: &CustomWeightedPoolManifest, unresolved: &mut Vec<Unresolved>) -> Vec<usize> {
    let mut eligible = Vec::new();
    for (index, candidate) in state.candidates.iter().enumerate() {
        if !candidate.active || candidate.cooldown_until > state.day {
            continue;
        }
        if candidate.weight <= 0.0 {
            continue;
        }
        let expression = manifest.candidates.iter().find(|declared| declared.id == candidate.id).and_then(|declared| declared.eligible_when.as_deref());
        let Some(expression) = expression else {
            eligible.push(index);
            continue;
        };
        let result = condition(expression, state, Some(index));
        if result.is_none() {
            record_issue(unresolved, issue("SEQUENCE_ELIGIBILITY_UNRESOLVED", format!("Cannot resolve eligibility {expression}"), None, Some(&candidate.id)));
        }
        if result == Some(true) {
            eligible.push(index);
        }
    }
    eligible
}

struct Branch {
    selected: Vec<usize>,
    probability: f64,
}

fn selection_branches(state: &SequenceState, manifest: &CustomWeightedPoolManifest, unresolved: &mut Vec<Unresolved>) -> Vec<Branch> {
    let eligible = eligible_candidates(state, manifest, unresolved);
    if manifest.selection.mode == "categorical_weighted" {
        let total = eligible.iter().fold(0.0, |sum, index| sum + state.candidates[*index].weight);
        if total <= 0.0 {
            return vec![Branch { selected: Vec::new(), probability: 1.0 }];
        }
        return eligible.iter().map(|index| Branch { selected: vec![*index], probability: state.candidates[*index].weight / total }).collect();
    }
    if eligible.len() > 20 {
        record_issue(
            unresolved,
            Unresolved {
                code: "SEQUENCE_INDEPENDENT_COMBINATION_LIMIT".to_string(),
                message: "Independent custom pools above 20 eligible candidates require Monte Carlo sequence analysis".to_string(),
                path: None,
                candidate_id: None,
                provenance: None,
                details: None,
            },
        );
        return vec![Branch { selected: Vec::new(), probability: 1.0 }];
    }
    let mut branches = Vec::new();
    let combinations = 1u64 << eligible.len();
    for mask in 0..combinations {
        let mut selected = Vec::new();
        let mut probability = 1.0;
        for (position, index) in eligible.iter().enumerate() {
            let chance = independent_chance(state.candidates[*index].weight);
            if mask & (1u64 << position) != 0 {
                selected.push(*index);
                probability *= chance;
            } else {
                probability *= 1.0 - chance;
            }
        }
        if probability > 0.0 {
            branches.push(Branch { selected, probability });
        }
    }
    branches
}

/// `Math.max(0, Math.min(1, weight / 100))`.
fn independent_chance(weight: f64) -> f64 {
    js_max(0.0, js_min(1.0, weight / 100.0))
}

/// `advance`: the state after the selected candidates were drawn and the transitions ran.
fn advance(state: &SequenceState, manifest: &CustomWeightedPoolManifest, selected_candidates: &[usize], unresolved: &mut Vec<Unresolved>) -> SequenceState {
    let mut next = state.clone();
    next.step += 1.0;
    let actual_selections: Vec<usize> = selected_candidates
        .iter()
        .filter_map(|index| state.candidates.get(*index))
        .filter_map(|chosen| next.candidates.iter().position(|candidate| candidate.id == chosen.id))
        .collect();
    let subjects: Vec<Option<usize>> = if actual_selections.is_empty() { vec![None] } else { actual_selections.iter().map(|index| Some(*index)).collect() };
    for index in &actual_selections {
        let id = next.candidates[*index].id.clone();
        let day = next.day;
        next.selected_ids.push(id.clone());
        next.selection_days.entry(id).or_default().push(day);
        let cooldown_days = next.candidates[*index].cooldown_days;
        if cooldown_days > 0.0 {
            next.candidates[*index].cooldown_until = day + cooldown_days;
        }
    }
    for subject in subjects {
        for transition in &manifest.transitions {
            let Some(applies) = condition(&transition.when, &next, subject) else {
                record_issue(unresolved, issue("SEQUENCE_TRANSITION_UNRESOLVED", format!("Cannot resolve transition {}", transition.when), None, None));
                continue;
            };
            if !applies {
                continue;
            }
            for action in &transition.actions {
                apply_action(&mut next, manifest, action, subject, unresolved);
            }
        }
        if let Some(index) = subject.filter(|index| next.candidates[*index].one_time) {
            next.candidates[index].active = false;
        }
    }
    next
}

fn initial_state(manifest: &CustomWeightedPoolManifest, scenario: &Scenario) -> Result<SequenceState, SequenceError> {
    let mut values: Map<ScenarioValue> = Map::new();
    for (key, value) in manifest.state.iter().flatten() {
        values.insert(key.clone(), ScenarioValue::Scalar(value.clone()));
    }
    for (key, value) in &scenario.state {
        values.insert(key.clone(), value.clone());
    }
    let timer_min_days = manifest.selection.timer_min_days.unwrap_or(0.0);
    let mut state = SequenceState {
        day: 0.0,
        step: 0.0,
        values,
        candidates: Vec::new(),
        timer_min_days,
        timer_max_days: manifest.selection.timer_max_days.unwrap_or(manifest.selection.timer_min_days.unwrap_or(0.0)),
        terminal: false,
        selected_ids: Vec::new(),
        selection_days: IndexMap::new(),
    };
    let rounding = manifest.selection.rounding.as_deref();
    let mut candidate_ids: HashSet<&str> = HashSet::new();
    let mut candidates = Vec::with_capacity(manifest.candidates.len());
    for candidate in &manifest.candidates {
        if !candidate_ids.insert(candidate.id.as_str()) {
            return Err(SequenceError::new(
                "SEQUENCE_CANDIDATE_DUPLICATE",
                "Custom pool candidate IDs must be unique",
                serde_json::json!({ "id": candidate.id }),
            ));
        }
        let weight = number_expression_weight(&candidate.weight, &state, None);
        // A declared cap that does not resolve is `undefined`, which the finite check lets pass.
        let cap = candidate.cap.as_ref().and_then(|cap| number_expression_weight(cap, &state, None));
        let weight = match weight {
            Some(weight) if weight.is_finite() && cap.is_none_or(f64::is_finite) => weight,
            _ => {
                return Err(SequenceError::new(
                    "SEQUENCE_INITIAL_VALUE_INVALID",
                    "Initial custom pool weights and caps must resolve from manifest or scenario state",
                    serde_json::json!({ "id": candidate.id }),
                ));
            }
        };
        let bounded = match cap {
            None => weight,
            Some(cap) => js_min(weight, cap),
        };
        candidates.push(CandidateState {
            id: candidate.id.clone(),
            category: candidate.category.clone(),
            weight: rounded(bounded, rounding),
            cap: cap.map(|cap| rounded(cap, rounding)),
            active: true,
            one_time: candidate.one_time.unwrap_or(false),
            cooldown_days: candidate.cooldown_days.unwrap_or(0.0),
            cooldown_until: 0.0,
        });
    }
    state.candidates = candidates;
    Ok(state)
}

/// One candidate of [`CustomPoolPointEvaluation`].
#[derive(Clone, Debug, PartialEq)]
pub struct CustomPoolPointCandidate {
    pub id: String,
    pub weight: f64,
    pub eligible: bool,
    pub probability: f64,
}

/// `CustomPoolPointEvaluation`.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomPoolPointEvaluation {
    pub candidates: Vec<CustomPoolPointCandidate>,
    pub pool_total: f64,
    pub unresolved: Vec<Unresolved>,
}

/// `evaluateCustomPoolPoint`: one declared dynamic pool at the supplied scenario state, before
/// any transition runs.
pub fn evaluate_custom_pool_point(manifest: &CustomWeightedPoolManifest, scenario: &Scenario) -> Result<CustomPoolPointEvaluation, SequenceError> {
    let state = initial_state(manifest, scenario)?;
    let mut unresolved = Vec::new();
    let eligible = eligible_candidates(&state, manifest, &mut unresolved);
    let pool_total = eligible.iter().fold(0.0, |sum, index| sum + state.candidates[*index].weight);
    let categorical = manifest.selection.mode == "categorical_weighted";
    let candidates = state
        .candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let is_eligible = eligible.contains(&index);
            let probability = if !is_eligible {
                0.0
            } else if categorical {
                if pool_total <= 0.0 { 0.0 } else { candidate.weight / pool_total }
            } else {
                independent_chance(candidate.weight)
            };
            CustomPoolPointCandidate { id: candidate.id.clone(), weight: candidate.weight, eligible: is_eligible, probability }
        })
        .collect();
    Ok(CustomPoolPointEvaluation { candidates, pool_total, unresolved })
}

// ---------------------------------------------------------------------------------------------
// Aggregation
// ---------------------------------------------------------------------------------------------

fn finite_json(value: f64) -> Result<Value, SequenceError> {
    Number::from_f64(value).map(Value::Number).ok_or_else(|| SequenceError::new("TYPE_ERROR", "Canonical JSON cannot contain non-finite numbers", Value::Null))
}

fn scalar_json(scalar: &ScenarioScalar) -> Result<Value, SequenceError> {
    Ok(match scalar {
        ScenarioScalar::Null => Value::Null,
        ScenarioScalar::Bool(value) => Value::Bool(*value),
        ScenarioScalar::Number(value) => finite_json(*value)?,
        ScenarioScalar::Text(text) => Value::String(text.clone()),
    })
}

/// `canonicalJson(state)`: two states with the same text are one state of the distribution.
fn state_key(state: &SequenceState) -> Result<String, SequenceError> {
    let mut object = serde_json::Map::new();
    object.insert("day".to_string(), finite_json(state.day)?);
    object.insert("step".to_string(), finite_json(state.step)?);
    let mut values = serde_json::Map::new();
    for (key, value) in &state.values {
        let json = match value {
            ScenarioValue::Scalar(scalar) => scalar_json(scalar)?,
            ScenarioValue::List(items) => Value::Array(items.iter().map(scalar_json).collect::<Result<Vec<_>, _>>()?),
        };
        values.insert(key.clone(), json);
    }
    object.insert("values".to_string(), Value::Object(values));
    let mut candidates = Vec::with_capacity(state.candidates.len());
    for candidate in &state.candidates {
        let mut item = serde_json::Map::new();
        item.insert("id".to_string(), Value::String(candidate.id.clone()));
        if let Some(category) = &candidate.category {
            item.insert("category".to_string(), Value::String(category.clone()));
        }
        item.insert("weight".to_string(), finite_json(candidate.weight)?);
        if let Some(cap) = candidate.cap {
            item.insert("cap".to_string(), finite_json(cap)?);
        }
        item.insert("active".to_string(), Value::Bool(candidate.active));
        item.insert("oneTime".to_string(), Value::Bool(candidate.one_time));
        item.insert("cooldownDays".to_string(), finite_json(candidate.cooldown_days)?);
        item.insert("cooldownUntil".to_string(), finite_json(candidate.cooldown_until)?);
        candidates.push(Value::Object(item));
    }
    object.insert("candidates".to_string(), Value::Array(candidates));
    object.insert("timerMinDays".to_string(), finite_json(state.timer_min_days)?);
    object.insert("timerMaxDays".to_string(), finite_json(state.timer_max_days)?);
    object.insert("terminal".to_string(), Value::Bool(state.terminal));
    object.insert("selectedIds".to_string(), Value::Array(state.selected_ids.iter().map(|id| Value::String(id.clone())).collect()));
    let mut days = serde_json::Map::new();
    for (id, list) in &state.selection_days {
        days.insert(id.clone(), Value::Array(list.iter().map(|day| finite_json(*day)).collect::<Result<Vec<_>, _>>()?));
    }
    object.insert("selectionDays".to_string(), Value::Object(days));
    Ok(canonical_json(&Value::Object(object)))
}

fn selection_count(state: &SequenceState, id: &str) -> usize {
    state.selected_ids.iter().filter(|selected| selected.as_str() == id).count()
}

fn add_aggregate(aggregate: &mut Aggregate, state: &SequenceState, probability: f64, manifest: &CustomWeightedPoolManifest) {
    if state.terminal {
        aggregate.terminal += probability;
    }
    for (index, candidate) in manifest.candidates.iter().enumerate() {
        let selections = selection_count(state, &candidate.id);
        aggregate.selections[index] += selections as f64 * probability;
        if selections > 0 {
            aggregate.ever[index] += probability;
        }
    }
}

fn leading_candidate<'m>(aggregate: &Aggregate, manifest: &'m CustomWeightedPoolManifest) -> Option<&'m str> {
    let mut leader: Option<usize> = None;
    let mut maximum = 0.0;
    for (index, selections) in aggregate.selections.iter().enumerate() {
        if *selections > maximum {
            maximum = *selections;
            leader = Some(index);
        }
    }
    leader.and_then(|index| manifest.candidates.get(index)).map(|candidate| candidate.id.as_str())
}

/// The category ids of the manifest, sorted by UTF-16 code units, each once.
fn category_ids(manifest: &CustomWeightedPoolManifest) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for category in manifest.candidates.iter().filter_map(|candidate| candidate.category.as_ref()) {
        if !ids.contains(category) {
            ids.push(category.clone());
        }
    }
    ids.sort_by(|a, b| compare_code_units(a, b));
    ids
}

/// The first day a category was drawn in a state: the minimum over its candidates' first days.
fn category_first_day(manifest: &CustomWeightedPoolManifest, state: &SequenceState, category: &str) -> Option<f64> {
    let mut first: Option<f64> = None;
    for candidate in manifest.candidates.iter().filter(|candidate| candidate.category.as_deref() == Some(category)) {
        if let Some(day) = state.selection_days.get(&candidate.id).and_then(|days| days.first()) {
            first = Some(match first {
                None => *day,
                Some(current) => js_min(current, *day),
            });
        }
    }
    first
}

fn count_entries(counts: &IndexMap<u64, f64>) -> Vec<(u64, f64)> {
    let mut entries: Vec<(u64, f64)> = counts.iter().map(|(count, total)| (*count, *total)).collect();
    entries.sort_by_key(|(count, _)| *count);
    entries
}

struct PathAggregate {
    candidate_ids: Vec<String>,
    probability: f64,
    terminal: bool,
    end_day: f64,
}

fn top_paths(paths: impl Iterator<Item = PathAggregate>) -> Vec<SequencePath> {
    let mut all: Vec<SequencePath> = paths
        .map(|path| SequencePath { candidate_ids: path.candidate_ids, probability: path.probability, terminal: path.terminal, end_day: path.end_day })
        .collect();
    js_sort_by(&mut all, |left, right| diff_order(right.probability - left.probability));
    all.truncate(20);
    all
}

/// Add `probability` to the state at `key`, keeping the first position of the key.
fn merge_state(next: &mut IndexMap<String, WeightedState>, key: String, state: SequenceState, probability: f64) {
    let existing = next.get(&key).map_or(0.0, |item| item.probability);
    next.insert(key, WeightedState { state, probability: probability + existing });
}

// ---------------------------------------------------------------------------------------------
// Exact distribution
// ---------------------------------------------------------------------------------------------

fn exact_sequence(
    manifest: &CustomWeightedPoolManifest,
    scenario: &Scenario,
    horizon_days: f64,
    max_steps: f64,
    cancelled: &dyn Fn() -> bool,
    unresolved: &mut Vec<Unresolved>,
) -> Result<SequenceSummary, SequenceError> {
    let mut distribution: IndexMap<String, WeightedState> = IndexMap::new();
    let start = initial_state(manifest, scenario)?;
    distribution.insert(state_key(&start)?, WeightedState { state: start, probability: 1.0 });
    let mut aggregate = Aggregate::new(manifest);
    let mut method = "exact_state_distribution";
    let mut omitted_probability = 0.0;
    let mut completed_steps = 0.0;
    let mut step = 0.0;
    while step < max_steps {
        if cancelled() {
            return Err(aborted());
        }
        let mut next: IndexMap<String, WeightedState> = IndexMap::new();
        let mut active = false;
        for item in distribution.values() {
            let (state, probability) = (&item.state, item.probability);
            if state.terminal || state.day >= horizon_days {
                merge_state(&mut next, state_key(state)?, state.clone(), probability);
                continue;
            }
            active = true;
            let days = cadence_days(manifest, state)?;
            let length = days.length();
            let mut position = 0.0;
            while position < length {
                let elapsed = days.at(position);
                position += 1.0;
                let elapsed_probability = probability / length;
                let mut selection_state = state.clone();
                let actual_elapsed = js_min(elapsed, horizon_days - state.day);
                selection_state.day += actual_elapsed;
                apply_recovery(&mut selection_state, manifest, actual_elapsed, unresolved);
                if elapsed > horizon_days - state.day {
                    let key = state_key(&selection_state)?;
                    merge_state(&mut next, key, selection_state, elapsed_probability);
                    continue;
                }
                for selection in selection_branches(&selection_state, manifest, unresolved) {
                    let advanced = advance(&selection_state, manifest, &selection.selected, unresolved);
                    let key = state_key(&advanced)?;
                    merge_state(&mut next, key, advanced, elapsed_probability * selection.probability);
                }
            }
        }
        distribution = next;
        completed_steps = step + 1.0;
        if distribution.len() > EXACT_STATE_LIMIT {
            method = "bounded_beam";
            let mut slots: Vec<Option<WeightedState>> = distribution.into_values().map(Some).collect();
            let mut order: Vec<(f64, usize)> =
                slots.iter().enumerate().map(|(index, slot)| (slot.as_ref().map_or(0.0, |item| item.probability), index)).collect();
            js_sort_by(&mut order, |left, right| diff_order(right.0 - left.0));
            let mut retained: IndexMap<String, WeightedState> = IndexMap::new();
            // `omittedProbability += slice.reduce(...)`: the dropped sum is formed first.
            let mut dropped = 0.0;
            for (rank, (probability, index)) in order.iter().enumerate() {
                if rank >= BEAM_STATE_LIMIT {
                    dropped += *probability;
                    continue;
                }
                if let Some(item) = slots[*index].take() {
                    retained.insert(state_key(&item.state)?, item);
                }
            }
            omitted_probability += dropped;
            distribution = retained;
        }
        let mut snapshot = Aggregate::new(manifest);
        for item in distribution.values() {
            add_aggregate(&mut snapshot, &item.state, item.probability, manifest);
        }
        let leader = leading_candidate(&snapshot, manifest).map(str::to_string);
        let day = distribution.values().fold(0.0, |maximum, item| js_max(maximum, item.state.day));
        aggregate.timeline.push(SequenceTimelineEntry { step: step + 1.0, day, leading_candidate: leader, terminal_probability: snapshot.terminal });
        if !active {
            break;
        }
        step += 1.0;
    }
    for item in distribution.values() {
        add_aggregate(&mut aggregate, &item.state, item.probability, manifest);
    }
    let categories = category_ids(manifest);
    let candidate_count = manifest.candidates.len();
    let mut paths: IndexMap<Vec<String>, PathAggregate> = IndexMap::new();
    let mut count_distributions: Vec<IndexMap<u64, f64>> = vec![IndexMap::new(); candidate_count];
    let mut category_next = vec![0.0; categories.len()];
    let mut category_ever = vec![0.0; categories.len()];
    let mut category_first_day_totals = vec![0.0; categories.len()];
    let mut next_selection_probabilities = vec![0.0; candidate_count];
    let mut first_day_totals = vec![0.0; candidate_count];
    for item in distribution.values() {
        let state = &item.state;
        match paths.get_mut(&state.selected_ids) {
            None => {
                paths.insert(
                    state.selected_ids.clone(),
                    PathAggregate { candidate_ids: state.selected_ids.clone(), probability: item.probability, terminal: state.terminal, end_day: state.day },
                );
            }
            Some(path) => {
                path.probability += item.probability;
                path.terminal = path.terminal || state.terminal;
                path.end_day = js_max(path.end_day, state.day);
            }
        }
        for (index, candidate) in manifest.candidates.iter().enumerate() {
            let count = selection_count(state, &candidate.id) as u64;
            *count_distributions[index].entry(count).or_insert(0.0) += item.probability;
            if state.selected_ids.first() == Some(&candidate.id) {
                next_selection_probabilities[index] += item.probability;
            }
            if let Some(day) = state.selection_days.get(&candidate.id).and_then(|days| days.first()) {
                first_day_totals[index] += *day * item.probability;
            }
        }
        let first_category = state
            .selected_ids
            .first()
            .and_then(|id| manifest.candidates.iter().find(|candidate| &candidate.id == id))
            .and_then(|candidate| candidate.category.as_ref());
        if let Some(position) = first_category.and_then(|category| categories.iter().position(|id| id == category)) {
            category_next[position] += item.probability;
        }
        for (position, category) in categories.iter().enumerate() {
            let Some(first_day) = category_first_day(manifest, state, category) else { continue };
            category_ever[position] += item.probability;
            category_first_day_totals[position] += first_day * item.probability;
        }
    }
    let candidates = manifest
        .candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| SequenceCandidate {
            id: candidate.id.clone(),
            next_selection_probability: next_selection_probabilities[index],
            expected_selections: aggregate.selections[index],
            ever_selected_probability: aggregate.ever[index],
            starvation_probability: js_max(0.0, 1.0 - aggregate.ever[index]),
            expected_first_selection_day: if aggregate.ever[index] <= 0.0 { None } else { Some(first_day_totals[index] / aggregate.ever[index]) },
            count_distribution: count_entries(&count_distributions[index])
                .into_iter()
                .map(|(count, probability)| CountProbability { count: count as f64, probability })
                .collect(),
        })
        .collect();
    let category_summaries = categories
        .iter()
        .enumerate()
        .map(|(position, category)| {
            let expected_selections = manifest
                .candidates
                .iter()
                .enumerate()
                .filter(|(_, candidate)| candidate.category.as_ref() == Some(category))
                .fold(0.0, |sum, (index, _)| sum + aggregate.selections[index]);
            SequenceCategory {
                id: category.clone(),
                next_selection_probability: category_next[position],
                expected_selections,
                ever_selected_probability: category_ever[position],
                starvation_probability: js_max(0.0, 1.0 - category_ever[position]),
                expected_first_selection_day: if category_ever[position] <= 0.0 {
                    None
                } else {
                    Some(category_first_day_totals[position] / category_ever[position])
                },
            }
        })
        .collect();
    Ok(SequenceSummary {
        scenario_id: scenario.id.clone(),
        method: method.to_string(),
        steps: completed_steps,
        samples: None,
        seed: None,
        rng: None,
        stopping_rule: None,
        confidence_level: None,
        terminal_probability: aggregate.terminal,
        state_count: distribution.len() as f64,
        omitted_probability: if omitted_probability > 0.0 { Some(omitted_probability) } else { None },
        candidates,
        categories: category_summaries,
        top_paths: top_paths(paths.into_values()),
        timeline: aggregate.timeline,
    })
}

// ---------------------------------------------------------------------------------------------
// Monte Carlo
// ---------------------------------------------------------------------------------------------

struct PathCount {
    candidate_ids: Vec<String>,
    count: f64,
    terminal: bool,
    end_day: f64,
}

#[allow(clippy::too_many_arguments)]
fn monte_carlo_sequence(
    manifest: &CustomWeightedPoolManifest,
    scenario: &Scenario,
    horizon_days: f64,
    max_steps: f64,
    samples: f64,
    seed: f64,
    confidence_level: f64,
    cancelled: &dyn Fn() -> bool,
    unresolved: &mut Vec<Unresolved>,
) -> Result<SequenceSummary, SequenceError> {
    let mut random = DeterministicRandom::new(seed);
    let candidate_count = manifest.candidates.len();
    let mut selections = vec![0.0; candidate_count];
    let mut ever = vec![0.0; candidate_count];
    let mut next = vec![0.0; candidate_count];
    let mut first_day_totals = vec![0.0; candidate_count];
    let mut count_distributions: Vec<IndexMap<u64, f64>> = vec![IndexMap::new(); candidate_count];
    let categories = category_ids(manifest);
    let mut category_next = vec![0.0; categories.len()];
    let mut category_ever = vec![0.0; categories.len()];
    let mut category_first_day_totals = vec![0.0; categories.len()];
    let mut path_counts: IndexMap<Vec<String>, PathCount> = IndexMap::new();
    let categorical = manifest.selection.mode == "categorical_weighted";
    let mut terminal = 0.0;
    let mut maximum_steps = 0.0;
    let mut sample = 0.0;
    let mut sample_index = 0u64;
    while sample < samples {
        if sample_index & 1023 == 0 && cancelled() {
            return Err(aborted());
        }
        let mut state = initial_state(manifest, scenario)?;
        while !state.terminal && state.day < horizon_days && state.step < max_steps {
            let days = cadence_days(manifest, &state)?;
            let length = days.length();
            let elapsed = days.at(js_min(length - 1.0, (random.next() * length).floor()));
            let mut selection_state = state.clone();
            let actual_elapsed = js_min(elapsed, horizon_days - state.day);
            selection_state.day += actual_elapsed;
            apply_recovery(&mut selection_state, manifest, actual_elapsed, unresolved);
            if elapsed > horizon_days - state.day {
                state = selection_state;
                break;
            }
            let eligible = eligible_candidates(&selection_state, manifest, unresolved);
            let mut selected: Vec<usize> = Vec::new();
            if categorical {
                let total = eligible.iter().fold(0.0, |sum, index| sum + selection_state.candidates[*index].weight);
                if total > 0.0 {
                    let mut draw = random.next() * total;
                    for index in &eligible {
                        draw -= selection_state.candidates[*index].weight;
                        if draw <= 0.0 {
                            selected = vec![*index];
                            break;
                        }
                    }
                }
            } else {
                for index in &eligible {
                    if random.next() < independent_chance(selection_state.candidates[*index].weight) {
                        selected.push(*index);
                    }
                }
            }
            state = advance(&selection_state, manifest, &selected, unresolved);
        }
        maximum_steps = js_max(maximum_steps, state.step);
        if state.terminal {
            terminal += 1.0;
        }
        match path_counts.get_mut(&state.selected_ids) {
            None => {
                path_counts.insert(
                    state.selected_ids.clone(),
                    PathCount { candidate_ids: state.selected_ids.clone(), count: 1.0, terminal: state.terminal, end_day: state.day },
                );
            }
            Some(path) => {
                path.count += 1.0;
                path.terminal = path.terminal || state.terminal;
                path.end_day = js_max(path.end_day, state.day);
            }
        }
        for (index, candidate) in manifest.candidates.iter().enumerate() {
            let count = selection_count(&state, &candidate.id);
            selections[index] += count as f64;
            if count > 0 {
                ever[index] += 1.0;
            }
            *count_distributions[index].entry(count as u64).or_insert(0.0) += 1.0;
            if state.selected_ids.first() == Some(&candidate.id) {
                next[index] += 1.0;
            }
            if let Some(day) = state.selection_days.get(&candidate.id).and_then(|days| days.first()) {
                first_day_totals[index] += *day;
            }
        }
        let first_category = state
            .selected_ids
            .first()
            .and_then(|id| manifest.candidates.iter().find(|candidate| &candidate.id == id))
            .and_then(|candidate| candidate.category.as_ref());
        if let Some(position) = first_category.and_then(|category| categories.iter().position(|id| id == category)) {
            category_next[position] += 1.0;
        }
        for (position, category) in categories.iter().enumerate() {
            let Some(first_day) = category_first_day(manifest, &state, category) else { continue };
            category_ever[position] += 1.0;
            category_first_day_totals[position] += first_day;
        }
        sample += 1.0;
        sample_index += 1;
    }
    let candidates = manifest
        .candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| SequenceCandidate {
            id: candidate.id.clone(),
            next_selection_probability: next[index] / samples,
            expected_selections: selections[index] / samples,
            ever_selected_probability: ever[index] / samples,
            starvation_probability: 1.0 - ever[index] / samples,
            expected_first_selection_day: if ever[index] == 0.0 { None } else { Some(first_day_totals[index] / ever[index]) },
            count_distribution: count_entries(&count_distributions[index])
                .into_iter()
                .map(|(count, observations)| CountProbability { count: count as f64, probability: observations / samples })
                .collect(),
        })
        .collect();
    let category_summaries = categories
        .iter()
        .enumerate()
        .map(|(position, category)| {
            let selection_total = manifest
                .candidates
                .iter()
                .enumerate()
                .filter(|(_, candidate)| candidate.category.as_ref() == Some(category))
                .fold(0.0, |sum, (index, _)| sum + selections[index]);
            SequenceCategory {
                id: category.clone(),
                next_selection_probability: category_next[position] / samples,
                expected_selections: selection_total / samples,
                ever_selected_probability: category_ever[position] / samples,
                starvation_probability: 1.0 - category_ever[position] / samples,
                expected_first_selection_day: if category_ever[position] == 0.0 {
                    None
                } else {
                    Some(category_first_day_totals[position] / category_ever[position])
                },
            }
        })
        .collect();
    Ok(SequenceSummary {
        scenario_id: scenario.id.clone(),
        method: "seeded_monte_carlo".to_string(),
        steps: maximum_steps,
        samples: Some(samples),
        seed: Some(seed),
        rng: Some("mulberry32".to_string()),
        stopping_rule: Some("fixed_sample_budget".to_string()),
        confidence_level: Some(confidence_level),
        terminal_probability: terminal / samples,
        state_count: samples,
        omitted_probability: None,
        candidates,
        categories: category_summaries,
        top_paths: top_paths(path_counts.into_values().map(|path| PathAggregate {
            candidate_ids: path.candidate_ids,
            probability: path.count / samples,
            terminal: path.terminal,
            end_day: path.end_day,
        })),
        timeline: Vec::new(),
    })
}

/// The answer of [`analyze_sequence`]: the summary and every unresolved issue met on the way.
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceAnalysis {
    pub summary: SequenceSummary,
    pub unresolved: Vec<Unresolved>,
}

/// `analyzeSequence`: the exact distribution when the pool is small, a seeded Monte Carlo run
/// otherwise. `cancelled` is polled once per step (exact) or per 1,024 samples (Monte Carlo).
#[allow(clippy::too_many_arguments)]
pub fn analyze_sequence(
    manifest: &CustomWeightedPoolManifest,
    scenario: &Scenario,
    horizon_days: f64,
    max_steps: f64,
    samples: f64,
    seed: f64,
    confidence_level: f64,
    cancelled: &dyn Fn() -> bool,
) -> Result<SequenceAnalysis, SequenceError> {
    let mut unresolved = Vec::new();
    let timer_span = manifest.selection.timer_max_days.unwrap_or(1.0) - manifest.selection.timer_min_days.unwrap_or(1.0) + 1.0;
    let estimated_branching = manifest.candidates.len() as f64 * js_max(1.0, timer_span.ceil());
    let use_monte_carlo = estimated_branching > 50.0
        || max_steps > 250.0
        || manifest.candidates.len() > 20
        || (manifest.selection.mode == "independent_chances" && manifest.candidates.len() > 10);
    let summary = if use_monte_carlo {
        monte_carlo_sequence(manifest, scenario, horizon_days, max_steps, samples, seed, confidence_level, cancelled, &mut unresolved)?
    } else {
        exact_sequence(manifest, scenario, horizon_days, max_steps, cancelled, &mut unresolved)?
    };
    Ok(SequenceAnalysis { summary, unresolved })
}

#[cfg(test)]
#[path = "sequence_tests.rs"]
mod tests;
