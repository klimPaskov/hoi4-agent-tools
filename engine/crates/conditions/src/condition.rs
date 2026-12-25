//! Structured trigger evaluation against a declared scenario.
//!
//! Ported from `src/hoi4_agent_tools/core/condition-evaluator.ts` (`evaluateTriggerBlock`,
//! `TriggerEvaluation`, `resolveConditionNumber` and the private evaluators), the
//! `ConditionSubject`, `ConditionTraceStep` types of `core/condition-model.ts`, and the `astPathFor`
//! and `nodeLocation` helpers of `core/source/ast-path.ts` and `core/source/parser.ts`, commit
//! `a21e67d8`.
//!
//! Public API, which keeps the shape of the TypeScript calls:
//! - [`evaluate_trigger_block`]`(block, scenario, subject, definitions, helper_stack, scope_context)`
//!   is `evaluateTriggerBlock(block, scenario, candidate, definitions, helperStack, scopeContext)`.
//!   `block` of `None` is an absent block (true), `helper_stack` is the chain of scripted triggers being
//!   expanded (empty at the top) and `scope_context` of `None` is the scenario root. The result is a
//!   [`TriggerEvaluation`]: the tri-state, the unresolved findings, the scripted triggers it read
//!   (`helper_provenance`) and one `eligibility` trace step per assignment evaluated.
//! - [`evaluate_trigger_block_detached`] is the same for a block that is not part of the subject's
//!   document tree (see below).
//! - [`resolve_condition_number`] is `resolveConditionNumber`.
//! - [`ConditionSubject`] is `ConditionSubject`: the id, the document the block was parsed from and the
//!   provenance of the candidate. Its document supplies the text of operators such as `>` and the
//!   locations of trace steps; without a document every operator reads as `=` and a trace step carries
//!   the candidate's own provenance.
//! - [`node_location`] and [`ast_path_for`] are the provenance helpers other analyzers share.
//!
//! Differences from the TypeScript, none of which changes an answer:
//! - The Rust syntax tree has no node identity, so `astPathFor` finds a node by its byte range
//!   (the assignment's key start to its value end, a key, a value or a bare entry). The TypeScript
//!   returned no path for the copy of a scripted trigger body that `$ARGUMENT$` substitution makes; the
//!   walk keeps that by marking such a copy as detached, and a caller whose block is a copy of its own
//!   uses [`evaluate_trigger_block_detached`].
//! - A JavaScript `Map`/`Set` lookup becomes an `IndexMap`/`HashSet` one; `Number(text)` is
//!   [`js_to_number`].
//! - The `candidateOverrides` check of the TypeScript runs in every nested `evaluateTriggerBlock`
//!   call; it can only fire at the top, because a nested call has the same candidate id and the top
//!   call would already have returned.
//! - The trace step has its own type, [`ConditionTraceStep`], because the shared value trace belongs to
//!   the probability analyzer.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use hoi4_engine::symbol_index::reader::{Assignment, Block, Entry, Scalar, Value as Node, is_js_space};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::definitions::{Definition, Definitions};
use crate::model::{Map, Provenance, Scenario, ScenarioScalar, ScenarioValue, SourceDocument, TriState, Unresolved};
use crate::scenario_state::{
    ScopeContext, is_positive_integer_text, resolve_scope_context, root_scope_context, root_state_value, scope_identity, scope_state_value,
};

/// `ConditionTraceStep.operation`: the only operation a condition trace records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionOperation {
    Eligibility,
}

/// `ConditionTraceStep`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionTraceStep {
    pub operation: ConditionOperation,
    pub expression: String,
    pub applied: TriState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
}

/// `TriggerEvaluation`.
#[derive(Clone, Debug, PartialEq)]
pub struct TriggerEvaluation {
    pub state: TriState,
    pub unresolved: Vec<Unresolved>,
    pub helper_provenance: Option<Vec<Provenance>>,
    pub trace: Option<Vec<ConditionTraceStep>>,
}

impl TriggerEvaluation {
    fn plain(state: TriState) -> Self {
        TriggerEvaluation { state, unresolved: Vec::new(), helper_provenance: None, trace: None }
    }

    fn of(value: bool) -> Self {
        Self::plain(if value { TriState::True } else { TriState::False })
    }
}

/// `ConditionSubject`: what is being evaluated, for provenance and candidate overrides.
#[derive(Clone)]
pub struct ConditionSubject<'a> {
    pub id: &'a str,
    pub document: Option<&'a SourceDocument<'a>>,
    pub provenance: Cow<'a, [Provenance]>,
}

impl<'a> ConditionSubject<'a> {
    pub fn new(id: &'a str, document: Option<&'a SourceDocument<'a>>, provenance: &'a [Provenance]) -> Self {
        ConditionSubject { id, document, provenance: Cow::Borrowed(provenance) }
    }

    pub fn owned(id: &'a str, document: Option<&'a SourceDocument<'a>>, provenance: Vec<Provenance>) -> Self {
        ConditionSubject { id, document, provenance: Cow::Owned(provenance) }
    }
}

// ---------------------------------------------------------------------------------------------
// Provenance helpers
// ---------------------------------------------------------------------------------------------

/// `nodeLocation`: the source location of a byte range of a document, with an optional symbol.
pub fn node_location(doc: &SourceDocument<'_>, start: u32, end: u32, symbol: Option<&str>) -> Value {
    doc.positions.node_location(doc.path, start, end, symbol)
}

/// The paths of every node of a document, keyed by byte span, built once per document. The path
/// of a node is the chain of its ancestors' segments; a span maps to the first node in depth-first
/// order that has it, which is the node the TypeScript search found first.
#[derive(Default)]
pub struct AstPathIndex {
    segments: Vec<(u32, String)>,
    spans: HashMap<(u32, u32), (u32, bool)>,
}

const NO_PARENT: u32 = u32::MAX;

impl AstPathIndex {
    fn build(root: &Block<'_>) -> AstPathIndex {
        let mut index = AstPathIndex::default();
        index.walk(root, NO_PARENT);
        index
    }

    fn node(&mut self, parent: u32, segment: String) -> u32 {
        self.segments.push((parent, segment));
        (self.segments.len() - 1) as u32
    }

    fn mark(&mut self, span: (u32, u32), node: u32, key: bool) {
        self.spans.entry(span).or_insert((node, key));
    }

    fn walk(&mut self, block: &Block<'_>, parent: u32) {
        let mut occurrences: HashMap<&str, usize> = HashMap::new();
        for (index, entry) in block.entries.iter().enumerate() {
            match entry {
                Entry::Assignment(assignment) => {
                    let key = assignment.key.value.as_ref();
                    let occurrence = occurrences.entry(key).or_insert(0);
                    let current = *occurrence;
                    *occurrence += 1;
                    let node = self.node(parent, format!("{key}[{current}]"));
                    self.mark((assignment.key.start, assignment.end()), node, false);
                    self.mark((assignment.key.start, assignment.key.end), node, true);
                    match &assignment.value {
                        Node::Scalar(scalar) => self.mark((scalar.start, scalar.end), node, false),
                        Node::Block(child) => {
                            self.mark((child.start, child.end), node, false);
                            self.walk(child, node);
                        }
                    }
                }
                Entry::Scalar(scalar) => {
                    let node = self.node(parent, format!("#scalar[{index}]"));
                    self.mark((scalar.start, scalar.end), node, false);
                }
                Entry::Block(child) => {
                    let node = self.node(parent, format!("#block[{index}]"));
                    self.mark((child.start, child.end), node, false);
                    self.walk(child, node);
                }
            }
        }
    }

    fn path(&self, start: u32, end: u32) -> Option<Vec<String>> {
        let &(mut node, key) = self.spans.get(&(start, end))?;
        let mut path = Vec::new();
        if key {
            path.push("$key".to_string());
        }
        while node != NO_PARENT {
            let (parent, segment) = &self.segments[node as usize];
            path.push(segment.clone());
            node = *parent;
        }
        path.reverse();
        Some(path)
    }
}

/// `astPathFor`: the stable key-and-occurrence path (`focus[1]`, `ai_will_do[0]`, `$key`, `#scalar[3]`)
/// of the node of `doc` that spans the byte range `node_start..node_end`. An assignment spans from
/// its key to the end of its value, and its key and its value share its path (the key with a
/// trailing `$key`). The root block is `[]`. `None` when no node has that range.
pub fn ast_path_for(doc: &SourceDocument<'_>, node_start: u32, node_end: u32) -> Option<Vec<String>> {
    let root = &doc.document.root;
    let index = doc.ast_index.get_or_init(|| AstPathIndex::build(root));
    if let Some(path) = index.path(node_start, node_end) {
        return Some(path);
    }
    ((node_start, node_end) == (root.start, root.end)).then(Vec::new)
}

fn helper_provenance(helper: &Definition<'_, &Block<'_>>, key: &str, stack: &[String]) -> Provenance {
    let document = helper.document;
    let (start, end) = (helper.node.key.start, helper.node.end());
    Provenance {
        path: document.path.to_string(),
        root_kind: document.root_kind.clone(),
        load_order: document.load_order,
        source_hash: document.sha256.to_string(),
        location: Some(node_location(document, start, end, Some(key))),
        ast_path: ast_path_for(document, start, end),
        symbol: Some(key.to_string()),
        helper_chain: Some(stack.iter().cloned().chain(std::iter::once(key.to_string())).collect()),
    }
}

// ---------------------------------------------------------------------------------------------
// JavaScript value rules
// ---------------------------------------------------------------------------------------------

