//! Exact value evaluation of a weight block: `base`, `add`, `factor`, `days`, `months`, `years`
//! and conditional `modifier` blocks over rational intervals.
//!
//! Ported from `src/hoi4_agent_tools/probability/value-evaluator.ts` (`evaluateValueBlock`,
//! `evaluateCandidateValue`, `expressionValue`, `nodeProvenance`, `conditionSignature`), commit
//! `a21e67d8`. A candidate is passed as a [`ValueSubject`] (its id, document and provenance), so
//! the same code evaluates a source candidate, a scope-pool candidate and an MTTH definition
//! (which the TypeScript expressed as a copied candidate with another document).
//!
//! Differences from the TypeScript: the TypeScript matched an AST node's path by object
//! identity, which the Rust AST cannot copy, so `hoi4_conditions::condition::ast_path_for` finds
//! the node by its byte range; a `modifier` condition block is rebuilt by [`condition_block`] as
//! a copy of the original entries (the TypeScript spread the block and kept the entry objects).

use std::cmp::Ordering;

use hoi4_engine::symbol_index::reader::{Assignment, Block, Entry, Value as AstValue, is_js_space};
use serde_json::Value;

use crate::condition::{ConditionSubject, ast_path_for, evaluate_trigger_block, node_location};
use crate::definitions::{Definition, Definitions};
use crate::model::{
    Provenance, Scenario, ScenarioScalar, ScenarioValue, SourceDocument, TraceOperation, TriState, Unresolved, ValueTraceStep, WeightedCandidate,
};
use crate::rational::Rational;
use crate::scenario_state::{ScopeContext, scoped_expression_value};

/// A closed interval of exact values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RationalInterval {
    pub min: Rational,
    pub max: Rational,
}

impl RationalInterval {
    /// `interval(value)`: the degenerate interval of one value.
    pub fn point(value: &Rational) -> RationalInterval {
        RationalInterval { min: value.clone(), max: value.clone() }
    }

    /// True when `min` and `max` are the same number.
    pub fn is_point(&self) -> bool {
        self.min.compare(&self.max) == Ordering::Equal
    }
}

/// The result of evaluating a value expression or block.
#[derive(Clone, Debug, Default)]
pub struct ValueEvaluation {
    pub value: Option<Rational>,
    pub interval: Option<RationalInterval>,
    pub trace: Vec<ValueTraceStep>,
    pub unresolved: Vec<Unresolved>,
    pub referenced_provenance: Vec<Provenance>,
}

/// What the value evaluator needs of a candidate: its id, the document its AST nodes belong to
/// and its provenance (the first entry is the candidate's own source).
#[derive(Clone, Copy)]
pub struct ValueSubject<'a> {
    pub id: &'a str,
    pub document: Option<&'a SourceDocument<'a>>,
    pub provenance: &'a [Provenance],
}

impl<'a> ValueSubject<'a> {
    pub fn of(candidate: &'a WeightedCandidate<'a>) -> ValueSubject<'a> {
        ValueSubject { id: &candidate.id, document: candidate.document, provenance: &candidate.provenance }
    }

    fn source(&self) -> Option<&'a Provenance> {
        self.provenance.first()
    }
}

/// An unresolved item with only a code and a message.
pub fn unresolved(code: &str, message: String) -> Unresolved {
    Unresolved { code: code.to_string(), message, path: None, candidate_id: None, provenance: None, details: None }
}

fn append_reference(mut evaluated: ValueEvaluation, reference: Provenance) -> ValueEvaluation {
    evaluated.referenced_provenance.insert(0, reference);
    evaluated
}

/// `multiplyIntervals`: the extremes of the four products.
pub fn multiply_intervals(left: &RationalInterval, right: &RationalInterval) -> RationalInterval {
    let mut products = [left.min.multiply(&right.min), left.min.multiply(&right.max), left.max.multiply(&right.min), left.max.multiply(&right.max)];
    products.sort_by(|a, b| a.compare(b));
    RationalInterval { min: products[0].clone(), max: products[3].clone() }
}