/// `Number(text)`: the whole string as a JavaScript number (`NaN` when it is none).
pub fn js_to_number(text: &str) -> f64 {
    let trimmed = text.trim_matches(is_js_space);
    if trimmed.is_empty() {
        return 0.0;
    }
    for (prefixes, radix) in [(["0x", "0X"], 16u32), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(digits) = prefixes.iter().find_map(|prefix| trimmed.strip_prefix(prefix)) {
            if digits.is_empty() {
                return f64::NAN;
            }
            let mut value = 0.0_f64;
            for c in digits.chars() {
                match c.to_digit(radix) {
                    Some(digit) => value = value * f64::from(radix) + f64::from(digit),
                    None => return f64::NAN,
                }
            }
            return value;
        }
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-')) {
        return f64::NAN;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

/// `numeric(value)` of a string: a non-blank string that is a finite number.
fn numeric_text(text: &str) -> Option<f64> {
    if text.trim_matches(is_js_space).is_empty() {
        return None;
    }
    let number = js_to_number(text);
    number.is_finite().then_some(number)
}

fn numeric_value(value: &ScenarioValue) -> Option<f64> {
    match value {
        ScenarioValue::Scalar(ScenarioScalar::Number(n)) => n.is_finite().then_some(*n),
        ScenarioValue::Scalar(ScenarioScalar::Text(text)) => numeric_text(text),
        _ => None,
    }
}

fn bool_text(text: &str) -> Option<bool> {
    match text {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

fn bool_value(value: &ScenarioValue) -> Option<bool> {
    match value {
        ScenarioValue::Scalar(ScenarioScalar::Bool(b)) => Some(*b),
        ScenarioValue::Scalar(ScenarioScalar::Text(text)) => bool_text(text),
        _ => None,
    }
}

/// `value ?? fallback` of two state lookups: a `null` value reads as absent.
fn coalesce<'x>(first: Option<&'x ScenarioValue>, second: impl FnOnce() -> Option<&'x ScenarioValue>) -> Option<&'x ScenarioValue> {
    match first {
        Some(ScenarioValue::Scalar(ScenarioScalar::Null)) | None => second(),
        found => found,
    }
}

fn compare_numbers(left: f64, right: f64, operator: &str) -> bool {
    match operator {
        ">" => left > right,
        "<" => left < right,
        "!=" => left != right,
        _ => left == right,
    }
}

fn compare_text(left: &str, right: &str, operator: &str) -> bool {
    if operator == "!=" { left != right } else { left == right }
}

/// A declared value or a number resolved from constants and scopes (`declared` of the TypeScript).
enum Declared<'x> {
    Value(&'x ScenarioValue),
    Number(f64),
}

/// SameValueZero of an array member and a compared value.
fn same_value_zero(member: &ScenarioScalar, compared: &Compared<'_>) -> bool {
    match compared {
        Compared::Text(text) => matches!(member, ScenarioScalar::Text(t) if t == text),
        Compared::Value(ScenarioValue::Scalar(scalar)) => match (member, scalar) {
            (ScenarioScalar::Null, ScenarioScalar::Null) => true,
            (ScenarioScalar::Bool(a), ScenarioScalar::Bool(b)) => a == b,
            (ScenarioScalar::Number(a), ScenarioScalar::Number(b)) => a == b || (a.is_nan() && b.is_nan()),
            (ScenarioScalar::Text(a), ScenarioScalar::Text(b)) => a == b,
            _ => false,
        },
        Compared::Value(ScenarioValue::List(_)) => false,
    }
}

enum Compared<'x> {
    Text(&'x str),
    Value(&'x ScenarioValue),
}

// ---------------------------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------------------------

fn number_value<'s>(
    expression: &str,
    scenario: &'s Scenario,
    context: &ScopeContext<'s>,
    definitions: &Definitions<'_>,
    path: Option<&str>,
    seen: &mut HashSet<String>,
) -> Option<f64> {
    if let Some(literal) = numeric_text(expression) {
        return Some(literal);
    }
    let identity = format!("{}:{expression}", path.unwrap_or(""));
    if !seen.insert(identity) {
        return None;
    }
    let constant = if let Some(name) = expression.strip_prefix("constant:") {
        definitions.script_constants.get(name)
    } else if expression.starts_with('@') {
        path.and_then(|path| definitions.local_constants.get(path)).and_then(|locals| locals.get(expression))
    } else {
        None
    };
    if let Some(constant) = constant {
        return number_value(&constant.value, scenario, context, definitions, Some(&constant.file.display_path), seen);
    }
    let direct = coalesce(scope_state_value(scenario, expression, context), || scope_state_value(scenario, &format!("variable.{expression}"), context));
    if let Some(direct) = direct {
        return numeric_value(direct);
    }
    let mut split = expression.rfind('.');
    while let Some(at) = split {
        if at == 0 {
            break;
        }
        if let Some(scope) = resolve_scope_context(scenario, &expression[..at], context) {
            return number_value(&expression[at + 1..], scenario, &scope, definitions, path, seen);
        }
        split = expression[..at].rfind('.');
    }
    None
}

/// `resolveConditionNumber`: a declared numeric expression with the constants and scope rules the
/// triggers use. `path` is the display path whose `@` constants are visible.
pub fn resolve_condition_number<'s>(
    expression: &str,
    scenario: &'s Scenario,
    context: &ScopeContext<'s>,
    definitions: &Definitions<'_>,
    path: Option<&str>,
) -> Option<f64> {
    number_value(expression, scenario, context, definitions, path, &mut HashSet::new())
}

// ---------------------------------------------------------------------------------------------
// Scripted trigger arguments
// ---------------------------------------------------------------------------------------------

/// Replaces each `$name$` (`name` of `[A-Za-z0-9_]+`) the invocation declares. A name it does not
/// declare is left as written and recorded in `missing`.
fn substitute(value: &str, parameters: &HashMap<&str, &str>, missing: &mut bool) -> String {
    let bytes = value.as_bytes();
    let mut output = String::with_capacity(value.len());
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' {
            let mut end = index + 1;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end > index + 1 && bytes.get(end) == Some(&b'$') {
                output.push_str(&value[copied..index]);
                match parameters.get(&value[index + 1..end]) {
                    Some(replacement) => output.push_str(replacement),
                    None => {
                        *missing = true;
                        output.push_str(&value[index..=end]);
                    }
                }
                index = end + 1;
                copied = index;
                continue;
            }
        }
        index += 1;
    }
    output.push_str(&value[copied..]);
    output
}

fn copy_scalar(scalar: &Scalar<'_>, parameters: &HashMap<&str, &str>, missing: &mut bool) -> Scalar<'static> {
    Scalar { value: Cow::Owned(substitute(&scalar.value, parameters, missing)), line: scalar.line, start: scalar.start, end: scalar.end, quoted: scalar.quoted }
}

fn copy_block(block: &Block<'_>, parameters: &HashMap<&str, &str>, missing: &mut bool) -> Block<'static> {
    Block {
        entries: block.entries.iter().map(|entry| copy_entry(entry, parameters, missing)).collect(),
        start: block.start,
        start_line: block.start_line,
        end_line: block.end_line,
        end: block.end,
    }
}

fn copy_entry(entry: &Entry<'_>, parameters: &HashMap<&str, &str>, missing: &mut bool) -> Entry<'static> {
    match entry {
        Entry::Scalar(scalar) => Entry::Scalar(copy_scalar(scalar, parameters, missing)),
        Entry::Block(block) => Entry::Block(copy_block(block, parameters, missing)),
        Entry::Assignment(assignment) => Entry::Assignment(Assignment {
            key: copy_scalar(&assignment.key, parameters, missing),
            value: match &assignment.value {
                Node::Scalar(scalar) => Node::Scalar(copy_scalar(scalar, parameters, missing)),
                Node::Block(block) => Node::Block(copy_block(block, parameters, missing)),
            },
            operator: assignment.operator,
        }),
    }
}

/// `helperWithArguments`: the scripted trigger body with every `$name$` replaced by the scalar
/// argument of the invocation. `None` when an argument is not a scalar assignment or a parameter has
/// no argument.
fn helper_with_arguments(block: &Block<'_>, invocation: &Block<'_>) -> Option<Block<'static>> {
    let mut parameters: HashMap<&str, &str> = HashMap::new();
    for entry in &invocation.entries {
        let Entry::Assignment(assignment) = entry else { return None };
        let Node::Scalar(value) = &assignment.value else { return None };
        parameters.insert(assignment.key.value.as_ref(), value.value.as_ref());
    }
    let mut missing = false;
    let expanded = copy_block(block, &parameters, &mut missing);
    (!missing).then_some(expanded)
}

// ---------------------------------------------------------------------------------------------
// Tri-state logic
// ---------------------------------------------------------------------------------------------

fn combine_and(values: impl IntoIterator<Item = TriState>) -> TriState {
    let mut result = TriState::True;
    for value in values {
        match value {
            TriState::False => return TriState::False,
            TriState::Unresolved => result = TriState::Unresolved,
            TriState::True => {}
        }
    }
    result
}

fn combine_or(values: impl IntoIterator<Item = TriState>) -> TriState {
    let mut result = TriState::False;
    for value in values {
        match value {
            TriState::True => return TriState::True,
            TriState::Unresolved => result = TriState::Unresolved,
            TriState::False => {}
        }
    }
    result
}

fn invert(value: TriState) -> TriState {
    match value {
        TriState::True => TriState::False,
        TriState::False => TriState::True,
        TriState::Unresolved => TriState::Unresolved,
    }
}

// ---------------------------------------------------------------------------------------------
// The evaluator
// ---------------------------------------------------------------------------------------------

/// The temporary variables one evaluation has set, in every scope it visited. `None` is a variable
/// assigned from something the scenario does not give.
type Temporaries = HashMap<String, Option<f64>>;

struct Env<'e, 's, 'd> {
    scenario: &'s Scenario,
    subject: &'e ConditionSubject<'d>,
    definitions: &'e Definitions<'d>,
    stack: &'e [String],
    /// The syntax tree being walked is a copy that has no path in the subject's document.
    detached: bool,
    temporaries: &'e RefCell<Temporaries>,
}

impl<'s> Env<'_, 's, '_> {
    fn path(&self) -> Option<&str> {
        self.subject.provenance.first().map(|provenance| provenance.path.as_str())
    }

    fn first_provenance(&self) -> Option<Provenance> {
        self.subject.provenance.first().cloned()
    }

    fn unresolved(&self, assignment: &Assignment<'_>, reason: &str, scenario_input: Option<&str>) -> TriggerEvaluation {
        TriggerEvaluation {
            state: TriState::Unresolved,
            unresolved: vec![Unresolved {
                code: "TRIGGER_UNRESOLVED".to_string(),
                message: reason.to_string(),
                path: Some(assignment.key.value.to_string()),
                candidate_id: Some(self.subject.id.to_string()),
                provenance: self.first_provenance(),
                details: scenario_input.map(|input| {
                    let mut details: Map<Value> = Map::new();
                    details.insert("scenarioInput".to_string(), Value::from(input));
                    details
                }),
            }],
            helper_provenance: None,
            trace: None,
        }
    }

    fn malformed(&self, entries: &[Entry<'_>]) -> Option<TriggerEvaluation> {
        if entries.iter().all(|entry| matches!(entry, Entry::Assignment(_))) {
            return None;
        }
        Some(TriggerEvaluation {
            state: TriState::Unresolved,
            unresolved: vec![Unresolved {
                code: "TRIGGER_UNRESOLVED".to_string(),
                message: "Condition contains a bare value or block instead of a trigger assignment".to_string(),
                path: None,
                candidate_id: Some(self.subject.id.to_string()),
                provenance: self.first_provenance(),
                details: None,
            }],
            helper_provenance: None,
            trace: None,
        })
    }

    /// The text of the assignment's operator, read from the subject's document (`=` without one).
    fn operator<'a>(&'a self, assignment: &Assignment<'_>) -> &'a str {
        self.subject.document.and_then(|document| document.positions.text().get(assignment.operator.0 as usize..assignment.operator.1 as usize)).unwrap_or("=")
    }

    fn number(&self, expression: &str, context: &ScopeContext<'s>) -> Option<f64> {
        if let Some(value) = self.temporaries.borrow().get(expression) {
            return *value;
        }
        number_value(expression, self.scenario, context, self.definitions, self.path(), &mut HashSet::new())
    }

    /// `collection_size = { input = collection:<name> value > n }`: the size is the scenario fact
    /// `collection_size.<name>`, or the length of the declared members `collection.<name>`.
    fn evaluate_collection_size(&self, block: &Block<'_>, assignment: &Assignment<'_>, context: &ScopeContext<'s>) -> TriggerEvaluation {
        let input = block.first_scalar("input").map(|s| s.value.strip_prefix("collection:").unwrap_or(&s.value).to_string());
        let compared = block.assignments().find_map(|a| match &a.value {
            Node::Scalar(scalar) if a.key.value.as_ref() == "value" => Some((self.operator(a), scalar.value.to_string())),
            _ => None,
        });
        let (Some(name), Some((operator, expected))) = (input, compared) else {
            if let Some(declared) = root_state_value(self.scenario, "scope.collection_size").and_then(bool_value) {
                return TriggerEvaluation::of(declared);
            }
            return self.unresolved(assignment, "collection_size requires a named input collection and a value", Some("scope.collection_size"));
        };
        let size_key = format!("collection_size.{name}");
        let members_key = format!("collection.{name}");
        let size = match coalesce(self.state_value(&size_key, context), || root_state_value(self.scenario, &size_key)) {
            Some(value) => numeric_value(value),
            None => match coalesce(self.state_value(&members_key, context), || root_state_value(self.scenario, &members_key)) {
                Some(ScenarioValue::List(members)) => Some(members.len() as f64),
                _ => None,
            },
        };
        let Some(size) = size else {
            if let Some(declared) = root_state_value(self.scenario, "scope.collection_size").and_then(bool_value) {
                return TriggerEvaluation::of(declared);
            }
            return self.unresolved(assignment, &format!("Scenario does not declare the size of collection {name}"), Some(&size_key));
        };
        let Some(expected) = self.number(&expected, context) else {
            return self.unresolved(assignment, &format!("Scenario does not resolve the size {expected} of collection {name}"), None);
        };
        TriggerEvaluation::of(compare_numbers(size, expected, operator))
    }

    /// `any_<things> = { count > n ... }`: the scenario names the members in the list
    /// `collection.<things>`, each a bound scope, and the other triggers are evaluated in each.
    fn evaluate_counted(&self, block: &Block<'_>, assignment: &Assignment<'_>, count: &Assignment<'_>, context: &ScopeContext<'s>) -> TriggerEvaluation {
        let key = assignment.key.value.as_ref();
        let name = key.strip_prefix("any_").unwrap_or(key);
        let members_key = format!("collection.{name}");
        let declared = coalesce(self.state_value(&members_key, context), || root_state_value(self.scenario, &members_key));
        let Some(ScenarioValue::List(members)) = declared else {
            if let Some(declared) = root_state_value(self.scenario, &format!("scope.{key}")).and_then(bool_value) {
                return TriggerEvaluation::of(declared);
            }
            return self.unresolved(assignment, &format!("Scenario does not declare the members of collection {name}"), Some(&members_key));
        };
        let expected = match &count.value {
            Node::Scalar(scalar) => self.number(&scalar.value, context),
            Node::Block(_) => None,
        };
        let Some(expected) = expected else {
            return self.unresolved(assignment, &format!("{key} requires a numeric count"), None);
        };
        let mut matching = 0_u32;
        let mut unknown = 0_u32;
        let mut unresolved = Vec::new();
        let mut helpers = Vec::new();
        for member in members {
            let scope = match member {
                ScenarioScalar::Text(member) => resolve_scope_context(self.scenario, member, context),
                _ => None,
            };
            let Some(scope) = scope else {
                unknown += 1;
                unresolved
                    .extend(self.unresolved(assignment, &format!("Scenario does not bind every member of collection {name}"), Some(&members_key)).unresolved);
                continue;
            };
            let children: Vec<TriggerEvaluation> = block
                .assignments()
                .filter(|child| !matches!(child.key.value.as_ref(), "count" | "tooltip"))
                .map(|child| eval_assignment(self, child, &scope))
                .collect();
            match combine_and(children.iter().map(|child| child.state)) {
                TriState::True => matching += 1,
                TriState::False => {}
                TriState::Unresolved => unknown += 1,
            }
            for child in children {
                unresolved.extend(child.unresolved);
                helpers.extend(child.helper_provenance.unwrap_or_default());
            }
        }
        // The count lies between the members that match and those plus the unknown ones. The
        // answer is known when every number in that range compares the same.
        let operator = self.operator(count);
        let first = compare_numbers(f64::from(matching), expected, operator);
        let settled = (1..=unknown).all(|extra| compare_numbers(f64::from(matching + extra), expected, operator) == first);
        let mut evaluated =
            if settled { TriggerEvaluation::of(first) } else { TriggerEvaluation { unresolved, ..TriggerEvaluation::plain(TriState::Unresolved) } };
        evaluated.helper_provenance = Some(helpers);
        evaluated
    }

    /// Runs a temporary-variable effect written inside a trigger block: `{ name = value }` or
    /// `{ var = name value = value }`. An operation that is not modelled, or an operand that is not
    /// known, leaves the variable unknown, so a later read reports it instead of using a stale value.
    fn assign_temporary(&self, key: &str, block: &Block<'_>, context: &ScopeContext<'s>) -> TriggerEvaluation {
        let short = block.assignments().find(|a| !["var", "value", "tooltip"].contains(&a.key.value.as_ref()));
        let name = block.first_scalar("var").map(|s| s.value.to_string()).or_else(|| short.map(|a| a.key.value.to_string()));
        let Some(name) = name else {
            return TriggerEvaluation::of(true);
        };
        let operand = block.first_scalar("value").map(|s| s.value.to_string()).or_else(|| match short.map(|a| &a.value) {
            Some(Node::Scalar(scalar)) => Some(scalar.value.to_string()),
            _ => None,
        });
        let operand = operand.and_then(|text| self.number(&text, context));
        let current = self.temporaries.borrow().get(&name).copied().flatten();
        let value = match key {
            "set_temp_variable" => operand,
            "add_to_temp_variable" => current.zip(operand).map(|(left, right)| left + right),
            "subtract_from_temp_variable" => current.zip(operand).map(|(left, right)| left - right),
            "multiply_temp_variable" => current.zip(operand).map(|(left, right)| left * right),
            "divide_temp_variable" => current.zip(operand).filter(|(_, right)| *right != 0.0).map(|(left, right)| left / right),
            _ => None,
        };
        self.temporaries.borrow_mut().insert(name, value);
        TriggerEvaluation::of(true)
    }

    fn state_value(&self, key: &str, context: &ScopeContext<'s>) -> Option<&'s ScenarioValue> {
        scope_state_value(self.scenario, key, context)
    }

    fn evaluate_check_variable(&self, block: &Block<'_>, assignment: &Assignment<'_>, context: &ScopeContext<'s>) -> TriggerEvaluation {
        let short = block.assignments().find(|a| !["var", "value", "compare", "tooltip"].contains(&a.key.value.as_ref()));
        let variable = block.first_scalar("var").map(|s| s.value.to_string()).or_else(|| short.map(|a| a.key.value.to_string()));
        let target = block.first_scalar("value").map(|s| s.value.to_string()).or_else(|| match short.map(|a| &a.value) {
            Some(Node::Scalar(scalar)) => Some(scalar.value.to_string()),
            _ => None,
        });
        let (Some(variable), Some(target)) = (variable, target) else {
            return self.unresolved(assignment, "check_variable requires declared var and value", None);
        };
        let left = self.number(&variable, context);
        let right = self.number(&target, context);
        let (Some(left), Some(right)) = (left, right) else {
            let unknown = {
                let temporaries = self.temporaries.borrow();
                [&variable, &target].into_iter().find(|name| temporaries.get(name.as_str()) == Some(&None)).cloned()
            };
            if let Some(name) = unknown {
                return self.unresolved(assignment, &format!("Temporary variable {name} was assigned from a value the scenario does not give"), None);
            }
            let declared_constant = |text: &str| text.starts_with('@') || text.starts_with("constant:");
            let input = if left.is_none() && !declared_constant(&variable) {
                Some(format!("variable.{variable}"))
            } else if right.is_none() && !declared_constant(&target) {
                Some(format!("variable.{target}"))
            } else {
                None
            };
            return self.unresolved(assignment, &format!("Scenario does not resolve numeric operands {variable} and {target}"), input.as_deref());
        };
        let compare_name = match block.first_scalar("compare") {
            Some(name) => name.value.to_string(),
            None => match short.map(|a| self.operator(a)) {
                Some(">") => "greater_than".to_string(),
                Some("<") => "less_than".to_string(),
                _ => "equals".to_string(),
            },
        };
        let result = match compare_name.as_str() {
            "greater_than" => left > right,
            "greater_than_or_equals" => left >= right,
            "less_than" => left < right,
            "less_than_or_equals" => left <= right,
            "not_equals" => left != right,
            "equals" => left == right,
            _ => return self.unresolved(assignment, &format!("Unsupported check_variable comparison {compare_name}"), None),
        };
        TriggerEvaluation::of(result)
    }
}

fn is_flag_key(key: &str) -> bool {
    matches!(key, "has_country_flag" | "has_global_flag" | "has_state_flag")
}

/// `/^\d+\.\d{1,2}\.\d{1,2}$/` dates as `year * 10000 + month * 100 + day`.
fn date_number(value: &str) -> Option<f64> {
    let mut parts = value.split('.');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let digits = |text: &str, max: usize| !text.is_empty() && text.len() <= max && text.bytes().all(|b| b.is_ascii_digit());
    if !digits(year, usize::MAX) || !digits(month, 2) || !digits(day, 2) {
        return None;
    }
    let (month, day): (f64, f64) = (month.parse().ok()?, day.parse().ok()?);
    if !(1.0..=12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return None;
    }
    Some(year.parse::<f64>().ok()? * 10_000.0 + month * 100.0 + day)
}

/// `/^[A-Z0-9]{3}$/u`.
fn is_country_tag(text: &str) -> bool {
    text.len() == 3 && text.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// `/^(?:ROOT|THIS|PREV|FROM)$/iu`.
fn is_scope_keyword(text: &str) -> bool {
    ["ROOT", "THIS", "PREV", "FROM"].iter().any(|keyword| text.eq_ignore_ascii_case(keyword))
}

fn evaluate_helper<'s, 'd>(
    env: &Env<'_, 's, 'd>,
    helper: &Definition<'d, &'d Block<'d>>,
    key: &str,
    entries: &[Entry<'_>],
    detached: bool,
    context: &ScopeContext<'s>,
) -> TriggerEvaluation {
    let provenance = helper_provenance(helper, key, env.stack);
    let mut chain = vec![provenance.clone()];
    chain.extend(env.subject.provenance.iter().cloned());
    let subject = ConditionSubject::owned(env.subject.id, Some(helper.document), chain);
    let mut stack = env.stack.to_vec();
    stack.push(key.to_string());
    let inner = Env { scenario: env.scenario, subject: &subject, definitions: env.definitions, stack: &stack, detached, temporaries: env.temporaries };
    let mut evaluated = eval_entries(&inner, entries, false, context);
    let mut helpers = vec![provenance];
    helpers.extend(evaluated.helper_provenance.take().unwrap_or_default());
    evaluated.helper_provenance = Some(helpers);
    evaluated
}

fn eval_entries<'s>(env: &Env<'_, 's, '_>, entries: &[Entry<'_>], skip_tooltips: bool, context: &ScopeContext<'s>) -> TriggerEvaluation {
    if let Some(malformed) = env.malformed(entries) {
        return malformed;
    }
    let children: Vec<TriggerEvaluation> = entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Assignment(assignment) => Some(assignment),
            _ => None,
        })
        .filter(|assignment| !(skip_tooltips && matches!(assignment.key.value.as_ref(), "tooltip" | "not_tooltip")))
        .map(|assignment| eval_assignment(env, assignment, context))
        .collect();
    let state = combine_and(children.iter().map(|child| child.state));
    let mut unresolved = Vec::new();
    let mut helpers = Vec::new();
    let mut trace = Vec::new();
    for child in children {
        unresolved.extend(child.unresolved);
        helpers.extend(child.helper_provenance.unwrap_or_default());
        trace.extend(child.trace.unwrap_or_default());
    }
    TriggerEvaluation { state, unresolved, helper_provenance: Some(helpers), trace: Some(trace) }
}

fn eval_children<'s>(env: &Env<'_, 's, '_>, block: &Block<'_>, context: &ScopeContext<'s>) -> Vec<TriggerEvaluation> {
    block.assignments().map(|child| eval_assignment(env, child, context)).collect()
}

fn merge_children(state: TriState, children: Vec<TriggerEvaluation>) -> TriggerEvaluation {
    let mut unresolved = Vec::new();
    let mut helpers = Vec::new();
    for child in children {
        unresolved.extend(child.unresolved);
        helpers.extend(child.helper_provenance.unwrap_or_default());
    }
    TriggerEvaluation { state, unresolved, helper_provenance: Some(helpers), trace: None }
}

fn eval_block_assignment<'s>(env: &Env<'_, 's, '_>, assignment: &Assignment<'_>, block: &Block<'_>, context: &ScopeContext<'s>) -> TriggerEvaluation {
    let scenario = env.scenario;
    let key = assignment.key.value.as_ref();
    if let Some(malformed) = env.malformed(&block.entries) {
        return malformed;
    }
    if is_flag_key(key) {
        // The block form tests a flag's stored value. A scenario declares that value as a number
        // under `flag.<name>` (or `global_flag.<name>` for global flags).
        let flag = block.first_scalar("flag").map(|s| s.value.as_ref());
        let expected = block.first_scalar("value").map(|s| s.value.as_ref());
        if let Some(flag) = flag {
            let names = if key == "has_global_flag" { vec![format!("global_flag.{flag}"), format!("flag.{flag}")] } else { vec![format!("flag.{flag}")] };
            for name in &names {
                match (env.state_value(name, context), expected) {
                    (Some(ScenarioValue::Scalar(ScenarioScalar::Number(declared))), Some(expected)) => {
                        return TriggerEvaluation::of(*declared == js_to_number(expected));
                    }
                    (Some(ScenarioValue::Scalar(ScenarioScalar::Bool(declared))), None) => return TriggerEvaluation::of(*declared),
                    _ => {}
                }
            }
            if expected.is_some() {
                return env.unresolved(assignment, &format!("Scenario does not declare the value of flag {flag}"), Some(&format!("flag.{flag}")));
            }
        }
    }
    if matches!(key, "AND" | "hidden_trigger" | "custom_trigger_tooltip" | "custom_override_tooltip") {
        return eval_entries(env, &block.entries, matches!(key, "custom_trigger_tooltip" | "custom_override_tooltip"), context);
    }
    if key == "OR" {
        let children = eval_children(env, block, context);
        return merge_children(combine_or(children.iter().map(|c| c.state)), children);
    }
    if matches!(key, "NOT" | "NOR" | "NAND") {
        let children = eval_children(env, block, context);
        let base = if key == "NAND" { combine_and(children.iter().map(|c| c.state)) } else { combine_or(children.iter().map(|c| c.state)) };
        return merge_children(invert(base), children);
    }
    if key == "check_variable" {
        return env.evaluate_check_variable(block, assignment, context);
    }
    if matches!(
        key,
        "set_temp_variable"
            | "add_to_temp_variable"
            | "subtract_from_temp_variable"
            | "multiply_temp_variable"
            | "divide_temp_variable"
            | "modulo_temp_variable"
            | "clamp_temp_variable"
            | "round_temp_variable"
    ) {
        return env.assign_temporary(key, block, context);
    }
    if key == "is_in_array" || key == "is_variable_in_array" {
        let (Some(array_id), Some(declared_value)) = (block.first_scalar("array"), block.first_scalar("value")) else {
            return env.unresolved(assignment, &format!("{key} requires array and value"), None);
        };
        let array_key = format!("array.{}", array_id.value);
        let array = coalesce(env.state_value(&array_key, context), || root_state_value(scenario, &array_key));
        let Some(ScenarioValue::List(members)) = array else {
            return env.unresolved(assignment, &format!("Scenario does not declare array {}", array_id.value), Some(&array_key));
        };
        let value = declared_value.value.as_ref();
        let resolved = resolve_scope_context(scenario, value, context);
        let identity;
        let compared = if ["THIS", "ROOT", "PREV"].contains(&value.to_uppercase().as_str()) || resolved.is_some() {
            identity = scope_identity(resolved.as_ref().unwrap_or(context)).to_string();
            Compared::Text(&identity)
        } else {
            match coalesce(env.state_value(value, context), || None) {
                Some(found) => Compared::Value(found),
                None => Compared::Text(value),
            }
        };
        return TriggerEvaluation::of(members.iter().any(|member| same_value_zero(member, &compared)));
    }
    if key == "collection_size" {
        return env.evaluate_collection_size(block, assignment, context);
    }
    if key.starts_with("any_")
        && let Some(count) = block.assignments().find(|child| child.key.value.as_ref() == "count")
    {
        return env.evaluate_counted(block, assignment, count, context);
    }
    if let Some(resolved) = resolve_scope_context(scenario, key, context) {
        return eval_entries(env, &block.entries, false, &resolved);
    }
    if let Some(helper) = env.definitions.scripted_triggers.get(key) {
        if env.stack.iter().any(|entry| entry == key) {
            return env.unresolved(assignment, &format!("Scripted trigger recursion detected at {key}"), None);
        }
        let Some(expanded) = helper_with_arguments(helper.value, block) else {
            return env.unresolved(assignment, &format!("Scripted trigger {key} requires declared scalar arguments for every parameter"), None);
        };
        return evaluate_helper(env, helper, key, &expanded.entries, true, context);
    }
    if let Some(declared) = root_state_value(scenario, &format!("scope.{key}")).and_then(bool_value) {
        return TriggerEvaluation::of(declared);
    }
    env.unresolved(assignment, &format!("Scoped or compound trigger {key} is not declared by the scenario"), Some(&format!("scope.{key}")))
}

fn eval_scalar_assignment<'s>(env: &Env<'_, 's, '_>, assignment: &Assignment<'_>, right: &str, context: &ScopeContext<'s>) -> TriggerEvaluation {
    let scenario = env.scenario;
    let key = assignment.key.value.as_ref();
    let operator = env.operator(assignment);
    if key == "always" {
        return match bool_text(right) {
            Some(value) => TriggerEvaluation::of(value),
            None => env.unresolved(assignment, "always trigger is not boolean", None),
        };
    }
    if is_flag_key(key) {
        let stored = if key == "has_global_flag" {
            coalesce(env.state_value(&format!("global_flag.{right}"), context), || env.state_value(&format!("flag.{right}"), context))
        } else {
            env.state_value(&format!("flag.{right}"), context)
        };
        let explicit = match stored {
            Some(ScenarioValue::Scalar(ScenarioScalar::Number(number))) if number.is_finite() => Some(true),
            Some(value) => bool_value(value),
            None => None,
        };
        if let Some(explicit) = explicit {
            return TriggerEvaluation::of(explicit);
        }
        let flags: Option<&[String]> = if key == "has_global_flag" && scenario.global_flags.is_some() {
            scenario.global_flags.as_deref()
        } else if context.expression == "ROOT" {
            scenario.flags.as_deref()
        } else {
            context.binding.flags
        };
        let present = flags.is_some_and(|flags| flags.iter().any(|flag| flag == right));
        if scenario.closed_flags == Some(false) && !present {
            return env.unresolved(assignment, &format!("Scenario does not declare flag {right}"), Some(&format!("flag.{right}")));
        }
        return TriggerEvaluation::of(present);
    }
    // Like flags, an undeclared variable or event target is unknown in an open scenario and absent
    // only when the scenario closes its world with `closedFlags`.
    if key == "has_event_target" {
        let targets = context.binding.event_targets.or(scenario.event_targets.as_ref());
        if targets.is_some_and(|targets| targets.contains_key(right)) {
            return TriggerEvaluation::of(true);
        }
        if scenario.closed_flags == Some(false) {
            return env.unresolved(assignment, &format!("Scenario does not declare event target {right}"), Some(&format!("eventTarget.{right}")));
        }
        return TriggerEvaluation::of(false);
    }
    if key == "has_variable" {
        let state = if context.expression == "ROOT" { Some(&scenario.state) } else { context.binding.state };
        if state.is_some_and(|state| state.contains_key(right) || state.contains_key(&format!("variable.{right}"))) {
            return TriggerEvaluation::of(true);
        }
        if scenario.closed_flags == Some(false) {
            return env.unresolved(assignment, &format!("Scenario does not declare variable {right}"), Some(&format!("variable.{right}")));
        }
        return TriggerEvaluation::of(false);
    }
    if key == "tag" || key == "original_tag" {
        let actor =
            if context.expression == "ROOT" { scenario.actor.as_deref() } else { Some(context.binding.actor.as_deref().unwrap_or(&context.binding.id)) };
        let Some(actor) = actor else {
            return env.unresolved(assignment, &format!("Scenario does not declare actor for {key}"), Some("actor"));
        };
        return TriggerEvaluation::of(compare_text(actor, right, operator));
    }
    if key == "date" {
        let Some(date) = scenario.date.as_deref() else {
            return env.unresolved(assignment, "Scenario does not declare date", Some("date"));
        };
        let (Some(left), Some(right)) = (date_number(date), date_number(right)) else {
            return env.unresolved(assignment, "Date comparison is not numeric", None);
        };
        return TriggerEvaluation::of(compare_numbers(left, right, operator));
    }
    if (key == "controls_state" || key == "is_controlled_by") && scenario.controls.is_some() {
        let target = resolve_scope_context(scenario, right, context);
        let state_id: Option<String> = if key == "controls_state" {
            if is_positive_integer_text(right) { Some(right.to_string()) } else { target.as_ref().map(|scope| scope.binding.id.to_string()) }
        } else {
            Some(context.binding.id.to_string())
        };
        let country: Option<String> = if key == "controls_state" {
            if context.expression == "ROOT" { scenario.actor.clone() } else { Some(scope_identity(context).to_string()) }
        } else {
            match &target {
                None => is_country_tag(right).then(|| right.to_string()),
                Some(scope) if scope.expression == "ROOT" && scenario.actor.is_none() => None,
                Some(scope) => Some(scope_identity(scope).to_string()),
            }
        };
        let (Some(state_id), Some(country)) = (state_id.filter(|id| is_positive_integer_text(id)), country) else {
            return env.unresolved(assignment, &format!("Scenario does not bind the state and country for {key}"), Some("controls"));
        };
        let Some(controller) = scenario.controls.as_ref().and_then(|controls| controls.get(&state_id)) else {
            return env.unresolved(assignment, &format!("Scenario does not declare the controller of state {state_id}"), Some(&format!("controls.{state_id}")));
        };
        if operator != "=" && operator != "!=" {
            return env.unresolved(assignment, &format!("Unsupported controller comparison {operator}"), None);
        }
        return TriggerEvaluation::of(compare_text(controller, &country, operator));
    }
    let helper = env.definitions.scripted_triggers.get(key);
    if let (Some(helper), Some(wanted)) = (helper, bool_text(right)) {
        if env.stack.iter().any(|entry| entry == key) {
            return env.unresolved(assignment, &format!("Scripted trigger recursion detected at {key}"), None);
        }
        let mut evaluated = evaluate_helper(env, helper, key, &helper.value.entries, false, context);
        if !wanted {
            evaluated.state = invert(evaluated.state);
        }
        return evaluated;
    }
    let declared = match coalesce(env.state_value(key, context), || None) {
        Some(value) => Some(Declared::Value(value)),
        None => env.number(key, context).map(Declared::Number),
    };
    let Some(declared) = declared else {
        return env.unresolved(assignment, &format!("Scenario does not declare trigger {key}"), Some(key));
    };
    let (declared_bool, declared_number) = match &declared {
        Declared::Value(value) => (bool_value(value), numeric_value(value)),
        Declared::Number(number) => (None, number.is_finite().then_some(*number)),
    };
    if let (Some(expected), Some(actual)) = (bool_text(right), declared_bool) {
        return TriggerEvaluation::of(expected == actual);
    }
    let right_number = env.number(right, context);
    if let (Some(left), Some(right)) = (declared_number, right_number) {
        return TriggerEvaluation::of(compare_numbers(left, right, operator));
    }
    let declared_text = match &declared {
        Declared::Value(ScenarioValue::Scalar(ScenarioScalar::Text(text))) => Some(text.as_str()),
        _ => None,
    };
    if is_scope_keyword(right) {
        let comparison = resolve_scope_context(scenario, right, context);
        let Some(comparison) = comparison.filter(|scope| !(scope.expression == "ROOT" && scenario.actor.is_none())) else {
            return env.unresolved(assignment, &format!("Scenario does not bind scope {right}"), None);
        };
        let Some(declared_text) = declared_text else {
            return env.unresolved(assignment, &format!("Trigger {key} cannot compare its declared value with scope {right}"), None);
        };
        return TriggerEvaluation::of(compare_text(declared_text, scope_identity(&comparison), operator));
    }
    if let Some(declared_text) = declared_text {
        return TriggerEvaluation::of(compare_text(declared_text, right, operator));
    }
    env.unresolved(assignment, &format!("Trigger {key} cannot compare the declared scenario value"), None)
}

fn eval_assignment<'s>(env: &Env<'_, 's, '_>, assignment: &Assignment<'_>, context: &ScopeContext<'s>) -> TriggerEvaluation {
    let mut evaluated = match &assignment.value {
        Node::Block(block) => eval_block_assignment(env, assignment, block, context),
        Node::Scalar(scalar) => eval_scalar_assignment(env, assignment, &scalar.value, context),
    };
    let key = assignment.key.value.as_ref();
    let provenance = match (env.subject.document, env.subject.provenance.first()) {
        (Some(document), Some(source)) => {
            let (start, end) = (assignment.key.start, assignment.end());
            let mut provenance = source.clone();
            provenance.location = Some(node_location(document, start, end, Some(key)));
            if !env.detached
                && let Some(path) = ast_path_for(document, start, end)
            {
                provenance.ast_path = Some(path);
            }
            provenance.symbol = Some(key.to_string());
            Some(provenance)
        }
        (_, source) => source.cloned(),
    };
    let expression = match &assignment.value {
        Node::Scalar(scalar) => format!("{key} {} {}", env.operator(assignment), scalar.value),
        Node::Block(_) => key.to_string(),
    };
    let mut trace = vec![ConditionTraceStep { operation: ConditionOperation::Eligibility, expression, applied: evaluated.state, provenance }];
    trace.extend(evaluated.trace.take().unwrap_or_default());
    evaluated.trace = Some(trace);
    evaluated
}