fn add_intervals(left: &RationalInterval, right: &RationalInterval) -> RationalInterval {
    RationalInterval { min: left.min.add(&right.min), max: left.max.add(&right.max) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Base,
    Add,
    Factor,
}

impl Operation {
    fn trace(self) -> TraceOperation {
        match self {
            Operation::Base => TraceOperation::Base,
            Operation::Add => TraceOperation::Add,
            Operation::Factor => TraceOperation::Factor,
        }
    }
}

fn apply_operation(current: &RationalInterval, operation: Operation, operand: &RationalInterval) -> RationalInterval {
    match operation {
        Operation::Base => operand.clone(),
        Operation::Add => add_intervals(current, operand),
        Operation::Factor => multiply_intervals(current, operand),
    }
}

/// `nodeProvenance`: the candidate's source with the location of one assignment.
pub fn node_provenance(subject: &ValueSubject<'_>, assignment: &Assignment<'_>, symbol: &str) -> Option<Provenance> {
    let source = subject.source()?;
    let Some(document) = subject.document else {
        return Some(source.clone());
    };
    let mut provenance = source.clone();
    provenance.location = Some(node_location(document, assignment.key.start, assignment.end(), Some(symbol)));
    if let Some(ast_path) = ast_path_for(document, assignment.key.start, assignment.end()) {
        provenance.ast_path = Some(ast_path);
    }
    provenance.symbol = Some(symbol.to_string());
    Some(provenance)
}

/// The provenance of a definition node: its file, location, path and symbol.
fn definition_provenance<T>(definition: &Definition<'_, T>, symbol: &str, helper_chain: Option<Vec<String>>) -> Provenance {
    let document = definition.document;
    let (start, end) = (definition.node.key.start, definition.node.end());
    Provenance {
        path: definition.file.display_path.clone(),
        root_kind: document.root_kind.clone(),
        load_order: document.load_order,
        source_hash: definition.file.sha256.clone(),
        location: Some(node_location(document, start, end, Some(symbol))),
        ast_path: ast_path_for(document, start, end),
        symbol: Some(symbol.to_string()),
        helper_chain,
    }
}

fn clone_entry<'a>(entry: &Entry<'a>) -> Entry<'a> {
    match entry {
        Entry::Scalar(scalar) => Entry::Scalar(scalar.clone()),
        Entry::Block(block) => Entry::Block(clone_block(block)),
        Entry::Assignment(assignment) => Entry::Assignment(clone_assignment(assignment)),
    }
}

fn clone_assignment<'a>(assignment: &Assignment<'a>) -> Assignment<'a> {
    Assignment {
        key: assignment.key.clone(),
        value: match &assignment.value {
            AstValue::Scalar(scalar) => AstValue::Scalar(scalar.clone()),
            AstValue::Block(block) => AstValue::Block(clone_block(block)),
        },
        operator: assignment.operator,
    }
}

/// A deep copy of a block (the reader's types do not derive `Clone`).
pub fn clone_block<'a>(block: &Block<'a>) -> Block<'a> {
    Block {
        entries: block.entries.iter().map(clone_entry).collect(),
        start: block.start,
        start_line: block.start_line,
        end_line: block.end_line,
        end: block.end,
    }
}

/// `conditionBlock`: the modifier block without its value operations.
pub fn condition_block<'a>(block: &Block<'a>) -> Block<'a> {
    const OPERATION_KEYS: [&str; 6] = ["base", "add", "factor", "days", "months", "years"];
    Block {
        entries: block
            .entries
            .iter()
            .filter(|entry| match entry {
                Entry::Assignment(assignment) => !OPERATION_KEYS.contains(&assignment.key.value.as_ref()),
                _ => true,
            })
            .map(clone_entry)
            .collect(),
        start: block.start,
        start_line: block.start_line,
        end_line: block.end_line,
        end: block.end,
    }
}