fn evaluate_block_with<'s, 'd>(
    block: Option<&Block<'_>>,
    scenario: &'s Scenario,
    subject: &ConditionSubject<'d>,
    definitions: &Definitions<'d>,
    helper_stack: &[String],
    scope_context: Option<&ScopeContext<'s>>,
    detached: bool,
) -> TriggerEvaluation {
    if let Some(&forced) = scenario.candidate_overrides.as_ref().and_then(|overrides| overrides.get(subject.id)) {
        return TriggerEvaluation::of(forced);
    }
    let Some(block) = block else {
        return TriggerEvaluation::plain(TriState::True);
    };
    let temporaries = RefCell::new(Temporaries::new());
    let env = Env { scenario, subject, definitions, stack: helper_stack, detached, temporaries: &temporaries };
    let root;
    let context = match scope_context {
        Some(context) => context,
        None => {
            root = root_scope_context(scenario);
            &root
        }
    };
    eval_entries(&env, &block.entries, false, context)
}

/// `evaluateTriggerBlock`: evaluates a trigger block, a scripted trigger body or an `ai_will_do`
/// condition against a declared scenario. See the module header for the arguments.
pub fn evaluate_trigger_block<'s, 'd>(
    block: Option<&Block<'_>>,
    scenario: &'s Scenario,
    subject: &ConditionSubject<'d>,
    definitions: &Definitions<'d>,
    helper_stack: &[String],
    scope_context: Option<&ScopeContext<'s>>,
) -> TriggerEvaluation {
    evaluate_block_with(block, scenario, subject, definitions, helper_stack, scope_context, false)
}