/// `conditionSignature`: `always` for an empty condition, else the compact JSON of its
/// `[key, operator, value]` triples.
pub fn condition_signature(block: &Block<'_>, text: &str) -> String {
    fn encode(block: &Block<'_>, text: &str) -> Value {
        Value::Array(
            block
                .assignments()
                .map(|assignment| {
                    let operator = text.get(assignment.operator.0 as usize..assignment.operator.1 as usize).unwrap_or("");
                    let value = match &assignment.value {
                        AstValue::Scalar(scalar) => Value::from(scalar.value.as_ref()),
                        AstValue::Block(inner) => encode(inner, text),
                    };
                    Value::Array(vec![Value::from(assignment.key.value.as_ref()), Value::from(operator), value])
                })
                .collect(),
        )
    }
    let encoded = encode(block, text);
    if encoded.as_array().is_some_and(|items| items.is_empty()) { "always".to_string() } else { encoded.to_string() }
}

/// A scenario number as an exact value: a number or the text of one.
pub fn numeric_scenario_value(value: Option<&ScenarioValue>) -> Option<Rational> {
    match value? {
        ScenarioValue::Scalar(ScenarioScalar::Number(number)) => Rational::from_f64(*number),
        ScenarioValue::Scalar(ScenarioScalar::Text(text)) => Rational::parse(text),
        _ => None,
    }
}

/// `scenarioNumber`: the declared value of a numeric expression.
fn scenario_number<'s>(scenario: &'s Scenario, expression: &str) -> Option<&'s ScenarioValue> {
    if let Some(value) = scenario.state.get(expression) {
        return Some(value);
    }
    if let Some(value) = scenario.state.get(&format!("variable.{expression}")) {
        return Some(value);
    }
    if let Some(rest) = expression.strip_prefix("var:")
        && let Some(value) = scenario.state.get(&format!("variable.{rest}"))
    {
        return Some(value);
    }
    scoped_expression_value(scenario, expression)
}

/// `/^(?:[+-]?(?:inf(?:inity)?|nan))$/iu` on the trimmed expression.
fn is_non_finite_literal(expression: &str) -> bool {
    let trimmed = expression.trim_matches(is_js_space);
    let unsigned = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    ["inf", "infinity", "nan"].iter().any(|word| unsigned.eq_ignore_ascii_case(word))
}

fn with_source(mut item: Unresolved, subject: &ValueSubject<'_>) -> Unresolved {
    item.candidate_id = Some(subject.id.to_string());
    item.provenance = subject.source().cloned();
    item
}