/// [`evaluate_trigger_block`] for a block that is a copy of its own, not part of the subject's
/// document tree: trace provenance then carries no `astPath` of its own, as in the TypeScript where
/// the node identity lookup of a copy finds nothing.
pub fn evaluate_trigger_block_detached<'s, 'd>(
    block: Option<&Block<'_>>,
    scenario: &'s Scenario,
    subject: &ConditionSubject<'d>,
    definitions: &Definitions<'d>,
    helper_stack: &[String],
    scope_context: Option<&ScopeContext<'s>>,
) -> TriggerEvaluation {
    evaluate_block_with(block, scenario, subject, definitions, helper_stack, scope_context, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::{Corpus, TextStore};
    use crate::model::{ScopeBinding, ScopeType};
    use hoi4_core::canonical::sha256_hex;
    use hoi4_core::files::{RootKind, ScannedFile};
    use std::collections::HashMap;

    const CONSTANTS: &str = "thresholds = { limit = 10 next = constant:thresholds.limit } cycle = constant:cycle";
    const TRIGGERS: &str = "@local = 10\n gate = { check_variable = { var = a value = @local compare = greater_than_or_equals } } nested = { gate = yes NOT = { b > 5 } } \
        recursive = { recursive = yes } parameterized = { check_variable = { var = $variable$ value = $limit$ compare = greater_than_or_equals } }";

    fn file(relative_path: &str, text: &str) -> ScannedFile {
        let bytes = text.as_bytes().to_vec();
        ScannedFile {
            absolute_path: format!("/fixture/{relative_path}"),
            display_path: format!("fixture:{relative_path}"),
            relative_path: relative_path.to_string(),
            root_kind: RootKind::Fixture,
            load_order: 0,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: sha256_hex(&bytes),
            bytes,
            shadowed_by: None,
        }
    }

    fn number(value: f64) -> ScenarioValue {
        ScenarioValue::Scalar(ScenarioScalar::Number(value))
    }

    fn text(value: &str) -> ScenarioValue {
        ScenarioValue::Scalar(ScenarioScalar::Text(value.to_string()))
    }

    fn flag(value: bool) -> ScenarioValue {
        ScenarioValue::Scalar(ScenarioScalar::Bool(value))
    }

    fn base_scenario() -> Scenario {
        Scenario {
            id: "test".into(),
            label: None,
            prevalence: None,
            actor: None,
            date: None,
            controls: None,
            state: [("a".to_string(), number(10.0)), ("b".to_string(), number(0.0))].into_iter().collect(),
            flags: None,
            global_flags: None,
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

    fn binding(id: &str, state: &[(&str, ScenarioValue)]) -> ScopeBinding {
        ScopeBinding {
            id: id.to_string(),
            scope_type: Some(ScopeType::Country),
            actor: None,
            state: state.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            flags: None,
            event_targets: None,
            weight: None,
        }
    }

    fn source_provenance() -> Provenance {
        Provenance {
            path: "fixture:conditions.txt".into(),
            root_kind: "fixture".into(),
            load_order: 0,
            source_hash: "hash".into(),
            location: None,
            ast_path: None,
            symbol: None,
            helper_chain: None,
        }
    }

    /// Evaluates `test = { <text> }` against a scenario the closure adjusts.
    fn run(trigger: &str, tweak: impl FnOnce(&mut Scenario), provenance: Vec<Provenance>, with_document: bool) -> TriggerEvaluation {
        let store = TextStore::new(vec![
            file("common/script_constants/test.txt", CONSTANTS),
            file("common/scripted_triggers/test.txt", TRIGGERS),
            file("conditions.txt", &format!("test = {{ {trigger} }}")),
        ]);
        let corpus = Corpus::new(&store);
        let definitions = Definitions::build(&corpus);
        let document = corpus.document(2).expect("fixture parses");
        let Some(Node::Block(block)) = document.document.root.assignments().next().map(|a| &a.value) else { panic!("expected a block") };
        let mut scenario = base_scenario();
        tweak(&mut scenario);
        let subject = ConditionSubject::owned("test", with_document.then_some(document), provenance);
        evaluate_trigger_block(Some(block), &scenario, &subject, &definitions, &[], None)
    }

    fn evaluate(trigger: &str, tweak: impl FnOnce(&mut Scenario)) -> TriggerEvaluation {
        run(trigger, tweak, Vec::new(), true)
    }

    fn state(trigger: &str) -> TriState {
        evaluate(trigger, |_| {}).state
    }

    fn tri(name: &str) -> TriState {
        match name {
            "true" => TriState::True,
            "false" => TriState::False,
            _ => TriState::Unresolved,
        }
    }

    fn scenario_input(evaluation: &TriggerEvaluation) -> Option<&Value> {
        evaluation.unresolved.first()?.details.as_ref()?.get("scenarioInput")
    }

    #[test]
    fn tests_the_stored_value_of_a_flag_in_the_block_form_of_has_global_flag() {
        let block = "has_global_flag = { flag = super_event_visible value = 14 }";
        let with = |key: &'static str, value: f64| move |s: &mut Scenario| s.state = [(key.to_string(), number(value))].into_iter().collect();
        assert_eq!(evaluate(block, with("global_flag.super_event_visible", 14.0)).state, TriState::True);
        assert_eq!(evaluate(block, with("global_flag.super_event_visible", 6.0)).state, TriState::False);
        assert_eq!(evaluate(block, with("flag.super_event_visible", 14.0)).state, TriState::True);
        let undeclared = evaluate(block, |_| {});
        assert_eq!(undeclared.state, TriState::Unresolved);
        assert_eq!(scenario_input(&undeclared), Some(&Value::from("flag.super_event_visible")));
    }

    #[test]
    fn treats_a_declared_numeric_flag_as_present_in_scalar_visibility_checks() {
        for value in [0.0, 1.0, 14.0] {
            let result = evaluate("has_global_flag = super_event_visible", |s| {
                s.state = [("global_flag.super_event_visible".to_string(), number(value))].into_iter().collect()
            });
            assert_eq!(result.state, TriState::True, "value {value}");
        }
        assert_eq!(evaluate("has_country_flag = open", |s| s.state = [("flag.open".to_string(), number(14.0))].into_iter().collect()).state, TriState::True);
        let mixed = |s: &mut Scenario| s.state = [("global_flag.open".to_string(), flag(false)), ("flag.open".to_string(), flag(true))].into_iter().collect();
        assert_eq!(evaluate("has_global_flag = open", mixed).state, TriState::False);
        assert_eq!(evaluate("has_global_flag = absent", |s| s.closed_flags = Some(false)).state, TriState::Unresolved);
    }

    #[test]
    fn leaves_undeclared_variables_and_event_targets_unknown_unless_the_world_is_closed() {
        let open = evaluate("has_variable = missing_value", |s| s.closed_flags = Some(false));
        assert_eq!(open.state, TriState::Unresolved);
        assert_eq!(scenario_input(&open), Some(&Value::from("variable.missing_value")));
        assert_eq!(evaluate("has_variable = missing_value", |s| s.closed_flags = Some(true)).state, TriState::False);
        assert_eq!(evaluate("has_variable = a", |s| s.closed_flags = Some(false)).state, TriState::True);
        assert_eq!(evaluate("has_event_target = absent_target", |s| s.closed_flags = Some(false)).state, TriState::Unresolved);
        assert_eq!(evaluate("has_event_target = absent_target", |s| s.closed_flags = Some(true)).state, TriState::False);
        let declared = |s: &mut Scenario| {
            s.closed_flags = Some(false);
            s.event_targets = Some([("chosen".to_string(), "GER".to_string())].into_iter().collect());
        };
        assert_eq!(evaluate("has_event_target = chosen", declared).state, TriState::True);
    }

    #[test]
    fn identifies_the_scenario_field_that_can_resolve_a_missing_flag_or_variable() {
        let flag_input = evaluate("has_country_flag = research_gate", |s| {
            s.closed_flags = Some(false);
            s.flags = Some(Vec::new());
        });
        assert_eq!(scenario_input(&flag_input), Some(&Value::from("flag.research_gate")));
        let variable = evaluate("check_variable = { var = a value = missing_threshold }", |_| {});
        assert_eq!(scenario_input(&variable), Some(&Value::from("variable.missing_threshold")));
        assert_eq!(scenario_input(&evaluate("date > 1937.1.1", |_| {})), Some(&Value::from("date")));
        // A constant that does not resolve names no scenario input.
        assert_eq!(scenario_input(&evaluate("check_variable = { var = a value = constant:missing }", |_| {})), None);
    }

    #[test]
    fn evaluates_each_trigger_form() {
        let cases: &[(&str, &str)] = &[
            ("check_variable = { var = a value = 10 compare = greater_than_or_equals }", "true"),
            ("AND = { a > 5 b > 5 }", "false"),
            ("hidden_trigger = { a > 5 b = 0 }", "true"),
            ("custom_trigger_tooltip = { tooltip = RULE_TEXT a > 5 b > 5 }", "false"),
            ("custom_override_tooltip = { tooltip = { localization_key = RULE_TEXT VALUE = \"42\" } not_tooltip = NEGATIVE_TEXT a > 5 }", "true"),
            ("NOT = { a > 5 }", "false"),
            ("check_variable = { var = a value = 10 compare = less_than_or_equals }", "true"),
            ("check_variable = { var = a value = 10 compare = greater_than }", "false"),
            ("check_variable = { var = a value = 10 compare = less_than }", "false"),
            ("check_variable = { var = a value = 10 compare = not_equals }", "false"),
            ("check_variable = { a > b }", "true"),
            ("check_variable = { a = 10 }", "true"),
            ("check_variable = { a < 11 }", "true"),
            ("check_variable = { var = a value = constant:thresholds.next compare = equals }", "true"),
            ("a = constant:thresholds.limit", "true"),
            ("gate = yes", "true"),
            ("gate = no", "false"),
            ("gate = { }", "true"),
            ("parameterized = { variable = a limit = 10 }", "true"),
            ("parameterized = { variable = a limit = 11 }", "false"),
            ("parameterized = { variable = a }", "unresolved"),
            ("parameterized = { variable = { a = yes } limit = 10 }", "unresolved"),
            ("nested = yes", "true"),
            ("recursive = yes", "unresolved"),
            ("check_variable = { var = a value = missing }", "unresolved"),
            ("check_variable = { var = a value = 10 compare = imaginary }", "unresolved"),
            ("unknown_engine_trigger = yes", "unresolved"),
            ("FROM = { a > 5 }", "unresolved"),
            ("PREV = { a > 5 }", "unresolved"),
            ("unrecognised_bare_value", "unresolved"),
            ("OR = { unrecognised_bare_value }", "unresolved"),
            ("NOT = { { always = yes } }", "unresolved"),
            // Beyond the TypeScript table: the comparison operators and a self-referencing constant.
            ("a > 5", "true"),
            ("a < 5", "false"),
            ("a != 10", "false"),
            ("a = constant:cycle", "unresolved"),
            ("always = maybe", "unresolved"),
            ("check_variable = { var = a }", "unresolved"),
        ];
        for (trigger, expected) in cases {
            assert_eq!(state(trigger), tri(expected), "{trigger}");
        }
    }

    #[test]
    fn combines_every_pair_of_tri_states_under_each_logical_operator() {
        let states = [TriState::True, TriState::False, TriState::Unresolved];
        let expression = |value: TriState| match value {
            TriState::Unresolved => "unknown = yes",
            TriState::True => "always = yes",
            TriState::False => "always = no",
        };
        let inverse = |value: TriState| match value {
            TriState::Unresolved => value,
            TriState::True => TriState::False,
            TriState::False => TriState::True,
        };
        for left in states {
            for right in states {
                let pair = [left, right];
                let and = if pair.contains(&TriState::False) {
                    TriState::False
                } else if pair.contains(&TriState::Unresolved) {
                    TriState::Unresolved
                } else {
                    TriState::True
                };
                let or = if pair.contains(&TriState::True) {
                    TriState::True
                } else if pair.contains(&TriState::Unresolved) {
                    TriState::Unresolved
                } else {
                    TriState::False
                };
                for (operator, expected) in [("AND", and), ("OR", or), ("NOT", inverse(or)), ("NOR", inverse(or)), ("NAND", inverse(and))] {
                    let trigger = format!("{operator} = {{ {} {} }}", expression(left), expression(right));
                    assert_eq!(state(&trigger), expected, "{operator} {left:?}/{right:?}");
                }
            }
        }
    }

    fn scoped(s: &mut Scenario) {
        s.scopes = Some(
            [("FROM".to_string(), binding("target", &[("a", number(2.0))])), ("FROM.owner".to_string(), binding("owner", &[("a", number(3.0))]))]
                .into_iter()
                .collect(),
        );
    }

    #[test]
    fn uses_current_root_previous_and_named_scopes_without_borrowing_missing_target_values() {
        assert_eq!(evaluate("FROM = { a < ROOT.a owner = { a = 3 PREV = { a = 2 } ROOT = { a = 10 } } }", scoped).state, TriState::True);
        assert_eq!(evaluate("FROM = { b = 0 }", scoped).state, TriState::Unresolved);
        assert_eq!(evaluate("check_variable = { var = FROM.a value = a compare = less_than }", scoped).state, TriState::True);
        assert_eq!(evaluate("FROM = { ROOT = { PREV = { a = 2 } } }", scoped).state, TriState::True);
    }

    #[test]
    fn retains_helper_source_provenance_and_unknown_flag_evidence() {
        let evaluated = evaluate("gate = yes", |_| {});
        let helpers = evaluated.helper_provenance.expect("helper provenance");
        assert!(helpers.iter().any(|p| p.path == "fixture:common/scripted_triggers/test.txt" && p.symbol.as_deref() == Some("gate")));
        assert_eq!(evaluate("has_country_flag = missing", |s| s.closed_flags = Some(false)).state, TriState::Unresolved);
        let declared = evaluate("has_country_flag = declared", |s| {
            s.closed_flags = Some(false);
            s.state = [("flag.declared".to_string(), flag(false))].into_iter().collect();
        });
        assert_eq!(declared.state, TriState::False);
    }

    #[test]
    fn orders_dates_by_components_instead_of_variable_width_digit_concatenation() {
        assert_eq!(evaluate("date < 1936.10.1", |s| s.date = Some("1936.9.30".into())).state, TriState::True);
        assert_eq!(evaluate("date > 1936.9.30", |s| s.date = Some("1936.10.1".into())).state, TriState::True);
        assert_eq!(evaluate("date = 1936.13.1", |s| s.date = Some("1936.9.30".into())).state, TriState::Unresolved);
        assert_eq!(evaluate("date = 1936.9.30.1", |s| s.date = Some("1936.9.30".into())).state, TriState::Unresolved);
    }

    #[test]
    fn evaluates_declared_state_controllers_and_leaves_absent_control_facts_unresolved() {
        let declared = |s: &mut Scenario| {
            s.actor = Some("GER".into());
            s.controls = Some([("87".to_string(), "GER".to_string()), ("88".to_string(), "POL".to_string())].into_iter().collect());
        };
        assert_eq!(evaluate("controls_state = 87", declared).state, TriState::True);
        assert_eq!(evaluate("controls_state = 88", declared).state, TriState::False);
        assert_eq!(evaluate("87 = { is_controlled_by = ROOT }", declared).state, TriState::True);
        assert_eq!(evaluate("88 = { is_controlled_by = GER }", declared).state, TriState::False);
        let missing = evaluate("controls_state = 89", declared);
        assert_eq!(missing.state, TriState::Unresolved);
        assert_eq!(scenario_input(&missing), Some(&Value::from("controls.89")));
        let no_actor = |s: &mut Scenario| s.controls = Some([("87".to_string(), "GER".to_string())].into_iter().collect());
        assert_eq!(evaluate("87 = { is_controlled_by = ROOT }", no_actor).state, TriState::Unresolved);
    }

    #[test]
    fn a_candidate_override_wins_over_the_block() {
        let forced = |value: bool| move |s: &mut Scenario| s.candidate_overrides = Some([("test".to_string(), value)].into_iter().collect());
        assert_eq!(evaluate("always = no", forced(true)).state, TriState::True);
        assert_eq!(evaluate("always = yes", forced(false)).state, TriState::False);
        assert_eq!(evaluate("always = yes", |s| s.candidate_overrides = Some([("other".to_string(), false)].into_iter().collect())).state, TriState::True);
        assert!(evaluate("always = no", forced(true)).trace.is_none());
    }

    #[test]
    fn an_absent_block_is_true_and_a_missing_document_reads_operators_as_equals() {
        let store = TextStore::new(Vec::new());
        let corpus = Corpus::new(&store);
        let definitions = Definitions::build(&corpus);
        let scenario = base_scenario();
        let subject = ConditionSubject::owned("test", None, Vec::new());
        assert_eq!(evaluate_trigger_block(None, &scenario, &subject, &definitions, &[], None).state, TriState::True);
        // Documented fallback: without the document the operator text is unknown and reads as `=`.
        assert_eq!(run("a > 5", |_| {}, Vec::new(), false).state, TriState::False);
        assert_eq!(run("a > 5", |_| {}, Vec::new(), true).state, TriState::True);
    }

    #[test]
    fn traces_each_assignment_with_its_source_location_and_ast_path() {
        let evaluated = run("a > 5 gate = yes", |_| {}, vec![source_provenance()], true);
        let trace = evaluated.trace.expect("trace");
        let steps: Vec<(&str, TriState)> = trace.iter().map(|step| (step.expression.as_str(), step.applied)).collect();
        assert_eq!(steps[0], ("a > 5", TriState::True));
        assert_eq!(steps[1], ("gate = yes", TriState::True));
        let first = trace[0].provenance.as_ref().expect("provenance");
        assert_eq!(first.symbol.as_deref(), Some("a"));
        assert_eq!(first.ast_path.as_deref(), Some(&["test[0]".to_string(), "a[0]".to_string()][..]));
        let location = first.location.as_ref().expect("location");
        assert_eq!(location["path"], "fixture:conditions.txt");
        assert_eq!(location["start"]["column"], 10);
        assert_eq!(location["symbol"], "a");
        // The steps of the helper body carry the helper's own provenance, one step per assignment.
        let inner = trace.iter().find(|step| step.expression == "check_variable").expect("helper step");
        let inner = inner.provenance.as_ref().unwrap();
        assert_eq!(inner.path, "fixture:common/scripted_triggers/test.txt");
        assert_eq!(inner.ast_path.as_deref(), Some(&["gate[0]".to_string(), "check_variable[0]".to_string()][..]));
        assert_eq!(inner.helper_chain.as_deref(), Some(&["gate".to_string()][..]));
        let helpers = evaluated.helper_provenance.unwrap();
        assert_eq!(helpers.len(), 1);
        assert_eq!(helpers[0].ast_path.as_deref(), Some(&["gate[0]".to_string()][..]));
        // Without a document the trace repeats the candidate's own provenance.
        let plain = run("a > 5", |_| {}, vec![source_provenance()], false);
        assert_eq!(plain.trace.unwrap()[0].provenance, Some(source_provenance()));
        // Without any provenance there is none to report.
        assert_eq!(evaluate("a > 5", |_| {}).trace.unwrap()[0].provenance, None);
    }

    #[test]
    fn the_copy_a_parameterized_helper_makes_has_no_ast_path_of_its_own() {
        let evaluated = run("parameterized = { variable = a limit = 10 }", |_| {}, vec![source_provenance()], true);
        let trace = evaluated.trace.unwrap();
        let inner = trace.iter().find(|step| step.expression == "check_variable").unwrap().provenance.as_ref().unwrap();
        assert_eq!(inner.path, "fixture:common/scripted_triggers/test.txt");
        // The path found for the helper itself is inherited from the helper provenance, not the node's.
        assert_eq!(inner.ast_path.as_deref(), Some(&["parameterized[0]".to_string()][..]));
        assert_eq!(inner.symbol.as_deref(), Some("check_variable"));
        assert!(inner.location.is_some());
    }

    #[test]
    fn finds_ast_paths_by_byte_range() {
        let store = TextStore::new(vec![file("p.txt", "a = { b = 1 b = { c } 5 { d = 2 } } a = x")]);
        let corpus = Corpus::new(&store);
        let document = corpus.document(0).unwrap();
        let root = &document.document.root;
        let paths = |start: u32, end: u32| ast_path_for(document, start, end);
        let first = root.assignments().next().unwrap();
        let second = root.assignments().nth(1).unwrap();
        assert_eq!(paths(first.key.start, first.end()), Some(vec!["a[0]".into()]));
        assert_eq!(paths(first.key.start, first.key.end), Some(vec!["a[0]".into(), "$key".into()]));
        assert_eq!(paths(second.key.start, second.end()), Some(vec!["a[1]".into()]));
        let Node::Scalar(value) = &second.value else { panic!() };
        assert_eq!(paths(value.start, value.end), Some(vec!["a[1]".into()]));
        let Node::Block(block) = &first.value else { panic!() };
        assert_eq!(paths(block.start, block.end), Some(vec!["a[0]".into()]));
        let nested: Vec<_> = block.entries.iter().collect();
        let Entry::Assignment(second_b) = nested[1] else { panic!() };
        assert_eq!(paths(second_b.key.start, second_b.end()), Some(vec!["a[0]".into(), "b[1]".into()]));
        let Node::Block(c_block) = &second_b.value else { panic!() };
        let Entry::Scalar(c) = &c_block.entries[0] else { panic!() };
        assert_eq!(paths(c.start, c.end), Some(vec!["a[0]".into(), "b[1]".into(), "#scalar[0]".into()]));
        let Entry::Scalar(five) = nested[2] else { panic!() };
        assert_eq!(paths(five.start, five.end), Some(vec!["a[0]".into(), "#scalar[2]".into()]));
        let Entry::Block(bare) = nested[3] else { panic!() };
        assert_eq!(paths(bare.start, bare.end), Some(vec!["a[0]".into(), "#block[3]".into()]));
        assert_eq!(paths(root.start, root.end), Some(Vec::new()));
        assert_eq!(paths(1, 2), None);
    }

    #[test]
    fn node_location_reports_line_column_and_symbol() {
        let store = TextStore::new(vec![file("p.txt", "x = 1\nfocus = { id = A }")]);
        let corpus = Corpus::new(&store);
        let document = corpus.document(0).unwrap();
        let focus = document.document.root.assignments().nth(1).unwrap();
        let location = node_location(document, focus.key.start, focus.end(), Some("focus"));
        assert_eq!(location["start"], serde_json::json!({ "line": 2, "column": 1, "offset": 6 }));
        assert_eq!(location["end"], serde_json::json!({ "line": 2, "column": 19, "offset": 24 }));
        assert_eq!(location["symbol"], "focus");
        assert!(node_location(document, 0, 1, None).get("symbol").is_none());
    }

    #[test]
    fn resolves_numbers_through_constants_scopes_and_local_constants() {
        let store = TextStore::new(vec![file("common/script_constants/test.txt", CONSTANTS), file("common/scripted_triggers/test.txt", TRIGGERS)]);
        let corpus = Corpus::new(&store);
        let definitions = Definitions::build(&corpus);
        let mut scenario = base_scenario();
        scoped(&mut scenario);
        scenario.state.insert("variable.v".into(), text(" 4 "));
        scenario.state.insert("nothing".into(), ScenarioValue::Scalar(ScenarioScalar::Null));
        let root = root_scope_context(&scenario);
        let resolve = |expression: &str, path: Option<&str>| resolve_condition_number(expression, &scenario, &root, &definitions, path);
        assert_eq!(resolve("constant:thresholds.next", None), Some(10.0));
        assert_eq!(resolve("constant:missing", None), None);
        assert_eq!(resolve("@local", Some("fixture:common/scripted_triggers/test.txt")), Some(10.0));
        assert_eq!(resolve("@local", None), None);
        assert_eq!(resolve("@local", Some("fixture:other.txt")), None);
        assert_eq!(resolve("FROM.a", None), Some(2.0));
        assert_eq!(resolve("FROM.owner.a", None), Some(3.0));
        assert_eq!(resolve("v", None), Some(4.0));
        assert_eq!(resolve("0x10", None), Some(16.0));
        assert_eq!(resolve("nothing", None), None);
        assert_eq!(resolve("constant:cycle", None), None);
        assert_eq!(resolve("", None), None);
    }

    #[test]
    fn reads_javascript_numbers() {
        assert_eq!(js_to_number("  12 "), 12.0);
        assert_eq!(js_to_number(""), 0.0);
        assert_eq!(js_to_number("0x10"), 16.0);
        assert_eq!(js_to_number("0b101"), 5.0);
        assert_eq!(js_to_number("1e3"), 1000.0);
        assert_eq!(js_to_number("-.5"), -0.5);
        assert_eq!(js_to_number("-Infinity"), f64::NEG_INFINITY);
        for rejected in ["abc", "inf", "nan", "1_0", "0x", "0xg", "1.2.3", "--1", "5%"] {
            assert!(js_to_number(rejected).is_nan(), "{rejected}");
        }
        assert_eq!(numeric_text("  "), None);
        assert_eq!(numeric_text("Infinity"), None);
        assert_eq!(numeric_text("7"), Some(7.0));
    }

    #[test]
    fn substitutes_every_declared_parameter_and_reports_a_missing_one() {
        let parameters: HashMap<&str, &str> = [("a", "1")].into_iter().collect();
        let mut missing = false;
        assert_eq!(substitute("$a$b$ $a$ $$a$", &parameters, &mut missing), "1b$ 1 $1");
        assert!(!missing);
        assert_eq!(substitute("x$b$y", &parameters, &mut missing), "x$b$y");
        assert!(missing);
    }

    #[test]
    fn a_scripted_trigger_argument_must_be_a_scalar_assignment() {
        let body = |text: &str| {
            let store = TextStore::new(vec![file("p.txt", text)]);
            let corpus = Corpus::new(&store);
            let document = corpus.document(0).unwrap();
            let blocks: Vec<&Block<'_>> =
                document.document.root.assignments().filter_map(|a| if let Node::Block(b) = &a.value { Some(b) } else { None }).collect();
            helper_with_arguments(blocks[0], blocks[1]).map(|expanded| {
                let Some(Entry::Assignment(a)) = expanded.entries.first() else { panic!() };
                let Node::Scalar(value) = &a.value else { panic!() };
                (a.key.value.to_string(), value.value.to_string())
            })
        };
        assert_eq!(body("h = { $k$ = $v$ } i = { k = a v = b }"), Some(("a".to_string(), "b".to_string())));
        assert_eq!(body("h = { $k$ = $v$ } i = { k = a }"), None);
        assert_eq!(body("h = { $k$ = $v$ } i = { k = a v = b extra }"), None);
        assert_eq!(body("h = { $k$ = $v$ } i = { k = a v = { b } }"), None);
    }
}