/// `expressionValue`: a literal, a `@` or `constant:` definition, an `mtth:` variable or a
/// declared scenario value.
pub fn expression_value(
    expression: &str,
    subject: &ValueSubject<'_>,
    scenario: &Scenario,
    definitions: &Definitions<'_>,
    mtth_stack: &[String],
) -> ValueEvaluation {
    let numeric = Rational::parse(expression);
    if let Some(value) = &numeric
        && value.to_number().is_finite()
    {
        return ValueEvaluation { value: Some(value.clone()), interval: Some(RationalInterval::point(value)), ..ValueEvaluation::default() };
    }
    if numeric.is_some() || is_non_finite_literal(expression) {
        let mut item = with_source(unresolved("VALUE_NON_FINITE", format!("Numeric expression {expression} is outside finite analyzer range")), subject);
        item.path = Some(expression.to_string());
        return ValueEvaluation { unresolved: vec![item], ..ValueEvaluation::default() };
    }
    if expression.starts_with('@') {
        let path = subject.source().map(|source| source.path.as_str()).unwrap_or("");
        if let Some(definition) = definitions.local_constants.get(path).and_then(|locals| locals.get(expression)) {
            let reference = definition_provenance(definition, expression, None);
            return append_reference(expression_value(&definition.value, subject, scenario, definitions, mtth_stack), reference);
        }
        let inline = subject.document.and_then(|document| {
            document
                .document
                .root
                .assignments()
                .find(|assignment| assignment.key.value == expression && matches!(assignment.value, AstValue::Scalar(_)))
                .map(|assignment| (document, assignment))
        });
        if let Some((document, assignment)) = inline
            && let AstValue::Scalar(scalar) = &assignment.value
        {
            let source = subject.source();
            let reference = Provenance {
                path: source.map(|source| source.path.clone()).unwrap_or_else(|| "proposed:inline-probability-source.txt".to_string()),
                root_kind: source.map(|source| source.root_kind.clone()).unwrap_or_else(|| "fixture".to_string()),
                load_order: source.map(|source| source.load_order).unwrap_or(0),
                source_hash: source.map(|source| source.source_hash.clone()).unwrap_or_default(),
                location: Some(document.positions.node_location(document.path, assignment.key.start, assignment.end(), Some(expression))),
                ast_path: ast_path_for(document, assignment.key.start, assignment.end()),
                symbol: Some(expression.to_string()),
                helper_chain: None,
            };
            return append_reference(expression_value(&scalar.value, subject, scenario, definitions, mtth_stack), reference);
        }
    }
    if let Some(id) = expression.strip_prefix("constant:")
        && let Some(definition) = definitions.script_constants.get(id)
    {
        let reference = definition_provenance(definition, id, None);
        return append_reference(expression_value(&definition.value, subject, scenario, definitions, mtth_stack), reference);
    }
    if let Some(id) = expression.strip_prefix("mtth:") {
        let recursive = mtth_stack.iter().any(|entry| entry == id);
        if !recursive && let Some(definition) = definitions.mtth_variables.get(id) {
            let mut helper_chain: Vec<String> = mtth_stack.to_vec();
            helper_chain.push(id.to_string());
            let mut own = definition_provenance(definition, id, None);
            own.helper_chain = Some(helper_chain.clone());
            let mut provenance = vec![own.clone()];
            provenance.extend(subject.provenance.iter().cloned());
            let definition_subject = ValueSubject { id: subject.id, document: Some(definition.document), provenance: &provenance };
            let evaluated = evaluate_value_block(Some(definition.value), &definition_subject, scenario, definitions, &Rational::one(), &helper_chain);
            return append_reference(evaluated, own);
        }
        if recursive {
            let item = with_source(unresolved("MTTH_RECURSION", format!("MTTH variable recursion detected at {id}")), subject);
            return ValueEvaluation { unresolved: vec![item], ..ValueEvaluation::default() };
        }
    }
    if let Some(parsed) = numeric_scenario_value(scenario_number(scenario, expression)) {
        return ValueEvaluation { value: Some(parsed.clone()), interval: Some(RationalInterval::point(&parsed)), ..ValueEvaluation::default() };
    }
    let mut item =
        with_source(unresolved("VALUE_UNRESOLVED", format!("Scenario or source definitions do not resolve numeric expression {expression}")), subject);
    item.path = Some(expression.to_string());
    ValueEvaluation { unresolved: vec![item], ..ValueEvaluation::default() }
}

/// The scenario the modifier conditions see: the scenario without its candidate overrides.
fn modifier_scenario(scenario: &Scenario) -> std::borrow::Cow<'_, Scenario> {
    if scenario.candidate_overrides.is_none() {
        return std::borrow::Cow::Borrowed(scenario);
    }
    let mut copy = scenario.clone();
    copy.candidate_overrides = None;
    std::borrow::Cow::Owned(copy)
}

fn non_finite_chain(subject: &ValueSubject<'_>, assignment: &Assignment<'_>) -> Unresolved {
    let mut item = unresolved("VALUE_NON_FINITE", format!("{} modifier chain exceeds finite analyzer range", subject.id));
    item.candidate_id = Some(subject.id.to_string());
    item.provenance = node_provenance(subject, assignment, assignment.key.value.as_ref());
    item
}

fn is_finite_interval(interval: &RationalInterval) -> bool {
    interval.min.to_number().is_finite() && interval.max.to_number().is_finite()
}

/// The outcome of a condition: the shared [`crate::condition::TriggerEvaluation`] with its trace
/// as value trace steps.
#[derive(Clone, Debug)]
pub struct ConditionOutcome {
    pub state: TriState,
    pub unresolved: Vec<Unresolved>,
    pub helper_provenance: Vec<Provenance>,
    pub trace: Vec<ValueTraceStep>,
}

/// `evaluateTriggerBlock` for a modifier, eligibility or filter condition of this subject. A
/// `scope` of `None` is the scenario root.
pub fn evaluate_condition<'s>(
    block: Option<&Block<'_>>,
    scenario: &'s Scenario,
    subject: &ValueSubject<'_>,
    definitions: &Definitions<'_>,
    scope: Option<&ScopeContext<'s>>,
) -> ConditionOutcome {
    let condition_subject = ConditionSubject::new(subject.id, subject.document, subject.provenance);
    let evaluated = evaluate_trigger_block(block, scenario, &condition_subject, definitions, &[], scope);
    ConditionOutcome {
        state: evaluated.state,
        unresolved: evaluated.unresolved,
        helper_provenance: evaluated.helper_provenance.unwrap_or_default(),
        trace: evaluated
            .trace
            .unwrap_or_default()
            .into_iter()
            .map(|step| ValueTraceStep {
                operation: TraceOperation::Eligibility,
                expression: step.expression,
                applied: step.applied,
                value: None,
                before: None,
                after: None,
                provenance: step.provenance,
                condition_expression: None,
                note: None,
            })
            .collect(),
    }
}

/// `evaluateValueBlock`: applies the operations of `block` in source order to `initial`.
pub fn evaluate_value_block(
    block: Option<&Block<'_>>,
    subject: &ValueSubject<'_>,
    scenario: &Scenario,
    definitions: &Definitions<'_>,
    initial: &Rational,
    mtth_stack: &[String],
) -> ValueEvaluation {
    let mut current = RationalInterval::point(initial);
    let mut trace: Vec<ValueTraceStep> = Vec::new();
    let mut unresolved_items: Vec<Unresolved> = Vec::new();
    let mut referenced: Vec<Provenance> = Vec::new();
    let Some(block) = block else {
        return ValueEvaluation {
            value: Some(initial.clone()),
            interval: Some(current),
            trace,
            unresolved: unresolved_items,
            referenced_provenance: referenced,
        };
    };
    let modifier_scenario = modifier_scenario(scenario);
    for assignment in block.assignments() {
        match &assignment.value {
            AstValue::Scalar(scalar) => {
                let (operation, unit) = match assignment.key.value.as_ref() {
                    "base" => (Operation::Base, 1u32),
                    "add" | "days" => (Operation::Add, 1),
                    "factor" => (Operation::Factor, 1),
                    "months" => (Operation::Add, 30),
                    "years" => (Operation::Add, 365),
                    _ => continue,
                };
                let operand = expression_value(&scalar.value, subject, scenario, definitions, mtth_stack);
                unresolved_items.extend(operand.unresolved);
                referenced.extend(operand.referenced_provenance);
                let Some(operand_interval) = operand.interval else { continue };
                let scaled = multiply_intervals(&operand_interval, &RationalInterval::point(&Rational::from_int(unit)));
                let before = current.clone();
                current = apply_operation(&current, operation, &scaled);
                if !is_finite_interval(&current) {
                    unresolved_items.push(non_finite_chain(subject, assignment));
                    return ValueEvaluation { trace, unresolved: unresolved_items, referenced_provenance: referenced, ..ValueEvaluation::default() };
                }
                trace.push(ValueTraceStep {
                    operation: operation.trace(),
                    expression: scalar.value.to_string(),
                    applied: TriState::True,
                    value: scaled.is_point().then(|| scaled.min.to_json()),
                    before: before.is_point().then(|| before.min.to_json()),
                    after: current.is_point().then(|| current.min.to_json()),
                    provenance: node_provenance(subject, assignment, assignment.key.value.as_ref()),
                    condition_expression: None,
                    note: None,
                });
            }
            AstValue::Block(modifier) => {
                if assignment.key.value != "modifier" {
                    continue;
                }
                let condition_source = condition_block(modifier);
                let condition = evaluate_condition(Some(&condition_source), &modifier_scenario, subject, definitions, None);
                let text = subject.document.map(|document| document.positions.text()).unwrap_or("");
                let condition_expression = condition_signature(&condition_source, text);
                unresolved_items.extend(condition.unresolved.iter().cloned());
                referenced.extend(condition.helper_provenance.iter().cloned());
                for modifier_assignment in modifier.assignments() {
                    let AstValue::Scalar(operand_scalar) = &modifier_assignment.value else { continue };
                    let operation = match modifier_assignment.key.value.as_ref() {
                        "base" => Operation::Base,
                        "add" => Operation::Add,
                        "factor" => Operation::Factor,
                        _ => continue,
                    };
                    let expression: &str = operand_scalar.value.as_ref();
                    let operand = expression_value(expression, subject, scenario, definitions, mtth_stack);
                    unresolved_items.extend(operand.unresolved);
                    referenced.extend(operand.referenced_provenance);
                    let provenance = node_provenance(subject, modifier_assignment, modifier_assignment.key.value.as_ref());
                    let operand_interval = match operand.interval {
                        Some(interval) if condition.state != TriState::False => interval,
                        _ => {
                            trace.push(ValueTraceStep {
                                operation: operation.trace(),
                                expression: expression.to_string(),
                                applied: condition.state,
                                value: None,
                                before: None,
                                after: None,
                                provenance,
                                condition_expression: Some(condition_expression.clone()),
                                note: None,
                            });
                            continue;
                        }
                    };
                    let before = current.clone();
                    let applied = apply_operation(&current, operation, &operand_interval);
                    current = if condition.state == TriState::True {
                        applied
                    } else {
                        RationalInterval { min: current.min.min(&applied.min), max: current.max.max(&applied.max) }
                    };
                    if !is_finite_interval(&current) {
                        unresolved_items.push(non_finite_chain(subject, modifier_assignment));
                        return ValueEvaluation { trace, unresolved: unresolved_items, referenced_provenance: referenced, ..ValueEvaluation::default() };
                    }
                    let note = if condition.helper_provenance.is_empty() {
                        None
                    } else {
                        let symbols: Vec<&str> =
                            condition.helper_provenance.iter().filter_map(|item| item.symbol.as_deref()).filter(|symbol| !symbol.is_empty()).collect();
                        Some(format!("Condition helper chain: {}", symbols.join(" -> ")))
                    };
                    trace.push(ValueTraceStep {
                        operation: operation.trace(),
                        expression: expression.to_string(),
                        applied: condition.state,
                        value: operand_interval.is_point().then(|| operand_interval.min.to_json()),
                        before: before.is_point().then(|| before.min.to_json()),
                        after: current.is_point().then(|| current.min.to_json()),
                        provenance,
                        condition_expression: Some(condition_expression.clone()),
                        note,
                    });
                }
            }
        }
    }
    ValueEvaluation {
        value: current.is_point().then(|| current.min.clone()),
        interval: Some(current),
        trace,
        unresolved: unresolved_items,
        referenced_provenance: referenced,
    }
}

/// `evaluateCandidateValue`: the candidate's start value, then its weight block.
pub fn evaluate_candidate_value(candidate: &WeightedCandidate<'_>, scenario: &Scenario, definitions: &Definitions<'_>) -> ValueEvaluation {
    let subject = ValueSubject::of(candidate);
    let initial_expression = candidate.value_expression.as_deref().unwrap_or(&candidate.default_value);
    let initial = expression_value(initial_expression, &subject, scenario, definitions, &[]);
    let Some(initial_interval) = &initial.interval else {
        return initial;
    };
    let evaluated = evaluate_value_block(candidate.weight_block, &subject, scenario, definitions, &initial_interval.min, &[]);
    let mut trace = initial.trace.clone();
    trace.extend(evaluated.trace);
    let mut unresolved_items = initial.unresolved.clone();
    unresolved_items.extend(evaluated.unresolved);
    let mut referenced = initial.referenced_provenance.clone();
    referenced.extend(evaluated.referenced_provenance);
    ValueEvaluation { value: evaluated.value, interval: evaluated.interval, trace, unresolved: unresolved_items, referenced_provenance: referenced }
}
